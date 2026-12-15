#!/usr/bin/env python3
"""Boot kiln from altered ESPs and check how the loader and kernel cope.

Each scenario copies build/esp to build/boot-test/<name>/esp, changes it
(removes a file, corrupts the kernel, adds extra files...), boots it in QEMU
and waits for the expected outcome: a loader error, a kernel panic naming
the problem, or a normal boot to the glaze prompt. A scenario's boot stops as
soon as its outcome is known.

Run it through `make boot-test` (part of `make test`).

Exit status: 0 if every scenario passed, 1 otherwise.
"""

import argparse
import os
import re
import shutil
import struct
import subprocess
import sys
import time

from qemu_test import date_of, BOOT_MODULES, KILN_FIRST, KILN_SIZE, PROMPT, XHCI, Machine, TestFailure, file_hash, hmp, nvme_image, outside_kiln_hash, qemu_command, read_screen, screendump

KILN = "kiln"


def expect_halt(m, pattern, timeout):
    """The loader halts after an error: wait for its message, then stop QEMU."""
    m.expect(pattern, timeout)
    m.expect(r"kiln-boot: cannot boot; halting", 5)
    if "kiln: microkernel booting" in m.text():
        raise TestFailure("the kernel ran anyway\n" + m.tail())


def expect_panic(m, pattern, timeout):
    """The kernel panics (and exits QEMU): its message must match `pattern`."""
    try:
        m.expect(r"\*\*\* KERNEL PANIC", timeout)
    except TestFailure as e:
        if "kernel panic" not in str(e):
            raise
    m.wait_exit(5)
    text = m.text()
    panic = text[text.index("*** KERNEL PANIC"):]
    if not re.search(pattern, panic):
        raise TestFailure(f"panic message does not match {pattern!r}\n" + m.tail())


class Boot:
    """How a scenario wants to be booted, when the defaults won't do."""

    def __init__(self, check, args=(), monitor=False, serial=True, debug_exit=True, accel=None, cpu=None,
                 memory=None, xhci=XHCI, usb_keyboard=False, nvme=None, again=(), virtio_rng=True):
        """`nvme`: a disk image to attach; `again`: checks for further boots
        of the same machine, disk and all, one after the other;
        `virtio_rng`: the usual virtio entropy device."""
        self.check, self.args, self.accel, self.cpu, self.memory = check, list(args), accel, cpu, memory
        self.monitor, self.serial, self.debug_exit = monitor, serial, debug_exit
        self.xhci, self.usb_keyboard = xhci, usb_keyboard
        self.nvme, self.again = nvme, list(again)
        self.virtio_rng = virtio_rng


def wait_serial(m, pattern, timeout):
    """Wait for `pattern` on serial, panics included (Machine.expect treats a
    panic as a failure)."""
    deadline = time.monotonic() + timeout
    while not (f := re.search(pattern, m.text())):
        if time.monotonic() > deadline:
            raise TestFailure(f"timed out waiting for {pattern!r}\n" + m.tail())
        time.sleep(0.1)
    return f


def screen(m):
    """The text on the machine's screen: (rows, ink colours per row)."""
    w, h, rgb = screendump(m.monitor, os.path.join(os.path.dirname(m.monitor), "screen.ppm"))
    return read_screen(w, h, rgb)


def wait_screen(m, pattern, timeout):
    """Wait until `pattern` (a regex) is on screen; return its row number."""
    deadline = time.monotonic() + timeout
    while True:
        rows, _ = screen(m)
        for i, row in enumerate(rows):
            if re.search(pattern, row):
                return i
        if time.monotonic() > deadline:
            text = "\n".join("    | " + r.rstrip() for r in rows if r.strip())
            raise TestFailure(f"timed out waiting for {pattern!r} on screen; it shows:\n{text}")
        time.sleep(0.3)


def expect_prompt(m, timeout):
    m.expect(re.escape(PROMPT), timeout)


# ---------------------------------------------------------------------------
# Scenarios: each changes the ESP copy at `esp`, then checks the boot `m`.
# ---------------------------------------------------------------------------


def kernel_missing(esp):
    os.remove(os.path.join(esp, KILN, "kernel.elf"))
    return lambda m, t: expect_halt(m, r"kiln-boot: error: cannot read \\kiln\\kernel\.elf: not found", t)


def kernel_truncated(esp):
    path = os.path.join(esp, KILN, "kernel.elf")
    with open(path, "r+b") as f:
        f.truncate(4096)
    return lambda m, t: expect_halt(m, r"kiln-boot: error: \\kiln\\kernel\.elf: (segment outside the file|truncated)", t)


def kernel_not_elf(esp):
    shutil.copy(os.path.join(esp, KILN, "names.kx"), os.path.join(esp, KILN, "kernel.elf"))
    return lambda m, t: expect_halt(m, r"kiln-boot: error: \\kiln\\kernel\.elf: not an ELF file", t)


def kernel_entry_in_data(esp):
    """An entry point outside the executable segments is refused."""
    path = os.path.join(esp, KILN, "kernel.elf")
    data = bytearray(open(path, "rb").read())
    phoff, = struct.unpack_from("<Q", data, 32)
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    for i in range(phnum):
        ptype, flags = struct.unpack_from("<II", data, phoff + i * phentsize)
        if ptype == 1 and not flags & 1:  # a PT_LOAD without execute
            vaddr, = struct.unpack_from("<Q", data, phoff + i * phentsize + 16)
            struct.pack_into("<Q", data, 24, vaddr)
            break
    else:
        raise TestFailure("kernel.elf has no data segment to point the entry at")
    open(path, "wb").write(data)
    return lambda m, t: expect_halt(m, r"kiln-boot: error: \\kiln\\kernel\.elf: entry point not in executable code", t)


def module_missing(esp):
    os.remove(os.path.join(esp, KILN, "names.kx"))
    return lambda m, t: expect_panic(m, r"boot program 'names' is missing: no \\kiln\\names\.kx", t)


def module_corrupt(esp):
    path = os.path.join(esp, KILN, "init.kx")
    data = bytearray(open(path, "rb").read())
    data[len(data) // 2] ^= 0xFF  # inside a segment: the hash no longer matches
    open(path, "wb").write(data)
    def check(m, t):
        m.expect(r"kiln: could not load 'init': SHA-256 mismatch", t)
        expect_panic(m, r"failed to start task 'init'", t)
    return check


def extra_files(esp):
    """Files that are not KX images are ignored; any extra .kx is a module."""
    d = os.path.join(esp, KILN)
    open(os.path.join(d, "notes.txt"), "w").write("not a module\n")
    os.mkdir(os.path.join(d, "sub.kx"))  # a directory, not a file
    shutil.copy(os.path.join(d, "names.kx"), os.path.join(d, "extra.kx"))

    def check(m, t):
        m.expect(r"kiln-boot: module extra \(\d+ bytes\)", t)
        m.expect(rf"kiln: kernel image at .*, {BOOT_MODULES + 1} boot modules", t)
        expect_prompt(m, t)
        for bad in ("module notes", "module sub"):
            if bad in m.text():
                raise TestFailure(f"loader took {bad!r}\n" + m.tail())
    return check


def no_initrd(esp):
    """Without an initial ramdisk the drivers and servers still come up: the
    fs server makes a new volume, but init has nothing to start, glaze
    among it."""
    os.remove(os.path.join(esp, KILN, "initrd.img"))

    def check(m, t):
        m.expect(rf"kiln: kernel image at .*, {BOOT_MODULES - 1} boot modules", t)
        m.expect(r"kiln: starting scheduler", t)
        # 4 MiB holds the two checkpoint blocks and 31 whole segments.
        m.expect(r"fs: made a new volume on the ramdisk \(3976 KiB\)\n", t)
        m.expect(r"init: can't read /etc/init: E_NOENT\n", t)
        time.sleep(1)
        if "spawned task" in m.text() or PROMPT in m.text():
            raise TestFailure("init started something without /etc/init\n" + m.tail())
    return check


ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
BAD_INIT = """\
# What init does with entries it can only partly follow.
twice    ping      ping     private self=self self=self
missing  ping      ping     private self=self x=@nosuch
nowhere  ping      ping     private self=self x=elsewhere
# No handles given: its console (and the name server) by default.
hi       -         hello    find console
glaze    glaze     glaze    spawn console=@console/call,grant,trace,POWER fs=@fs/call,grant,trace,WRITE
"""


def bad_init(esp):
    """An initial ramdisk whose /etc/init gives handles init can't: two with
    one name, one of the shell's init doesn't hold, one to a service that
    isn't listed. init says which, and starts each service with the rest.
    A service given no handles gets init's console as `console`."""
    d = os.path.join(os.path.dirname(esp), "initrd")
    os.makedirs(os.path.join(d, "etc"))
    with open(os.path.join(d, "etc", "init"), "w") as f:
        f.write(BAD_INIT)
    kx = os.path.join(ROOT, "build", "kx")
    files = [f"{kx}/{p}.kx=/bin/{p}.kx" for p in ("glaze", "ping", "hello")] + [f"{d}/etc/init=/etc/init"]
    mkvol = os.path.join(ROOT, "tools", "kx", "target", "release", "mkvol")
    subprocess.run([mkvol, "-o", os.path.join(esp, KILN, "initrd.img"), "--size", str(4 << 20)] + files, check=True,
                   capture_output=True)

    def check(m, t):
        expect_prompt(m, t)
        for line in (r"init: 'twice': two handles called 'self'\n",
                     r"init: 'missing': x: init has no handle '@nosuch'\n",
                     r"init: 'nowhere': x: no handle to 'elsewhere' \(no service by that name above\)\n",
                     r"hello: find 'console': slot 2\n"):
            wait_serial(m, line, t)
        for name in ("twice", "missing", "nowhere", "hi"):
            wait_serial(m, rf"init: started '{name}' \(", t)
        run_cmd(m, "handles", r"\n\s+2\s+fs\s+client\s")
    return check


def run_cmd(m, cmd, pattern, timeout=10):
    """Type `cmd` at the prompt and wait for `pattern` in what follows."""
    start = len(m.text())
    m.type(cmd + "\r")
    deadline = time.monotonic() + timeout
    while True:
        f = re.search(pattern, m.text()[start:])
        if f:
            return f
        if time.monotonic() > deadline:
            raise TestFailure(f"{cmd!r}: timed out waiting for {pattern!r}\n" + m.tail())
        time.sleep(0.05)


def disk_persists(esp):
    """Files on the disk survive a reboot, and a power cut in the middle of
    writing: three boots of one NVMe disk image (no virtio disk, so the disk
    fs takes the NVMe one). The first makes the volume and writes to it,
    copying ping to /disk/bin, then powers off; the second finds it all,
    init starts ping from the disk, it runs a program from it, and is
    killed while overwriting a file thousands of times; the
    third mounts what the log holds, the last write whole or not at all.
    Nothing outside the kiln partition ever changes."""
    disk = nvme_image(os.path.join(os.path.dirname(esp), "disk.img"))
    before = outside_kiln_hash(disk)
    kiln = file_hash(disk, (0, KILN_FIRST))

    def first(m, t):
        expect_prompt(m, t)
        wait_serial(m, r"diskfs: made a new volume on the NVMe disk's kiln partition \(p4\) \(8072 KiB\)\n", t)
        run_cmd(m, "echo kept across reboots > /disk/note", PROMPT)
        run_cmd(m, "mkdir /disk/bin", PROMPT)
        run_cmd(m, "cp /bin/hello.kx /disk/bin/hello.kx", r"cp: \d+ bytes\n")
        # A program /etc/init lists: init starts it from here next time.
        run_cmd(m, "cp /bin/ping.kx /disk/bin/ping.kx", r"cp: \d+ bytes\n")
        m.type("poweroff\r")
        if m.wait_exit(15) != 0:
            raise TestFailure("poweroff didn't end QEMU\n" + m.tail())
        if file_hash(disk, (0, KILN_FIRST)) == kiln:
            raise TestFailure("nothing was written to the kiln partition")

    def second(m, t):
        expect_prompt(m, t)
        wait_serial(m, r"diskfs: mounted the NVMe disk's kiln partition \(p4\): replayed \d+ chunks in \d+ us: 3 files, 1 directory, \d+ bytes\n", t)
        # init preferred the disk's ping to the ramdisk's, and only that.
        wait_serial(m, r"init: started 'ping' \(ping\) from /disk as task \d+\n", t)
        wait_serial(m, r"init: started 'upper' \(filter upper\) as task \d+\n", t)
        run_cmd(m, "ping 100", r"100 round trips to the ping server")
        run_cmd(m, "cat /disk/note", r"kept across reboots\n")
        run_cmd(m, "run /disk/bin/hello.kx exit 6", r"run: task \d+ 'hello' exited with 6\n")
        # Overwrite a file 20000 times and pull the plug part way.
        m.type("fs disk churn /disk/churn 20000\r")
        time.sleep(0.3)
        if "fs churn: 20000 writes" in m.text():
            raise TestFailure("the churn finished before the plug was pulled: make it longer\n" + m.tail())
        m.close()

    def third(m, t):
        expect_prompt(m, t)
        f = wait_serial(m, r"diskfs: mounted the NVMe disk's kiln partition \(p4\): replayed \d+ chunks in \d+ us: (\d+) files, 1 directory, \d+ bytes(.*)\n", t)
        run_cmd(m, "cat /disk/note", r"kept across reboots\n")
        if f[1] == "4":
            # The file exists: it holds one whole pass, of the ones written.
            run_cmd(m, "cat /disk/churn", r"pass +\d+ of +20000\.{100,}")
        run_cmd(m, "run /disk/bin/hello.kx exit 7", r"exited with 7\n")
        if outside_kiln_hash(disk) != before:
            raise TestFailure("the disk changed outside the kiln partition")

    return Boot(first, nvme=disk, again=[second, third])


def disk_without_kiln_partition(esp):
    """A disk without a kiln data partition, like the development laptop's,
    is never written: the disk fs has nothing to mount, /disk refuses, and
    the image is byte for byte what it was."""
    disk = nvme_image(os.path.join(os.path.dirname(esp), "disk.img"), kiln=False)
    before = file_hash(disk)

    def check(m, t):
        expect_prompt(m, t)
        wait_serial(m, r"diskfs: no disk has a kiln data partition: nothing to mount\n", t)
        run_cmd(m, "echo x > /disk/x", r">: /disk/x: E_DEAD\n")
        run_cmd(m, "nvme", r"read-only \(no kiln data partition\)")
        run_cmd(m, "call 14 PART_WRITE =0 xx", r"E_PERM")
        m.type("poweroff\r")
        m.wait_exit(15)
        if file_hash(disk) != before:
            raise TestFailure("a disk without a kiln partition was written")

    return Boot(check, nvme=disk)


def no_ps2_controller(esp):
    """A machine without a PS/2 controller (common on new hardware): port
    0x64 reads 0xFF, and the console must not wait on it forever."""
    def check(m, t):
        expect_prompt(m, t)
        m.type("echo still-alive\r")
        m.expect(r"\nstill-alive\n", 10)
    return Boot(check, args=["-machine", "i8042=off"])


def panic_on_screen(esp):
    """A panic is on screen, after the kernel's log, in red: a machine
    without a serial port shows it nowhere else."""
    os.remove(os.path.join(esp, KILN, "names.kx"))

    def check(m, t):
        wait_serial(m, r"\*\*\* KERNEL PANIC: .*\n", t)
        time.sleep(0.3)
        rows, colors = screen(m)
        text = [r.rstrip() for r in rows]
        log = [i for i, r in enumerate(text) if r.startswith("kiln: kernel image at")]
        pan = [i for i, r in enumerate(text) if r.startswith("*** KERNEL PANIC: ")]
        if not log or not pan or log[0] > pan[0]:
            raise TestFailure("the log and the panic are not on screen, log first:\n"
                              + "\n".join("    | " + r for r in text if r))
        whole = "".join(text[pan[0]:])  # the message wraps across rows
        if "boot program 'names' is missing" not in whole:
            raise TestFailure(f"the panic on screen doesn't name the problem: {whole!r}")
        red, grey = bytes((0xF1, 0x4C, 0x4C)), bytes((0xC8, 0xC8, 0xC8))
        if {c for c in colors[pan[0]] if c} != {red} or {c for c in colors[log[0]] if c} != {grey}:
            raise TestFailure("the panic is not red, or the log is not grey")

    return Boot(check, monitor=True, debug_exit=False)


def no_serial_port(esp):
    """No COM1 at all, like most laptops: boot, type on the PS/2 keyboard and
    read the answer off the screen."""
    def check(m, t):
        wait_screen(m, r"^kiln> ", t)
        for key in "echo spark":
            hmp(m.monitor, "sendkey " + {" ": "spc"}.get(key, key))
            time.sleep(0.2)
        hmp(m.monitor, "sendkey ret")
        wait_screen(m, r"^spark\s*$", 10)

    return Boot(check, monitor=True, serial=False)


def usb_keyboard_only(esp):
    """The development laptop's situation: no serial port, and a full-speed
    (USB 1.1) keyboard. Type through it and read the answer off the screen."""
    def check(m, t):
        wait_screen(m, r"usb: ready, 1 controller, 1 keyboard", t)
        wait_screen(m, r"usb: 00:0\d\.0 port \d: 0627:0001 full speed, keyboard, typing into the console", 5)
        for key in "echo usb-only":
            hmp(m.monitor, "sendkey " + {" ": "spc", "-": "minus"}.get(key, key))
            time.sleep(0.1)
        hmp(m.monitor, "sendkey ret")
        wait_screen(m, r"^usb-only\s*$", 10)

    return Boot(check, monitor=True, serial=False, usb_keyboard="usb-kbd,bus=xhci.0,usb_version=1")


def usb_msi(esp):
    """An xHCI controller with MSI and no MSI-X (like the development
    laptop's): the kernel uses MSI, and typing works."""
    def check(m, t):
        wait_serial(m, r"usb: 00:0\d\.0 1b36:000d xHCI, 8 ports, MSI, 1 device", t)
        wait_serial(m, r"usb: ready, 1 controller, 1 keyboard", t)
        wait_serial(m, re.escape(PROMPT), t)
        for key in "echo msi":
            hmp(m.monitor, "sendkey " + {" ": "spc"}.get(key, key))
            time.sleep(0.1)
        hmp(m.monitor, "sendkey ret")
        m.expect(r"\nmsi\n", 10)

    return Boot(check, monitor=True, xhci="qemu-xhci,id=xhci,msi=on,msix=off", usb_keyboard=True)


def usb_polled(esp):
    """An xHCI controller with neither MSI nor MSI-X: the driver polls it,
    and typing still works."""
    def check(m, t):
        # The prompt and the driver's lines come in either order.
        wait_serial(m, r"usb: 00:0\d\.0 1b36:000d xHCI, 8 ports, polled \(no MSI\), 1 device", t)
        wait_serial(m, r"usb: ready, 1 controller, 1 keyboard", t)
        wait_serial(m, re.escape(PROMPT), t)
        for key in "echo polled":
            hmp(m.monitor, "sendkey " + {" ": "spc"}.get(key, key))
            time.sleep(0.1)
        hmp(m.monitor, "sendkey ret")
        m.expect(r"\npolled\n", 10)

    return Boot(check, monitor=True, xhci="qemu-xhci,id=xhci,msi=off,msix=off", usb_keyboard=True)


def power_button(esp):
    """The power button (QEMU's system_powerdown): an ACPI fixed event, so
    the SCI, a level-triggered interrupt the kernel holds masked until the
    ACPI server has dealt with it. The server powers off through \\_S5."""
    def check(m, t):
        wait_serial(m, r"acpi: ready: .*SCI on IRQ 9", t)
        expect_prompt(m, t)
        hmp(m.monitor, "system_powerdown")
        m.expect(r"acpi: power button pressed: powering off", 10)
        status = m.wait_exit(15)
        if status != 0:
            raise TestFailure(f"QEMU exited with status {status}\n" + m.tail())

    return Boot(check, monitor=True)


def no_pit(esp):
    """No PIT, and a CPU that doesn't report its TSC frequency (QEMU's
    qemu64): the kernel gives up on the PIT and measures the TSC against the
    ACPI PM timer. Under TCG, whatever the run uses: OVMF itself doesn't
    start under KVM without a PIT."""
    def check(m, t):
        f = m.expect(r"kiln: tickless: TSC (\d+) MHz \(measured against the ACPI PM timer\)", t)
        if not 100 <= int(f[1]) <= 20000:
            raise TestFailure(f"TSC {f[1]} MHz is not plausible")
        expect_prompt(m, t)
        # The clock keeps pace with the host's: kernel uptime advances by
        # about the wall-clock time between two `stats`.
        def uptime():
            m.type("stats\r")
            u = float(m.expect(r"uptime\s+([\d.]+) s", 10)[1])
            expect_prompt(m, 10)
            return u, time.monotonic()
        u0, w0 = uptime()
        time.sleep(2)
        u1, w1 = uptime()
        ratio = (u1 - u0) / (w1 - w0)
        if not 0.8 < ratio < 1.25:
            raise TestFailure(f"kernel time ran at {ratio:.2f}x wall-clock time: the PM timer measurement is off")
    return Boot(check, args=["-machine", "pit=off"], accel="tcg", cpu="qemu64,+smep,+smap")


def no_acpi(esp):
    """`acpi=off`: OVMF's own minimal tables, without a MADT, FADT or MCFG.
    The kernel falls back to the 8259 PIC for device IRQs (typing on serial
    needs COM1's IRQ 4), and reaches PCI configuration space through ports
    0xCF8/0xCFC: the edu driver's self-test, MSI and DMA included, still
    passes, and so does the rng driver's (its virtio capabilities read
    through the ports). The ACPI server finds no DSDT, says so, and keeps
    answering."""
    def check(m, t):
        m.expect(r"kiln: ACPI: no MADT; interrupts go through the 8259 PIC", t)
        m.expect(r"device IRQs through the 8259 PIC", t)
        m.expect(r"kiln: PCI: no MCFG, configuration space through ports 0xCF8/0xCFC", t)
        m.expect(r"kiln: PCI 00:02\.0 1234:11e8 QEMU unclassified device, MSI\n", t)
        expect_prompt(m, t)
        m.type("echo via-the-pic\r")
        m.expect(r"\nvia-the-pic\n", 10)
        m.type("edu\r")
        m.expect(r"edu: ok: .*10! = 3628800 by MSI.*DMA 4096 bytes there and back", 15)
        m.type("rng test\r")
        m.expect(r"rng: ok: virtio rng 00:08\.0, .* 3 rounds of 8 reads", 15)
        # No DSDT: the ACPI server says so, and still answers.
        wait_serial(m, r"acpi: FAILED while loading the AML namespace: not found", 5)
        m.type("acpi\r")
        m.expect(r"\nacpi: FAILED while loading the AML namespace: not found\n", 10)
    return Boot(check, args=["-machine", "acpi=off"])


def no_virtio_rng(esp):
    """No virtio entropy device: the rng driver finds none, and answers
    every request with E_UNSUPPORTED (and says why to a self-test)."""
    def check(m, t):
        expect_prompt(m, t)
        if "claimed by 'rng'" in m.text():
            raise TestFailure("the rng driver claimed a device\n" + m.tail())
        m.type("rng\r")
        m.expect(r"\nrng 32: E_UNSUPPORTED\n", 10)
        m.type("rng test\r")
        m.expect(r"\nrng test: E_UNSUPPORTED: no virtio entropy device \(E_UNSUPPORTED\)\n", 10)
    return Boot(check, virtio_rng=False)


def virtio_transitional(esp):
    """A transitional virtio entropy device (legacy and modern, PCI device
    ID 1af4:1005, as QEMU makes one without disable-legacy=on): the rng
    driver takes it, through its modern capabilities."""
    def check(m, t):
        m.expect(r"kiln: PCI 00:08\.0 1af4:1005 Red Hat unclassified device, MSI-X\n", t)
        expect_prompt(m, t)
        m.type("rng test\r")
        m.expect(r"rng: ok: virtio rng 00:08\.0, features 0x100000000/.* 3 rounds of 8 reads", 15)
        m.type("rng 8\r")
        m.expect(r"\nrng: 8 bytes:( [0-9a-f]{2}){8}\n", 10)
    return Boot(check, virtio_rng=False, args=["-device", "virtio-rng-pci,disable-legacy=off,addr=08.0"])


def virtio_rate_limited(esp):
    """A virtio entropy device that may give 100 bytes a minute: three
    32-byte reads get all they ask for, the fourth the 4 bytes left (the
    device fills its buffer only part way, and the driver passes on only
    what it wrote), and the fifth waits (glaze gives up after 10 s)."""
    def check(m, t):
        expect_prompt(m, t)
        for _ in range(3):
            m.type("rng 32\r")
            m.expect(r"\nrng: 32 bytes:( [0-9a-f]{2}){32}\n", 10)
        m.type("rng 32\r")
        m.expect(r"\nrng: 4 bytes:( [0-9a-f]{2}){4}\n", 10)
    return Boot(check, virtio_rng=False, args=["-device", "virtio-rng-pci,disable-legacy=on,addr=08.0,max-bytes=100,period=60000"])


def rtc_boot(base, secs):
    """The CMOS clock set to `base` (QEMU's -rtc, `secs` seconds since 1970)
    when the machine starts: the kernel reads its BCD registers and its
    century register, and the time service counts on from there. (OVMF
    rewrites the century register for years 1998-2097, its range.)"""
    def check(m, t):
        expect_prompt(m, t)
        m.type("time\r")
        f = m.expect(r"\n(\w+day [^\n]+ UTC) \((-?\d+), from the CMOS clock\)\n", 10)
        now = int(f[2])
        if f[1] != date_of(now) or not secs <= now <= secs + 60:
            raise TestFailure(f"time says {f[1]!r} ({now}), expected {date_of(secs)!r} or a little later\n" + m.tail())
    return Boot(check, args=["-rtc", f"base={base}"])


def rtc_2085(esp):
    """The last two digits alone would make it 1985."""
    return rtc_boot("2085-07-04T12:00:00", 3645086400)


def rtc_1998(esp):
    return rtc_boot("1998-12-31T23:59:30", 915148770)


def pci_bridges(esp):
    """Two PCIe root ports, one empty and one with a USB controller behind
    it (the laptop's GPU sits behind such a port): the kernel finds devices
    on the buses behind bridges, and says which bridge has nothing behind."""
    def check(m, t):
        m.expect(r"kiln: PCI 00:0\d\.0 1b36:000c Red Hat PCI bridge to buses 01-01\n", t)
        m.expect(r"kiln: PCI 02:00\.0 1b36:000d Red Hat USB xHCI controller, MSI-X\n", t)
        m.expect(r"kiln: PCI: nothing answers on buses 01-01, behind bridge 00:0\d\.0\n", t)
        expect_prompt(m, t)
        if "nothing answers on buses 02" in m.text():
            raise TestFailure("bus 2 reported empty\n" + m.tail())
    return Boot(check, args=["-device", "pcie-root-port,id=rp1,chassis=1", "-device", "pcie-root-port,id=rp2,chassis=2",
                             "-device", "qemu-xhci,bus=rp2"])


def reboot(esp):
    """`reboot` resets through the FADT's reset register (QEMU's: 0xF to port
    0xCF9). With -no-reboot QEMU exits on a reset, with status 0."""
    def check(m, t):
        expect_prompt(m, t)
        m.type("reboot\r")
        m.expect(r"kiln: reset: writing 0xf to the FADT reset register \(I/O port 0xcf9\)", 10)
        status = m.wait_exit(10)
        if re.search(r"kiln: reset: (pulsing|through|by)", m.text()) or status != 0:
            raise TestFailure(f"the FADT reset didn't work (exit status {status})\n" + m.tail())
    return Boot(check)


def loader_above_4gib(esp):
    """With 4 GiB of RAM, OVMF loads the loader above 4 GiB (q35 puts part
    of the RAM above the PCI hole), as real firmware on a machine with lots
    of RAM may. The loader's code is still running from that address when it
    switches to the kernel's page tables, so they must map it there."""
    def check(m, t):
        f = m.expect(r"kiln-boot: loader at (0x[0-9a-f]+) \(", t)
        if int(f[1], 16) < 4 << 30:
            raise TestFailure(f"the loader is at {f[1]}, below 4 GiB: this scenario tests nothing")
        expect_prompt(m, t)
    return Boot(check, memory="4G")


SCENARIOS = [kernel_missing, kernel_truncated, kernel_not_elf, kernel_entry_in_data, module_missing, module_corrupt, extra_files, no_initrd, bad_init,
             disk_persists, disk_without_kiln_partition, no_ps2_controller,
             panic_on_screen, no_serial_port, no_pit, no_acpi, reboot, pci_bridges, no_virtio_rng, virtio_transitional, virtio_rate_limited, rtc_2085, rtc_1998, usb_keyboard_only, usb_msi, usb_polled, power_button, loader_above_4gib]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--qemu", default="qemu-system-x86_64")
    ap.add_argument("--ovmf-code", required=True)
    ap.add_argument("--ovmf-vars", required=True, help="pristine OVMF variable store (copied per boot)")
    ap.add_argument("--esp", default="build/esp")
    ap.add_argument("--accel", default="tcg", help="e.g. kvm,kernel-irqchip=split")
    ap.add_argument("--cpu", default="qemu64,+smep,+smap")
    ap.add_argument("--memory", default="256M")
    ap.add_argument("--work", default="build/boot-test")
    ap.add_argument("--boot-timeout", type=float, default=60)
    ap.add_argument("-k", metavar="SUBSTR", help="run only scenarios whose name contains SUBSTR")
    args = ap.parse_args()

    scenarios = [s for s in SCENARIOS if not args.k or args.k in s.__name__]
    shutil.rmtree(args.work, ignore_errors=True)
    passed = 0
    t0 = time.monotonic()
    for scenario in scenarios:
        name = scenario.__name__
        d = os.path.join(args.work, name)
        esp = os.path.join(d, "esp")
        shutil.copytree(args.esp, esp)
        vars_copy = os.path.join(d, "OVMF_VARS.fd")
        shutil.copy(args.ovmf_vars, vars_copy)
        boot = scenario(esp)
        if not isinstance(boot, Boot):
            boot = Boot(boot)
        monitor = os.path.abspath(os.path.join(d, "monitor.sock")) if boot.monitor else None
        cmd = qemu_command(args.qemu, boot.accel or args.accel, boot.cpu or args.cpu, boot.memory or args.memory, args.ovmf_code, vars_copy, esp,
                           monitor, serial=boot.serial, debug_exit=boot.debug_exit, xhci=boot.xhci,
                           usb_keyboard=boot.usb_keyboard, nvme=boot.nvme, virtio_rng=boot.virtio_rng) + boot.args
        start = time.monotonic()
        try:
            for i, check in enumerate([boot.check] + boot.again):
                log = os.path.join(d, "serial.log" if i == 0 else f"serial-{i + 1}.log")
                m = Machine(cmd, log)
                m.monitor = monitor
                if monitor:
                    deadline = time.monotonic() + 5
                    while not os.path.exists(monitor) and time.monotonic() < deadline:
                        time.sleep(0.05)
                try:
                    check(m, args.boot_timeout)
                finally:
                    m.close()
        except TestFailure as e:
            print(f"FAIL  {name}\n  {e}")
        else:
            passed += 1
            print(f"ok    {name} ({time.monotonic() - start:.1f} s)")
    print(f"\n{passed}/{len(scenarios)} boot scenarios passed in {time.monotonic() - t0:.1f} s (logs: {args.work}/*/serial.log)")
    sys.exit(0 if passed == len(scenarios) else 1)


if __name__ == "__main__":
    main()
