#!/usr/bin/env python3
"""Boot kiln in QEMU and drive the glaze shell over the serial port.

Run it through `make test`, which builds the image and passes the QEMU and
OVMF paths. The whole suite shares one boot (booting is the slow part), so
the tests run in order and later ones may rely on earlier ones; the run stops
at the first failure.

QEMU runs headless with COM1 on our stdin/stdout and an `isa-debug-exit`
device, so a kernel panic ends the run right away (exit status 33) instead of
hanging until a timeout. Everything QEMU prints goes to the log file.

Exit status: 0 if every test passed, 1 otherwise.
"""

import argparse
import collections
import hashlib
import base64
import datetime
import os
import re
import socket
import subprocess
import sys
import threading
import time

import wat2wasm

PROMPT = "kiln> "
ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
PANIC_EXIT = (0x10 << 1) | 1  # kernel: arch::qemu_exit(0x10)
# The kernel's task slots (slot 0 is idle).
TASK_RS = os.path.join(os.path.dirname(__file__), "..", "kernel", "src", "task.rs")
MAX_TASKS = int(re.search(r"pub const MAX_TASKS: usize = (\d+);", open(TASK_RS).read())[1])
# The boot tasks, in the order of the kernel's boot manifest (tasks 1, 2, ...),
# and the services init starts, in the order /etc/init lists them (the next
# tasks). The tests find tasks by name; these say where each should be.
BOOT_RS = os.path.join(os.path.dirname(__file__), "..", "kernel", "src", "boot.rs")
BOOT_TASKS = re.findall(r'^        name: "(\w+)",$', open(BOOT_RS).read(), re.M)


def boot_privileges():
    """Each boot task's privileges, as `ps` shows them, from the manifest."""
    privs = {}
    for block in open(BOOT_RS).read().split("BootTask {")[2:]:
        name = re.search(r'name: "(\w+)"', block)[1]
        flag = lambda f: re.search(rf"^        {f}: true,$", block, re.M) is not None
        privs[name] = "".join(c if flag(f) else "-" for f, c in (("driver", "d"), ("pci", "p"), ("acpi", "a"), ("spawn", "s")))
    return privs


BOOT_PRIVILEGES = boot_privileges()
# What `ps` may show for the console between commands. QEMU's UART takes
# each byte at once, so the console is always back in recv. A UART that
# sends at line rate (tools/bochs.py's) interrupts the console while glaze
# runs, and the kernel switches to a woken driver at once only from idle:
# the console may be waiting its turn there.
CONSOLE_STATES = ("recv-blocked",)
INIT_CONF = os.path.join(os.path.dirname(__file__), "..", "initrd", "etc", "init")
INIT_SERVICES = [line.split()[0] for line in open(INIT_CONF) if line.strip() and line[0] not in "# \t"]
# Those init lets spawn (the `spawn` option).
INIT_SPAWNERS = [line.split()[0] for line in open(INIT_CONF) if line.strip() and line[0] not in "# \t" and "spawn" in line.split()[3:]]


class TestFailure(Exception):
    pass


class Machine:
    """A running QEMU whose serial output we can wait on and type into."""

    def __init__(self, cmd, log_path):
        self.log = open(log_path, "wb")
        self.proc = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
        )
        self.raw = ""  # everything received, decoded
        self.pos = 0  # how far into the cleaned text expect() has consumed
        self.cond = threading.Condition()
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        while True:
            chunk = self.proc.stdout.read1(4096)
            if not chunk:
                break
            self.log.write(chunk)
            self.log.flush()
            with self.cond:
                self.raw += chunk.decode("utf-8", "replace")
                self.cond.notify_all()
        with self.cond:
            self.cond.notify_all()

    def text(self):
        """All output so far, without colour codes or carriage returns."""
        return ANSI.sub("", self.raw).replace("\r", "")

    def expect(self, pattern, timeout=15.0):
        """Wait for `pattern` (a regex) after the last match; consume up to it."""
        rx = re.compile(pattern)
        deadline = time.monotonic() + timeout
        with self.cond:
            while True:
                text = self.text()
                m = rx.search(text, self.pos)
                panic = text.find("KERNEL PANIC", self.pos)
                if m and (panic < 0 or m.end() <= panic):
                    # What was expected came before any panic (both can
                    # arrive in one read).
                    self.pos = m.end()
                    return m
                if panic >= 0:
                    # The kernel exits QEMU right after printing; wait for
                    # that so the whole message is in the report.
                    self.cond.wait_for(lambda: not self.reader.is_alive(), timeout=3)
                    raise TestFailure("kernel panic:\n" + self.tail())
                if self.proc.poll() is not None and not self.reader.is_alive():
                    raise TestFailure(
                        f"QEMU exited (status {self.proc.returncode}) while waiting for "
                        f"{pattern!r}\n" + self.tail()
                    )
                left = deadline - time.monotonic()
                if left <= 0:
                    raise TestFailure(f"timed out waiting for {pattern!r}\n" + self.tail())
                self.cond.wait(min(left, 0.5))

    def type(self, s):
        """Type `s` on COM1 (the console driver turns \\r into \\n)."""
        self.proc.stdin.write(s.encode())
        self.proc.stdin.flush()

    def run(self, cmd, timeout=15.0):
        """Run a glaze command and return what it printed before the next prompt."""
        self.type(cmd + "\r")
        self.expect(re.escape(cmd) + "\n", timeout)  # glaze's echo of the line
        start = self.pos
        m = self.expect(re.escape(PROMPT), timeout)
        return self.text()[start : m.start()]

    def wait_exit(self, timeout):
        try:
            return self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            raise TestFailure(f"QEMU still running after {timeout} s\n" + self.tail())

    def tail(self, lines=25):
        t = self.text().rstrip("\n").split("\n")
        return "\n".join("    | " + l for l in t[-lines:])

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()
        self.reader.join(2)
        self.log.close()


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def check(cond, msg, output=None):
    if not cond:
        if output is not None:
            msg += "\n" + "\n".join("    | " + l for l in output.rstrip("\n").split("\n"))
        raise TestFailure(msg)


def ps(m):
    """Run `ps` and return {name: (tid, state, pages, restarts, base, privileges)}."""
    out = m.run("ps")
    rows = {}
    for line in out.split("\n"):
        f = re.match(r"\s*(\d+)\s+(\S+)\s+(\S+)\s+[\d.]+\s+(\d+)\s+(\d+)\s+([dpas-]{4})\s+0x([0-9a-f]+)\s*$", line)
        if f:
            rows[f[2]] = (int(f[1]), f[3], int(f[4]), int(f[5]), int(f[7], 16), f[6])
    check(rows, "ps printed no task rows", out)
    return rows


def free_kib(m):
    """Free memory plus what tasks' page tables use: how many table frames
    a task needs depends on where its image landed, so reloading a task
    changes free memory alone, but not this."""
    out = m.run("stats")
    f = re.search(r"memory\s+(\d+) KiB free of (\d+) KiB .*, (\d+) KiB in task page tables", out)
    check(f, "stats printed no memory line", out)
    return int(f[1]) + int(f[3])


# ---------------------------------------------------------------------------
# Tests (in order; they share one boot)
# ---------------------------------------------------------------------------


BOOT_PROGRAMS = ("console", "edu", "xhci", "acpi", "ramdisk", "fs", "nvme", "names", "init", "rng", "vblk")
# What the initial ramdisk's /bin holds: what init starts, and hello.
INITRD_PROGRAMS = ("glaze", "ping", "filter", "time", "wasm", "hello")
# The boot programs and the initial ramdisk.
BOOT_MODULES = len(BOOT_PROGRAMS) + 1


def test_boot(m, st):
    # The framebuffer's size comes from the mode (stride x height), not from
    # what the GOP reports: on a discrete GPU that can be the whole BAR.
    f = m.expect(r"kiln-boot: framebuffer (\d+)x(\d+) at 0x[0-9a-f]+ \(stride (\d+), (\d+) KiB\)", timeout=st.boot_timeout)
    w, h, stride, kib = map(int, f.groups())
    check(stride >= w and kib == stride * h * 4 // 1024, f"framebuffer size {kib} KiB, expected {stride * h * 4 // 1024}")
    m.expect(r"kiln-boot: ACPI RSDP at 0x[0-9a-f]+\n")
    # The loader reads each boot program from \\kiln on the ESP...
    sizes = {}
    while len(sizes) < BOOT_MODULES:
        f = m.expect(r"kiln-boot: module (\w+) \((\d+) bytes\)\n")
        sizes[f[1]] = int(f[2])
    for p in BOOT_PROGRAMS + ("initrd",):
        file = p + (".img" if p == "initrd" else ".kx")
        want = os.path.getsize(os.path.join(st.esp, "kiln", file))
        check(sizes.get(p) == want, f"loader read {file} as {sizes.get(p)} bytes, the file has {want}")
    m.expect(r"kiln-boot: exiting boot services")
    # ...and the kernel sees them as modules.
    m.expect(r"kiln: microkernel booting")
    m.expect(rf"kiln: kernel image at 0xffffffff80000000 \(phys 0x[0-9a-f]+, \d+ KiB\), {BOOT_MODULES} boot modules")
    # QEMU q35's ACPI tables, as the kernel reads them.
    m.expect(r"kiln: ACPI 2\.0\+ \(BOCHS\), XSDT with \d+ tables\n")
    m.expect(r"kiln: ACPI MADT: 1 CPUs, I/O APIC 0 at 0xfec00000 \(GSI 0\+\), IRQ 0 -> GSI 2 \(edge high\)")
    m.expect(r"kiln: ACPI FADT: SCI IRQ 9, PM timer at port 0x608 \(24-bit\), reset: 0xf to I/O port 0xcf9, 8042 present\n")
    m.expect(r"kiln: ACPI MCFG: PCI segment 0 configuration space at 0x[0-9a-f]+, buses 0-255\n")
    m.expect(r"kiln: NX on, SMEP on, SMAP on, kernel write protection on")
    m.expect(r"kiln: user tasks have the FPU: x87(?:, SSE and AVX| and SSE), saved with F?XSAVE\n")
    m.expect(r"kiln: task load addresses are random, from (RDRAND|the TSC)")
    m.expect(r"kiln: I/O APIC 0 at 0xfec00000: GSI 0-23\n")
    m.expect(r"kiln: GDT/TSS/IDT loaded, syscall/sysret on, device IRQs through the I/O APIC\n")
    # The DMA pool, low enough for edu's 28-bit DMA, and the PCI devices
    # QEMU's q35 has with the two the harness adds.
    f = m.expect(r"kiln: DMA pool: 4096 KiB at (0x[0-9a-f]+)\n")
    check(int(f[1], 16) + (4 << 20) <= 256 << 20, f"DMA pool at {f[1]} reaches past 256 MiB")
    m.expect(r"kiln: PCI 00:00\.0 8086:29c0 Intel host bridge\n")
    m.expect(r"kiln: PCI 00:02\.0 1234:11e8 QEMU unclassified device, MSI\n")
    m.expect(r"kiln: PCI 00:03\.0 1b36:000d Red Hat USB xHCI controller, MSI-X\n")
    m.expect(r"kiln: PCI 00:04\.0 1b36:0010 Red Hat NVMe controller, MSI-X\n")
    m.expect(r"kiln: PCI 00:09\.0 1af4:1042 Red Hat storage controller, MSI-X\n")
    m.expect(r"kiln: PCI 00:1f\.2 8086:2922 Intel SATA controller \(AHCI\), MSI\n")
    m.expect(r"kiln: PCI: 10 functions\n")
    m.expect(r"kiln: \d+ kernel stacks of \d+ KiB, each above an unmapped guard page")
    f = m.expect(r"kiln: started tasks [\d, -]+ 'console' at 0x([0-9a-f]+)\s")
    st.boot_bases = {"console": int(f[1], 16)}
    m.expect(r"kiln: starting scheduler")
    # init starts the rest from the initial ramdisk, as /etc/init lists
    # them: glaze last, with handles to the servers before it.
    for task in ("ping", "time", "glaze"):
        f = m.expect(rf"kiln: task \d+ 'init' spawned task \d+ '{task}' \(\d+ pages\) at 0x([0-9a-f]+)\s")
        st.boot_bases[task] = int(f[1], 16)
    m.expect(r"Type 'help' for a list of commands\.")
    m.expect(re.escape(PROMPT))
    # QEMU's UART takes each byte at once: the console writes it directly.
    check("console: COM1 sends at line rate" not in m.text(), "the console took QEMU's UART for a slow one", m.tail())
    # The USB driver prints what it found when it is ready, before or after
    # glaze's prompt: wait for it, so it doesn't land in a later test's output.
    wait_for(m, r"usb: ready, 1 controller, 1 keyboard\n", 20)
    wait_for(m, r"nvme: ready: QEMU NVMe Ctrl, 64\.0 MiB, GPT with 4 partitions, largest free space 9\.9 MiB, kiln data on p4\n", 20)
    wait_for(m, r"vblk: ready: virtio disk kiln-vblk, 64\.0 MiB, GPT with 4 partitions, largest free space 9\.9 MiB, kiln data on p4\n", 20)
    wait_for(m, r"acpi: ready: DSDT and 1 SSDTs in \d+ ms, \d+ KiB, SCI on IRQ 9, 0 warnings\n", 20)
    # The ramdisk starts with the initial ramdisk image, which the fs
    # server mounts; init starts the service /etc/init lists.
    wait_for(m, r"fs: mounted: replayed 0 chunks in \d+ us: 7 files, 2 directories, \d+ bytes\n", 20)
    wait_for(m, r"kiln: task \d+ 'init' spawned task \d+ 'shout' \(\d+ pages\) at 0x[0-9a-f]+\n", 20)
    wait_for(m, r"init: started 'shout' \(filter upper\) as task \d+, pipe registered\n", 20)
    # The disk fs makes a new volume on the virtio test disk's
    # kiln partition (preferred to the NVMe disk's): a fresh image every run.
    # init found no /disk/bin there, and started everything from the ramdisk.
    wait_for(m, r"diskfs: made a new volume on the virtio disk's kiln partition \(p4\) \(8072 KiB\)\n", 20)
    check("from /disk" not in m.text(), "init started something from an empty disk", m.tail())


def test_boot_log_on_screen(m, st):
    """The console starts by reprinting the kernel's log (a machine without
    serial has no other record of the boot), then glaze's banner. The boot
    log is longer than QEMU's 50-row screen, so its first lines have
    scrolled off the top: the screen starts in the kernel's log, and its
    lines come in order."""
    time.sleep(0.3)
    rows, _ = read_screen(*screendump(st.monitor, "build/test-screen.ppm"))
    text = [r.rstrip() for r in rows]
    def row(prefix):
        hits = [i for i, r in enumerate(text) if r.startswith(prefix)]
        check(hits, f"{prefix!r} is not on screen:\n" + "\n".join("    | " + r for r in text if r))
        return hits[0]
    check(text[0].startswith("kiln: "), f"the screen doesn't start in the kernel's log: {text[0]!r}")
    order = [row("kiln: ACPI MADT:"), row("kiln: PCI: "), row("kiln: starting scheduler"),
             row("kiln - a tiny x86_64 microkernel"), row("kiln> ")]
    check(order == sorted(order), f"boot log and banner out of order on screen: rows {order}")


def wait_for(m, pattern, timeout):
    """Wait for `pattern` anywhere in the serial output so far, without
    moving the read position."""
    deadline = time.monotonic() + timeout
    while not re.search(pattern, m.text()):
        if time.monotonic() > deadline:
            raise TestFailure(f"timed out waiting for {pattern!r}\n" + m.tail())
        time.sleep(0.05)


def sendkeys(st, keys, gap=0.05, hold=None):
    """Type on QEMU's USB keyboard (QEMU key names, space separated), each
    key held for `hold` ms (QEMU's default: 100)."""
    for k in keys.split():
        hmp(st.monitor, "sendkey " + k + (f" {hold}" if hold else ""))
        time.sleep(gap)


def spell(text):
    names = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret"}
    return " ".join(names.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text)


# The NVMe test disk: a GPT laid out like the laptop's (an EFI system
# partition, a Linux one, a gap, a second ESP named TESSERA, free space to
# the end), with marked blocks to read back, and a kiln data partition
# (8 MiB) in the free space after TESSERA: the one place the driver may
# write. (Not the last block: that is the backup GPT header, which the
# firmware repairs if it is damaged.)
NVME_BLOCKS = 64 * 2048
NVME_MARKS = {2048: b"kiln nvme test: first block of p1", 131000: b"kiln nvme test: in the free space at the end"}
KILN_GUID = "C4105330-E0F2-495C-B98B-C2EB6660A105"
KILN_FIRST, KILN_SIZE = 94208, 16384


def nvme_image(path="build/test-nvme.img", kiln=True):
    """A fresh test disk (with a kiln partition unless `kiln` is false)."""
    path = os.path.abspath(path)
    with open(path, "wb") as f:
        f.truncate(NVME_BLOCKS * 512)
    table = "\n".join([
        "label: gpt",
        "label-id: 01234567-89AB-CDEF-0123-456789ABCDEF",
        'start=2048, size=16384, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name="EFI system"',
        'start=18432, size=65536, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name="root"',
        'start=86016, size=8192, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, uuid=3C1E3DEA-64C4-4035-905C-8C422027DB3E, name="TESSERA"',
        *([f'start={KILN_FIRST}, size={KILN_SIZE}, type={KILN_GUID}, name="kiln"'] if kiln else []),
    ]) + "\n"
    subprocess.run(["sfdisk", "-q", path], input=table.encode(), check=True, capture_output=True)
    with open(path, "r+b") as f:
        for lba, mark in NVME_MARKS.items():
            f.seek(lba * 512)
            f.write(mark)
    return path


def file_hash(path, skip=None):
    """The file's SHA-256, leaving out blocks `skip` = (first, count)."""
    with open(path, "rb") as f:
        data = f.read()
    if skip:
        data = data[: skip[0] * 512] + data[(skip[0] + skip[1]) * 512 :]
    return hashlib.sha256(data).hexdigest()


def outside_kiln_hash(path):
    """The test disk's hash, all but the kiln partition: what the driver
    may never change."""
    return file_hash(path, (KILN_FIRST, KILN_SIZE))


# The disk drivers, NVMe and virtio block, serve the same protocol (through
# ulib::disk), and glaze has the same commands for both: the checks below
# take the driver's name. Each has its own test image, laid out the same.
DISK_HEAD = {
    "nvme": (r"^nvme: 00:04\.0 QEMU NVMe Ctrl, firmware \S+, NVMe 1\.4, MSI-X, (\d+) interrupts?$",
             r"^nvme: namespace 1: 131072 blocks of 512 bytes \(64\.0 MiB\); "),
    "vblk": (r"^vblk: 00:09\.0 virtio block, features 0x100000200/0x[0-9a-f]+, queue of 16, (\d+) interrupts?, \d+ flush(es)?$",
             r"^vblk: kiln-vblk: 131072 sectors of 512 bytes \(64\.0 MiB\); "),
}


def check_disk(m, name):
    """`nvme` or `vblk`: the device (MSI-X, and its interrupts arrive), its
    size, the partition table as sfdisk wrote it, and the free space."""
    out = m.run(name)
    head, size = DISK_HEAD[name]
    f = re.search(head, out, re.M)
    check(f, "no device line", out)
    check(int(f[1]) > 0, "no interrupts came", out)
    check(re.search(size + r"\d+ blocks? read, \d+ written, all to p4 \(kiln data\)$", out, re.M), "no size line", out)
    check(re.search(rf"^{name}: GPT, disk 01234567-89ab-cdef-0123-456789abcdef: 4 partitions$", out, re.M), "no table line", out)
    rows = re.findall(rf"^{name}:   (p\d+|free) +(\d+)-(\d+) +([\d.]+ \w+)  (.*)$", out, re.M)
    want = [
        ("p1", "2048", "18431", "8.0 MiB", 'EFI system "EFI system"'),
        ("p2", "18432", "83967", "32.0 MiB", 'Linux filesystem "root"'),
        ("p3", "86016", "94207", "4.0 MiB", 'EFI system "TESSERA"'),
        ("p4", "94208", "110591", "8.0 MiB", 'kiln data "kiln"'),
        ("free", "83968", "86015", "1.0 MiB", "(not a partition)"),
        ("free", "110592", "131038", "9.9 MiB", "(not a partition)"),
    ]
    check(rows == want, f"partitions and free space {rows}, expected {want}", out)


def check_disk_read(m, name):
    """`nvme read` / `vblk read`: the protective MBR's signature, the marked
    blocks, and past the end refused."""
    out = m.run(f"{name} read 0")
    check(re.search(r"^01f0  (00 ){14}55 aa ", out, re.M), "block 0 has no MBR signature", out)
    for lba, mark in NVME_MARKS.items():
        out = m.run(f"{name} read {lba}")
        data = bytes.fromhex("".join(re.findall(r"^[0-9a-f]{4}  ((?:[0-9a-f]{2} ){16})", out, re.M)).replace(" ", ""))
        check(data == mark + bytes(512 - len(mark)), f"block {lba} isn't {mark!r} and zeroes", out)
        check(len(re.findall(r"^[0-9a-f]{4}  ", out, re.M)) == 32, f"block {lba} isn't 32 rows", out)
    out = m.run(f"{name} read {NVME_BLOCKS}")
    check(f"{name} read {NVME_BLOCKS}: E_INVAL" in out, "a read past the end wasn't refused", out)
    before = re.search(r"\); (\d+) blocks? read", m.run(name))
    m.run(f"{name} read 2048")
    after = re.search(r"\); (\d+) blocks? read", m.run(name))
    check(before and after and int(after[1]) == int(before[1]) + 1, "reading a block didn't read it once")


def fnv1a(data):
    h = 0xcbf29ce484222325
    for b in data:
        h = ((h ^ b) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return h


def check_disk_sum(m, st, name, image_path):
    """Hundreds of blocks in a row (the queue wraps several times) checksum
    to what the image holds: the partition entries, and a stretch of p1
    around its marked block."""
    with open(image_path, "rb") as f:
        image = f.read()
    for lba, n in ((2, 32), (2000, 300)):
        out = m.run(f"{name} sum {lba} {n}", timeout=30)
        f = re.search(rf"^{name} sum: {n} blocks from {lba}: fnv1a ([0-9a-f]{{16}}) in (\d+) ms$", out, re.M)
        check(f, "no checksum", out)
        want = fnv1a(image[lba * 512:(lba + n) * 512])
        check(int(f[1], 16) == want, f"blocks {lba}+{n} checksum {f[1]}, the image's is {want:016x}", out)
    if not getattr(st, f"{name}_timed", False):
        st.info.append(f"{name}: 300 blocks (150 KiB, 900 messages) in {f[2]} ms")
        setattr(st, f"{name}_timed", True)


def check_disk_restart(m, st, name, bdf, tid, ready, image_path):
    """The driver dies: the kernel shuts the device off and releases it;
    the restarted driver resets it and reads the table again."""
    start = m.pos
    out = m.run(f"{name} crash", timeout=15)
    check(f"{name} crash: E_DEAD" in out, "the crash call didn't fail with E_DEAD", out)
    m.pos = start
    m.expect(rf"kiln: PCI {bdf} released: its driver died", 10)
    m.expect(rf"kiln: restarted task {tid} '{name}'", 10)
    m.expect(rf"kiln: PCI {bdf} claimed by '{name}'", 10)
    m.expect(ready, 15)
    check_disk(m, name)
    check_disk_read(m, name)
    check_disk_sum(m, st, name, image_path)


def test_nvme(m, st):
    check_disk(m, "nvme")


def test_nvme_read(m, st):
    check_disk_read(m, "nvme")


def test_nvme_sum(m, st):
    check_disk_sum(m, st, "nvme", st.nvme)


def test_nvme_restart(m, st):
    check_disk_restart(m, st, "nvme", r"00:04\.0", 7, r"nvme: ready: QEMU NVMe Ctrl, 64\.0 MiB, GPT with 4 partitions", st.nvme)


def test_vblk(m, st):
    check_disk(m, "vblk")


def test_vblk_read(m, st):
    check_disk_read(m, "vblk")


def test_vblk_sum(m, st):
    check_disk_sum(m, st, "vblk", st.vblk)


def test_disk_fs(m, st):
    """/disk is a second volume, served by the disk fs on the
    virtio test disk's kiln partition (the NVMe disk has one too: virtio
    comes first) through the virtio block driver: files and directories
    there, a program copied onto it and run from it, a path that only
    starts like /disk staying on the ramdisk, and the driver counting its
    writes. glaze's own handle to the driver can't write; the partition's
    pieces end where it does."""
    check(m.run("ls /disk") == "", "the new disk volume isn't empty")
    m.run("echo on the disk > /disk/note")
    check(m.run("cat /disk/note") == "on the disk\n", "cat /disk/note")
    m.run("mkdir /disk/bin")
    out = m.run("cp /bin/hello.kx /disk/bin/h.kx")
    size = int(re.search(r"^ +(\d+)  hello\.kx$", m.run("ls /bin"), re.M)[1])
    check(out == f"cp: {size} bytes\n", "cp", out)
    out = m.run("run /disk/bin/h.kx exit 9")
    check(re.search(r"run: task \d+ 'h' exited with 9\n$", out), "a program run from the disk", out)
    check(m.run("ls /disk") == "      12  note\n     dir  bin/\n", "ls /disk")
    # Only /disk and what is below it: /diskette is on the ramdisk.
    m.run("echo ramdisk > /diskette")
    check("diskette" not in m.run("ls /disk") and "diskette" in m.run("ls /"), "/diskette went to the disk")
    m.run("rm /diskette")
    m.run("cd /disk/bin")
    check(m.run("pwd").startswith("/disk/bin (handle "), "pwd on the disk")
    check(m.run("ls") == f"{size:>8}  h.kx\n", "ls in /disk/bin")
    m.run("cd /")
    out = m.run("fs disk")
    check(re.search(r"^volume:   virtio disk, kiln partition p4: 8072 KiB used of 8192 KiB, 4096-byte blocks; 63 segments, \d+ free$", out, re.M),
          "fs disk", out)
    check(re.search(rf"^contents: 2 files \({size + 12} bytes\), 1 directory;", out, re.M), "fs disk contents", out)
    out = m.run("vblk")
    f = re.search(r"\); \d+ blocks? read, (\d+) written, all to p4 \(kiln data\)$", out, re.M)
    check(f and int(f[1]) > 0, "the driver counted no writes", out)
    # glaze's handle to the driver reads the partition but can't write it.
    out = m.run("call vblk PART_INFO")
    check("PART_INFO (4): ok" in out and "reply args[0] = 65536" in out, "PART_INFO", out)
    check("E_PERM" in m.run("call vblk PART_WRITE =0 xx"), "glaze wrote the kiln partition")
    check("E_INVAL" in m.run("call vblk PART_READ =65536"), "a piece past the partition's end")
    check("PART_READ (5): ok" in m.run("call vblk PART_READ =65535"), "the partition's last piece")
    # Whole blocks move through a buffer the client lends the driver. Each
    # client's is its own: glaze can read the partition with it, never
    # write, and diskfs's goes on working.
    check("PART_READ_BLOCKS (8): E_BADHANDLE" in m.run("call vblk PART_READ_BLOCKS =0 =1 =0"), "a block read with no buffer")
    rw = int(re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", m.run("shm new 4"))[1])
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    check("PART_BUF (7): E_INVAL" in m.run(f"call vblk PART_BUF +{ro}"), "a read-only buffer was lent")
    out = m.run(f"call vblk PART_BUF +{rw}")
    check("PART_BUF (7): ok" in out and "reply args[0] = 4\n" in out, "lending a buffer", out)
    for args, want in (("=0 =1 =0", "ok"), ("=2047 =1 =3", "ok"),  # the first and last blocks
                       ("=2047 =2 =0", "E_INVAL"), ("=0 =1 =4", "E_INVAL"), ("=0 =0 =0", "E_INVAL"),
                       ("=18446744073709551615 =2 =0", "E_INVAL")):
        out = m.run(f"call vblk PART_READ_BLOCKS {args}")
        check(f"PART_READ_BLOCKS (8): {want}" in out, f"PART_READ_BLOCKS {args}: expected {want}", out)
    check("PART_WRITE_BLOCKS (9): E_PERM" in m.run("call vblk PART_WRITE_BLOCKS =0 =1 =0"), "glaze wrote blocks")
    m.run(f"close {ro}")
    m.run("shm free")
    m.run("echo after glaze > /disk/after")
    check(m.run("cat /disk/after") == "after glaze\n", "diskfs after glaze lent a buffer")
    m.run("rm /disk/after")


def test_vblk_restart(m, st):
    check_disk_restart(m, st, "vblk", r"00:09\.0", 12, r"vblk: ready: virtio disk kiln-vblk, 64\.0 MiB, GPT with 4 partitions", st.vblk)


def test_disk_fs_restart(m, st):
    """The disk fs restarts from what is on the disk; its driver's restart
    (test_vblk_restart, before) lost nothing and needed no rewrite;
    overwriting a file many times over the volume's size checkpoints and
    reuses its segments, which a restart rolls forward from; and a big file
    goes to the disk and back in 256 KiB calls."""
    out = m.run("fs disk")
    check(re.search(r"^since:    \d+ chunks, \d+ checkpoints, \d+ segments cleaned; 1 disk driver restarts \(nothing lost\); "
                    r"\d+ block calls, buffer lent 2 times$", out, re.M),
          "the vblk restart (and the buffer lent to the new driver)", out)
    start = len(m.text())
    check(m.run("fs disk crash").endswith("fs disk crash: E_DEAD\n"), "fs disk crash")
    since(m, start, r"kiln: restarted task \d+ 'diskfs'")
    since(m, start, r"diskfs: mounted the virtio disk's kiln partition \(p4\): replayed \d+ chunks in \d+ us: 2 files, 1 directory, \d+ bytes\n")
    check(m.run("cat /disk/note") == "on the disk\n", "the note after a restart")
    # Two blocks a write, 2016 blocks in the volume: 17000 writes go round
    # it many times.
    out = m.run("fs disk churn /disk/churn 17000", timeout=120)
    f = re.fullmatch(r"fs churn: 17000 writes in (\d+) ms\n", out)
    check(f, "churn on the disk", out)
    st.info.append(f"diskfs: 17000 overwrites (with the log on the virtio disk) in {f[1]} ms")
    i = fs_info(m, "fs disk")
    check(i["checkpoints"] >= 10 and i["since"] < 17000, f"no checkpoints: {i}")
    start = len(m.text())
    m.run("fs disk crash")
    f = since(m, start, r"diskfs: mounted the virtio disk's kiln partition \(p4\): replayed (\d+) chunks in \d+ us: 3 files, 1 directory")
    check(int(f[1]) == i["since"], f"replayed {f[1]} chunks, {i['since']} were written since the checkpoint")
    out = m.run("cat /disk/churn")
    check(re.match(r"pass +17000 of +17000\.+\n$", out), "the last write after checkpoints and a restart", out)
    m.run("rm /disk/churn")
    out = m.run("fs fill /disk/big 2500", timeout=60)
    f = re.fullmatch(r"fs fill: 2500 KiB written in (\d+) ms, read back in (\d+) ms: ok\n", out)
    check(f, "a 2.5 MB file on the disk", out)
    st.info.append(f"diskfs: a 2500 KiB file written in {f[1]} ms, read back in {f[2]} ms")
    start = len(m.text())
    m.run("fs disk crash")
    since(m, start, r"diskfs: mounted the virtio disk's kiln partition \(p4\): replayed \d+ chunks in \d+ us: 3 files, 1 directory, \d+ bytes")
    check(m.run("stat /disk/big").startswith("/disk/big: file, 2560000 bytes"), "the big file after a restart")
    out = m.run("cp /disk/big /disk/big2")
    check(out == "cp: 2560000 bytes\n", "cp of the big file", out)
    out = m.run("fs disk")
    check(re.search(r"^contents: 4 files \(\d+ bytes\)", out, re.M), "4 files", out)
    m.run("rm /disk/big2")
    m.run("rm /disk/big")


def test_disks_unchanged(m, st):
    """The images QEMU served (writable, as far as QEMU is concerned) are
    byte for byte what the harness made, outside the kiln partition: the
    drivers wrote nowhere else. And the NVMe disk wasn't written at all: the
    disk fs is on the virtio disk."""
    check(outside_kiln_hash(st.vblk) == st.vblk_hash, "the virtio image changed outside the kiln partition")
    check(file_hash(st.nvme) == st.nvme_hash, "the NVMe image changed")
    check(re.search(r"; \d+ blocks? read, 0 written, all to p4", m.run("nvme")), "the NVMe driver counted writes")


def test_usb(m, st):
    """`usb` lists the controller (MSI-X, entry 0 aimed at an MSI vector,
    64-79, at the local APIC) and the keyboard on its port."""
    out = m.run("usb")
    f = re.search(r"^usb: 00:0\d\.0 1b36:000d xHCI, 8 ports, MSI-X \(vector (\d+)\), 1 device$", out, re.M)
    check(f, "no controller line", out)
    check(64 <= int(f[1]) < 80, f"MSI-X entry 0 has vector {f[1]}", out)
    check(re.search(r"^usb: 00:0\d\.0 port \d: 0627:0001 \w+ speed, keyboard, typing into the console \(\d+ reports\)$",
                    out, re.M), "no keyboard line", out)


def test_usb_poke(m, st):
    """The kernel maps the xHCI controller's MSI-X table read-only into the
    driver: writing it is a page fault. The kernel releases the controller
    (MSI-X off), restarts the driver, which binds MSI-X again, and typing
    on the USB keyboard still works."""
    start = m.pos
    out = m.run("usb poke", timeout=15)
    check("usb poke: E_DEAD" in out, "the driver's write to its MSI-X table didn't kill it", out)
    m.pos = start  # the kernel's lines may come before or after the prompt
    m.expect(r"kiln: PCI 00:0\d\.0 released: its driver died \(bus mastering off, MSI off\)", 10)
    m.expect(r"kiln: restarted task \d+ 'xhci'", 10)
    m.expect(r"usb: ready, 1 controller, 1 keyboard", 15)
    check("protection violation on write" in m.text(), "the kernel's log doesn't show a write fault", m.tail())
    test_usb(m, st)
    sendkeys(st, spell("echo after-poke\n"))
    m.expect(r"\nafter-poke\n", 10)


def test_usb_keyboard(m, st):
    """Typing on a USB keyboard: QEMU's key events go to its usb-kbd, the
    xhci driver gets the reports by MSI and types into the console, and
    glaze sees an ordinary line. Shift, Ctrl-C and keys held down (repeat)."""
    start = m.pos
    sendkeys(st, spell("echo Typed-on-USB\n"))
    m.expect(r"\nTyped-on-USB\n", 10)
    m.expect(re.escape(PROMPT), 10)
    # Ctrl-C drops the line.
    sendkeys(st, spell("echo never") + " ctrl-c")
    m.expect(r"\^C\n", 10)
    m.expect(re.escape(PROMPT), 10)
    # A key held for a second repeats (after 500 ms, every 33 ms).
    sendkeys(st, spell("echo "))
    hmp(st.monitor, "sendkey x 1000")
    time.sleep(1.3)
    sendkeys(st, "ret")
    f = m.expect(r"\n(x+)\n", 10)
    check(10 <= len(f[1]) <= 40, f"holding x for 1 s typed {len(f[1])} of them, expected about 16")
    m.expect(re.escape(PROMPT), 10)
    check("never" not in m.text()[start:].replace("echo never", ""), "the ^C'd line ran", m.text()[start:])


def test_usb_long_line(m, st):
    """Hundreds of reports: the keyboard's transfer ring (255 TRBs) and the
    event ring (256) both wrap around, which needs the cycle bits right."""
    # Three lines of 65 keys (glaze's lines hold 128 bytes): about 400
    # reports. Keys are held briefly, so they don't overlap.
    for i in range(3):
        text = "ab" * 30
        sendkeys(st, spell(f"echo {i}{text}\n"), gap=0.03, hold=10)
        m.expect(rf"\n{i}{text}\n", 20)
        m.expect(re.escape(PROMPT), 10)
    out = m.run("usb")
    f = re.search(r"typing into the console \((\d+) reports\)", out)
    check(f and int(f[1]) > 300, "fewer than 300 reports: the rings didn't wrap", out)


def test_console_input_right(m, st):
    """Only the USB driver may type into the console: glaze's console handle
    lacks the INPUT right, so the kernel refuses its CON_INPUT."""
    out = m.run("call console INPUT injected")
    check("E_PERM" in out, "glaze could type into the console", out)


def test_devices_aml():
    """tools/acpi/test-devices.asl, compiled with iasl into build/."""
    out = os.path.abspath("build/test-devices")
    subprocess.run(["iasl", "-p", out, "tools/acpi/test-devices.asl"], check=True, capture_output=True)
    return out + ".aml"


def test_acpi(m, st):
    """The ACPI server ran QEMU's DSDT and the test SSDT through uACPI: S5,
    the power button, no EC; the SSDT's closed lid, offline AC adapter and
    half-charged battery, read through their methods; the SSDT's read of
    the host bridge's IDs through ECAM, which the server sends through
    pci_addr_config."""
    out = m.run("acpi")
    want = [
        r"acpi: uACPI 7\.0\.0, DSDT and 1 SSDTs, \d+ KiB of memory, SCI \d+ times \(\d+ interrupts\), \d+ notifications",
        r"acpi: power off: S5 \(sleep type 0/0\)",
        r"acpi: power button: fixed \(powers off\)",
        r"acpi: embedded controller: none",
        r"acpi: lid: closed",
        r"acpi: AC adapter: offline",
        # The SSDT's read of the host bridge's IDs through ECAM, at load.
        r"acpi: PCI configuration as memory: 1 reads, 0 writes, 0 refused",
        # 23650 / 47300 mWh; 9100 mW
        r"acpi: battery 1: 50%, 23\.7 of 47\.3 Wh \(design 52\.0 Wh\), discharging at 9\.1 W, model KILN-TEST-1",
    ]
    lines = [l for l in out.splitlines() if l.startswith("acpi:")]
    check(len(lines) == len(want), f"{len(lines)} lines, expected {len(want)}", out)
    for pat, line in zip(want, lines):
        check(re.fullmatch(pat, line), f"expected {pat!r}, got {line!r}", out)


def sci_counts(m):
    """(SCIs the ACPI server handled, notifications, interrupts the kernel took)."""
    f = re.search(r"SCI (\d+) times \((\d+) interrupts\), (\d+) notifications", m.run("acpi"))
    check(f, "no SCI count in `acpi`")
    return int(f[1]), int(f[3]), int(f[2])


def test_acpi_sci(m, st):
    """The SCI is level triggered: the kernel masks it when it fires and
    the ACPI server unmasks it when done, so it must keep arriving. Hot-
    adding a CPU raises a GPE in QEMU; its AML method sends a Notify, which
    the server's catch-all handler counts (no "no listeners" warning)."""
    # QEMU's MADT overrides IRQ 9 to level, active high; an edge-triggered
    # SCI works under QEMU but loses interrupts on shared real hardware.
    check("kiln: SCI: IRQ 9 on GSI 9, level, active high" in m.text(), "the SCI isn't routed level triggered")
    sci, notes, irqs = sci_counts(m)
    for core in (1, 2):
        hmp(st.monitor, f"device_add host-x86_64-cpu,id=hot{core},socket-id=0,core-id={core},thread-id=0")
        deadline = time.monotonic() + 5
        while sci_counts(m)[1] < notes + core and time.monotonic() < deadline:
            time.sleep(0.2)
    sci2, notes2, irqs2 = sci_counts(m)
    check(sci2 >= sci + 2, f"SCI went from {sci} to {sci2} times over two CPU hot-adds")
    # Held masked until the server is done: an interrupt per SCI, not a storm.
    check(irqs2 - irqs <= 2 * (sci2 - sci), f"{irqs2 - irqs} interrupts for {sci2 - sci} SCIs: the line wasn't held")
    check(notes2 == notes + 2, f"notifications went from {notes} to {notes2}, expected 2 more")
    check("firmware:" not in m.text(), "uACPI warned", m.tail())


def test_acpi_check(m, st):
    """What the kernel refuses the ACPI server: the interrupt controllers,
    PCI configuration space as memory, the kernel's and the console's
    ports, a device a driver claimed, other IRQs, a heap past its limit."""
    out = m.run("acpi check")
    # RAM, LAPIC, I/O APIC, ECAM, five ports, the edu device's configuration
    # and BAR, IRQ 1, the heap.
    check(re.search(r"^acpi check: 14 of 14 refused$", out, re.M), "the kernel allowed the ACPI server something", out)


def test_acpi_power_right(m, st):
    """Powering off through the ACPI server needs its POWER right: a copy of
    glaze's handle without it is refused by the kernel."""
    nopower = new_handle(m, "dup acpi call")
    check(raw(m, f"call {nopower} POWEROFF") == ("E_PERM", "ready"), "ACPI poweroff without POWER was not refused")
    m.run(f"close {nopower}")


# ---------------------------------------------------------------------------
# Spawned tasks
# ---------------------------------------------------------------------------


def spawned(out, name):
    """The kernel's line for a task glaze spawned: its slot."""
    f = re.search(rf"kiln: task \d+ 'glaze' spawned task (\d+) '{name}' \(\d+ pages\) at 0x[0-9a-f]+\n", out)
    check(f, f"no spawn line for '{name}'", out)
    return int(f[1])


def test_spawn(m, st):
    """`run` reads a program from the initial ramdisk, the kernel loads it
    into a free slot, and glaze gets its exit status: what it passed to
    exit, or a fault."""
    last = max(row[0] for row in ps(m).values())
    out = m.run("run hello")
    tid = spawned(out, "hello")
    check(tid > last, f"spawned into slot {tid}: up to {last} are the boot tasks and what init starts")
    check(re.search(r"^hello: I am 'hello', spawned at 0x[0-9a-f]+ with \d+ pages, and no arguments$", out, re.M), "hello", out)
    check(out.endswith(f"run: task {tid} 'hello' exited with 0\n"), "exit status", out)
    out = m.run("run hello exit 7")
    check("hello: exiting with 7\n" in out and re.search(r"run: task \d+ 'hello' exited with 7\n$", out), "exit 7", out)
    out = m.run("run hello crash")
    check(re.search(r"kiln: task \d+ 'hello' killed: page fault at rip=0x[0-9a-f]+ \(read of unmapped page at 0x10\)", out)
          and re.search(r"run: task \d+ 'hello' was killed by a fault\n$", out), "crash", out)
    out = m.run("run hello some  spaced words")
    check("hello: some  spaced words\n" in out, "the arguments arrived changed", out)
    out = m.run("run /bin/hello.kx exit 3")
    check(re.search(r"run: task \d+ 'hello' exited with 3\n$", out), "run by path", out)
    # Its output is glaze's: a pipeline or a file takes it.
    out = m.run("run hello piped | upper")
    check("HELLO: PIPED\n" in out, "run into a pipeline", out)
    m.run("run hello into a file > docs/hello.out")
    check(m.run("cat docs/hello.out").startswith("hello: into a file\n"), "run into a file")
    m.run("rm docs/hello.out")


def test_spawn_confined(m, st):
    """A spawned task holds only what it was given: a console without POWER
    and the name server without REGISTER, and no right to spawn. glaze can
    give it more of its own handles, if they carry GRANT, but never a boot
    endpoint's owner handle."""
    out = m.run("run hello handles")
    check("hello: my handles: 2:console=client console 3:names=client names\n" in out, "handles", out)
    out = m.run("run hello power")
    check("hello: reboot through my console handle: E_PERM\n" in out, "a spawned task could reboot", out)
    out = m.run("run hello spawn")
    check("hello: spawn: E_PERM\n" in out, "a spawned task could spawn", out)
    out = m.run("run +ping hello handles")
    check("hello: my handles: 2:console=client console 3:names=client names 4:arg1=client ping\n" in out,
          "passing glaze's ping handle", out)
    for cmd, err in (("run +self hello", "E_PERM"),  # glaze's own endpoint: kept for its restarts
                     ("run +edu hello", "E_PERM"),  # edu: no GRANT
                     ("run +31 hello", "E_BADHANDLE")):
        out = m.run(cmd)
        check(out == f"run: hello: {err}\n", f"{cmd!r}: expected {err}", out)


def test_handle_names(m, st):
    """A task finds its handles by name (`handle_find`): the boot manifest
    names a boot task's, its spawner a spawned task's. A copy made at run
    time, or one passed in a message, has no name."""
    want = {"console": "slot 2", "names": "slot 3", "self": "E_NOENT", "arg1": "E_NOENT", "": "E_INVAL",
            "consolex": "E_NOENT", "consol": "E_NOENT"}
    for name, res in want.items():
        out = m.run(f"run hello find {name}")
        check(f"hello: find '{name}': {res}\n" in out, f"find {name!r}: expected {res}", out)
    out = m.run("run +ping +time hello find arg2")
    check("hello: find 'arg2': slot 5\n" in out, "the second handle passed", out)
    # glaze's own: what /etc/init named them, in the order it lists them.
    rows = {name: slot for slot, name in re.findall(r"^\s*(\d+)\s+(\S+)\s", m.run("handles"), re.M)}
    check(rows.get("console") == "1" and rows.get("ping") == "2" and rows.get("vblk") == "19", "glaze's slots", rows)
    copy = new_handle(m, "dup ping call")
    out = m.run("handles")
    check(re.search(rf"^\s*{copy}\s+-\s+client\s", out, re.M), "a copy has a name", out)
    check(raw(m, f"call {copy} ECHO")[0] == "ok", "the copy works")
    check(m.run(f"close {copy}") == "close: ok\n", "close by slot")
    # A handle passed in a message arrives with no name, though glaze's
    # copy has one (ping says which name it got: none, so no args[0]).
    out = m.run("call ping PRINT +console named")
    check("ping: named\n" in out and "PRINT (6): ok" in out and "reply args[0]" not in out, "a passed handle kept its name", out)
    # A handle that came in a message: the name server's answer.
    out = m.run("names get shout")
    f = re.fullmatch(r"names: 'shout' \(pipe\) is in slot (\d+)\n", out)
    check(f, "names get", out)
    check(re.search(rf"^\s*{f[1]}\s+-\s+client\s", m.run("handles"), re.M), "a passed handle has a name", out)
    check(m.run(f"close {f[1]}") == "close: ok\n", "close")
    check(m.run("close nosuch") == "usage: close <slot|name>\n", "close by a name I don't have")


def shm_stat(m):
    f = re.search(r"^shared memory (\d+) objects, (\d+) pages$", m.run("stats"), re.M)
    check(f, "stats has no shared memory line")
    return int(f[1]), int(f[2])


def test_shm(m, st):
    """Memory objects: pages two tasks map at once. A handle shares them,
    read-only without WRITE (writing faults) and not at all without GRANT;
    the pages go when the last handle and mapping do."""
    alive = shm_stat(m)  # diskfs's window, lent to the NVMe driver
    before = free_kib(m)
    out = m.run("shm new 4")
    f = re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", out)
    check(f, "shm new", out)
    rw = int(f[1])
    out = m.run("handles")
    check(re.search(rf"^ *{rw}  -\s+memory  0x00000004 .* grant WRITE REVOKE$", out, re.M), "the memory handle", out)
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    check(re.search(rf"^ *{ro}  -\s+memory  0x00000004 .* grant$", m.run("handles"), re.M), "the read-only copy")
    out = m.run(f"run +{ro} hello shm")
    check("hello: shm: 4 pages, read-only, 0 words differ from the pattern\n" in out, "the child's read-only view", out)
    check(re.search(r"killed: page fault at rip=0x[0-9a-f]+ \(protection violation on write at 0x600000000\)", out)
          and out.endswith("was killed by a fault\n") and "wrote to it" not in out, "a read-only mapping was written", out)
    out = m.run(f"run +{rw} hello shm write")
    check("hello: shm: 4 pages, writable, 0 words differ from the pattern\nhello: shm: marked 4 pages\n" in out
          and out.endswith("exited with 0\n"), "the child's writable view", out)
    check(m.run("shm show") == "shm: 0xc0ffee00 0xc0ffee01 0xc0ffee02 0xc0ffee03\n", "glaze sees what the child wrote")
    out = m.run(f"run +{rw} hello shm unmap")
    check("hello: shm: unmap ok\n" in out and "after unmapping it" not in out
          and "(read of unmapped page at 0x600000000)" in out, "a mapping outlived mem_unmap", out)
    ng = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} WRITE"))[1])
    check(m.run(f"run +{ng} hello shm") == "run: hello: E_PERM\n", "a memory handle without GRANT was passed")
    for h in (ro, ng):
        check(m.run(f"close {h}") == "close: ok\n", "close")
    check(m.run("shm free") == "shm free: unmap ok, close ok\n", "shm free")
    check(shm_stat(m) == alive, "an object outlived its handles and mappings")
    check(free_kib(m) == before, "memory objects leaked")
    out = m.run("shm churn 600", 60)
    f = re.fullmatch(r"shm churn: 600 objects; free frames (\d+) -> (\d+), objects (\d+) -> (\d+)\n", out)
    check(f and f[1] == f[2] and f[3] == f[4] == str(alive[0]), "shm churn", out)
    for pages in (0, 16385):
        check(m.run(f"shm new {pages}") == "shm new: E_INVAL\n", f"an object of {pages} pages")
    out = m.run("run hello hoard")
    check("hello: hoard: made 32, then E_FULL\n" in out and out.endswith("exited with 0\n"), "the per-task quota", out)
    check(shm_stat(m) == alive, "the hoard was left behind")


def mem_pattern(pages, i):
    """ulib's mem_pattern: word i of an object of `pages` pages."""
    return ((i + 1) * 0x9E3779B97F4A7C15 % (1 << 64)) ^ pages


def test_shm_surfaces(m, st):
    """What a display server needs of shared memory: objects of up to 64
    MiB, 32 mappings a task with an unmapped guard after each, mapping part
    of an object, and taking an object back from everyone else."""
    alive = shm_stat(m)
    before = free_kib(m)
    # The largest object, whole, in a child.
    out = m.run("shm new 16384", 120)
    f = re.fullmatch(r"shm: 16384 pages in slot (\d+), mapped at 0x600000000\n", out)
    check(f, "a 64 MiB object", out)
    check(shm_stat(m) == (alive[0] + 1, alive[1] + 16384), "sysinfo counts the big object")
    out = m.run(f"run +{f[1]} hello shm write", 120)
    check("hello: shm: 16384 pages, writable, 0 words differ from the pattern\n" in out
          and out.endswith("exited with 0\n"), "the child's view of 64 MiB", out)
    check(m.run("shm free") == "shm free: unmap ok, close ok\n", "shm free")
    check(free_kib(m) == before, "the big object leaked")
    out = m.run("shm new 4")
    f = re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", out)
    check(f, "shm new", out)
    rw = int(f[1])
    # 31 more mappings of it beside glaze's own, each 4 pages and a 2 MiB
    # guard past the one before.
    out = m.run("shm maps")
    check(out == "shm maps: 31 more, then E_NOSPACE; 0 problems; unmapped 31; the highest ended at 0x603e80000\n",
          "32 mappings", out)
    # Part of an object: the ranges the kernel refuses, then pages 1..3,
    # with the guard right after them.
    out = m.run(f"run +{rw} hello shm part 1 2")
    refused = "".join(f"hello: shm: pages {r}: E_INVAL\n" for r in ("4+1", "0+5", "3+2", "1+18446744073709551615"))
    check(refused in out and "hello: shm: pages 1..3 of 4 at 0x600000000, 0 words differ from the pattern\n" in out
          and "(read of unmapped page at 0x600002000)" in out and "read 0x" not in out, "a partial mapping", out)
    out = m.run(f"run +{rw} hello shm part 3")
    check("hello: shm: pages 3..4 of 4 at 0x600000000, 0 words differ from the pattern\n" in out
          and "(read of unmapped page at 0x600001000)" in out, "a partial mapping to the end", out)
    # Revoke: a job holding a mapping loses it, and its handle and my other
    # copy are revoked; my handle and mapping still work.
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    out = m.run(f"start +{rw} hello shm hold 3000")
    job = re.search(r"start: job (\d+): task \d+ 'hello'\n$", out)
    check(job, "start", out)
    time.sleep(1)  # it maps the object, quietly, and sleeps
    check(m.run("shm revoke") == "shm revoke: took back 1 mapping\n", "revoke")
    out = m.run("handles")
    check(re.search(rf"^ *{rw}  -\s+memory  0x00000004 .* grant WRITE REVOKE$", out, re.M)
          and re.search(rf"^ *{ro}  -\s+memory  0x00000004\s+revoked .* grant$", out, re.M), "the handles after the revoke", out)
    out = m.run(f"wait {job[1]}", 30)
    check("hello: shm: 4 pages, 0 words differed; my handle is revoked\nhello: shm: map E_DEAD, dup E_DEAD\n" in out
          and "(read of unmapped page at 0x600000000)" in out and out.endswith("was killed by a fault\n"),
          "the job after the revoke", out)
    check(m.run(f"run +{ro} hello shm") == "run: hello: E_DEAD\n", "a revoked handle was passed")
    check(m.run(f"dup {ro} grant") == "dup: E_DEAD (0xfffffffffffffffe)\n", "a revoked handle was copied")
    check(m.run("shm revoke") == "shm revoke: took back 0 mappings\n", "revoke again")
    want = "shm: " + " ".join(hex(mem_pattern(4, n * 512 + 1)) for n in range(4)) + "\n"
    check(m.run("shm show") == want, "my own mapping after the revoke")
    check(m.run(f"close {ro}") == "close: ok\n", "close the revoked handle")
    check(m.run("shm free") == "shm free: unmap ok, close ok\n", "shm free")
    check(shm_stat(m) == alive, "an object outlived the revoke")
    check(free_kib(m) == before, "revoking leaked memory")


def test_spawn_bad_images(m, st):
    """The kernel validates what it is asked to load, and refuses without
    changing anything."""
    before = free_kib(m)
    out = m.run("run /etc/init")
    check(re.search(r"kiln: task \d+ 'glaze' could not spawn 'init': .+\n", out) and out.endswith("run: /etc/init: E_INVAL\n"),
          "a text file was loaded", out)
    m.run("echo KX not really > docs/fake.kx")
    out = m.run("run /docs/fake.kx")
    check(out.endswith("run: /docs/fake.kx: E_INVAL\n"), "a fake image", out)
    m.run("rm docs/fake.kx")
    out = m.run("run nothere")
    check(out == "run: nothere: E_NOENT\n", "a missing program", out)
    check(free_kib(m) == before, "a refused spawn leaked memory")


def test_jobs(m, st):
    """`start` keeps a task as a job: wait for it with a timeout, kill it
    whether it is sleeping or running, and its memory comes back."""
    before = free_kib(m)
    sysi = m.run("stats")
    out = m.run("start hello forever")
    check(re.search(r"start: job 1: task (\d+) 'hello'\n$", out), "start", out)
    out = m.run("start hello spin")
    check(re.search(r"start: job 2: task (\d+) 'hello'\n$", out), "start", out)
    out = m.run("jobs")
    check(re.search(r"^ 1  task\s+\d+  hello\s+running$", out, re.M) and re.search(r"^ 2  task\s+\d+  hello\s+running$", out, re.M),
          "jobs", out)
    rows = [l for l in m.run("ps").splitlines() if "hello" in l]
    check(len(rows) == 2 and "sleeping" in rows[0] and re.search(r"ready|running", rows[1]), "ps", "\n".join(rows))
    out = m.run("wait 1 100")
    check(out == "wait: job 1 is still running\n", "wait with a timeout", out)
    for j in (1, 2):
        out = m.run(f"kill {j}")
        check(re.fullmatch(r"kill: task \d+ 'hello' was killed\n", out), f"kill {j}", out)
    check(m.run("jobs") == "no jobs (start <program> makes one)\n", "jobs after the kills")
    out = m.run("start hello sleep 50")
    time.sleep(0.2)
    out = m.run("jobs")
    check(re.search(r"^ 1  task\s+\d+  hello\s+exited with 0$", out, re.M), "a job that ended", out)
    out = m.run("wait 1")
    check(re.fullmatch(r"wait: task \d+ 'hello' exited with 0\n", out), "wait for an ended job", out)
    check(free_kib(m) == before, "spawned tasks leaked memory")
    n0 = int(re.search(r"spawned\s+(\d+) tasks since boot", sysi)[1])
    n1 = int(re.search(r"spawned\s+(\d+) tasks since boot", m.run("stats"))[1])
    check(n1 == n0 + 3, f"stats counted {n1 - n0} spawns, glaze made 3")


def test_restartable(m, st):
    """A task spawned with SPAWN_RESTART (glaze's -r, as init starts glaze
    and the servers) is restarted from the kernel's copy of its image, with
    the handles it was given, on the same endpoint. Exiting with 0, or being
    killed, ends it for good; nothing leaks."""
    before = free_kib(m)
    out = m.run("serve -r p2 ping ping")
    f = re.search(r"serve: job (\d+): task (\d+) 'p2'\n$", out)
    check(f, "serve -r", out)
    job, tid = f[1], int(f[2])
    h = re.fullmatch(r"names: 'p2' \(ping\) is in slot (\d+)\n", m.run("names get p2"))[1]
    for n in (1, 2):
        start = len(m.text())
        out = m.run(f"call {h} CRASH")
        check(f"kiln: task {tid} 'p2' killed: page fault" in out, f"p2 did not crash ({n})", out)
        check(raw(m, f"call {h} ECHO") == ("ok", "uncertain"), f"ECHO after restart {n}")
        since(m, start, rf"kiln: restarted task {tid} 'p2' at 0x[0-9a-f]+")
        row = ps(m)["p2"]
        check(row[0] == tid and row[3] == n, f"p2 after {n} crashes: {row}")
    # The job's task handle names it through the restarts.
    check(m.run(f"wait {job} 0") == f"wait: job {job} is still running\n", "wait on a restarted job")
    check("was killed" in m.run(f"kill {job}"), "kill a restartable job")
    time.sleep(0.2)
    check("p2" not in ps(m), "a killed restartable task came back")
    check(raw(m, f"call {h} ECHO")[0] == "E_DEAD", "its endpoint outlived the kill")
    m.run(f"close {h}")
    m.run("names")  # drops the dead registration
    # Exiting with 0 is done, not a crash.
    out = m.run("run -r hello exit 0")
    check(re.search(r"run: task \d+ 'hello' exited with 0\n$", out) and "restarted" not in out, "run -r hello exit 0", out)
    # The kernel won't keep a memory object for the restarts.
    f = re.search(r"shm: 1 pages in slot (\d+)", m.run("shm new 1"))
    out = m.run(f"start -r +{f[1]} hello")
    m.run("shm free")
    check(out == "start: hello: E_INVAL\n", "a memory handle to a restartable task", out)
    check(free_kib(m) == before, "restartable tasks leaked memory")


def test_task_slots(m, st):
    """The kernel has MAX_TASKS task slots: slot 0 is idle, then the boot
    tasks (some not loaded: user mode has no device drivers), then what
    init starts, so the rest fit, and the next spawn is refused. Killing
    them frees them all."""
    before = free_kib(m)
    last = max(row[0] for row in ps(m).values())
    free = MAX_TASKS - 1 - last
    for j in range(1, free + 1):
        out = m.run("start hello forever")
        check(out.endswith(f"start: job {j}: task {last + j} 'hello'\n"), f"start {j}", out)
    out = m.run("start hello forever")
    check(out == "start: hello: E_NOSPACE\n", f"spawned task {free + 1} of {free}", out)
    for j in range(1, free + 1):
        check("was killed" in m.run(f"kill {j}"), f"kill {j}")
    check(m.run("run hello exit 1").endswith("exited with 1\n"), "spawning after the slots were freed")
    check(free_kib(m) == before, "spawned tasks leaked memory")


def test_services(m, st):
    """init started shout from /etc/init and registered it. glaze can start
    services too: an endpoint of the task's own, registered by name, usable
    by anyone who looks it up, and gone (calls fail with E_DEAD, the name
    is dropped) when the task ends."""
    out = m.run("names")
    check(out == " shout            pipe\n", "names at boot", out)
    check(m.run("echo hi there | shout") == "HI THERE\n", "a pipeline through shout")
    out = m.run("run hello lookup shout quiet words")
    check("QUIET WORDS\n" in out, "a spawned task looked shout up and used it", out)
    out = m.run("serve loud pipe filter rev")
    tid = spawned(out, "loud")
    check(out.endswith(f"serve: job 1: task {tid} 'loud'\n"), "serve", out)
    check(m.run("names") == " shout            pipe\n loud             pipe\n", "names after serve")
    check(m.run("echo abc | loud | shout") == "CBA\n", "a pipeline through two spawned filters")
    out = m.run("serve shout pipe filter upper")
    check("serve: registering 'shout': E_EXIST\n" in out, "a name registered twice", out)
    m.run("kill 2")
    out = m.run("names get loud")
    f = re.fullmatch(r"names: 'loud' \(pipe\) is in slot (\d+)\n", out)
    check(f, "names get", out)
    slot = f[1]
    out = m.run("kill 1")
    check(re.fullmatch(rf"kill: task {tid} 'loud' was killed\n", out), "kill loud", out)
    out = m.run(f"call {slot} OPEN")
    check("E_DEAD" in out, "a call to a dead service's endpoint", out)
    out = m.run("names")
    check(out == "names: dropped 'loud': its server is gone\n shout            pipe\n", "the dead name wasn't dropped", out)
    m.run(f"close {slot}")
    out = m.run("echo abc | loud")
    check(out.startswith("pipeline: 'loud' is not a filter"), "a dead service in a pipeline", out)


def test_endpoint_reuse(m, st):
    """Endpoints made at run time take slots 10-63; a dead one's slot is
    reused once no handle names it, so starting and killing services more
    times than there are slots keeps working."""
    before = free_kib(m)
    # A handle to a dead endpoint pins its slot: through all the churn
    # below it must keep naming the dead endpoint, never a new one.
    m.run("serve old pipe filter upper")
    held = re.fullmatch(r"names: 'old' \(pipe\) is in slot (\d+)\n", m.run("names get old"))[1]
    m.run("kill 1")
    for i in range(60):
        out = m.run(f"serve s{i} pipe filter upper")
        check(re.search(r"serve: job 1: task \d+ 's\d+'\n$", out), f"serve #{i}", out)
        if i % 20 == 0:
            check(m.run(f"echo n{i} | s{i}") == f"N{i}\n", f"service #{i}")
        # While s{i} runs (perhaps in the old one's task slot, perhaps on a
        # recycled endpoint slot), the held handle still reaches nothing.
        out = m.run(f"call {held} OPEN 500")
        check("E_DEAD" in out, f"with s{i} running, a handle to a dead endpoint didn't fail with E_DEAD", out)
        check("was killed" in m.run("kill 1"), f"kill #{i}")
    check(m.run("names") == "names: dropped 's59': its server is gone\n shout            pipe\n", "names after the churn")
    out = m.run(f"call {held} OPEN")
    check("E_DEAD" in out, "a handle to a dead endpoint came to name a new one", out)
    m.run(f"close {held}")
    check(free_kib(m) == before, "starting services leaked memory")


def test_restart_handles(m, st):
    """The handles a restartable task was given stay references while it
    runs, even once it closes its own copy: through more endpoint churn than
    there are slots, each restart's copy still names the dead endpoint it
    was given, never a live new one in the same slot."""
    before = free_kib(m)
    m.run("serve old pipe filter upper")
    old = re.fullmatch(r"names: 'old' \(pipe\) is in slot (\d+)\n", m.run("names get old"))[1]
    check("was killed" in m.run("kill 1"), "kill old")
    start = len(m.text())
    # It probes, closes its copy, and crashes 100 ms later, over and over.
    out = m.run(f"start -r +{old} hello probe 4 100")
    f = re.search(r"start: job (\d+): task \d+ 'hello'\n", out)
    check(f, "start -r hello probe", out)
    job = f[1]
    since(m, start, r"hello: probe 4: E_DEAD")
    m.run(f"close {old}")  # now only the kernel's restart copy names it
    m.run("names")  # drops 'old'
    for i in range(56):
        out = m.run(f"serve s{i} pipe filter upper")
        f = re.search(r"serve: job (\d+): task \d+ 's\d+'\n$", out)
        check(f, f"serve #{i}", out)
        # A restart while s{i} is alive (perhaps on a recycled slot).
        start = len(m.text())
        p = since(m, start, r"hello: probe 4: (\w+)\n")
        check(p[1] == "E_DEAD", f"with s{i} running, a restart's handle reached {p[1]}, not its dead endpoint")
        check("was killed" in m.run(f"kill {f[1]}"), f"kill #{i}")
    check("was killed" in m.run(f"kill {job}"), "kill hello")
    m.run("names")
    check(free_kib(m) == before, "leaked memory")


def test_names_restart(m, st):
    """The name server keeps its registrations in its handle table: a
    restart loses them (whoever registered has to again), but the services
    run on."""
    start = len(m.text())
    out = m.run("names crash")
    check(out.endswith("names crash: E_DEAD\n"), "names crash", out)
    since(m, start, r"kiln: restarted task \d+ 'names'")
    check(m.run("names") == "names: nothing is registered\n", "registrations survived a restart")
    check(ps(m)["shout"][1] == "recv-blocked", "shout died with the name server")
    out = m.run("serve shout pipe filter upper")
    check(re.search(r"serve: job 1: task \d+ 'shout'\n$", out), "registering again", out)
    check(m.run("echo again | shout") == "AGAIN\n", "the new shout")


def test_pci(m, st):
    """`pci` lists the devices with their memory BARs (the xHCI's 64-bit BAR
    is above 4 GiB) and who claimed them; glaze, not a PCI task, can't
    claim one."""
    out = m.run("pci")
    check(re.search(r"^ *\d+ 00:02\.0 1234:11e8 QEMU unclassified device  bar0 0x[0-9a-f]+ 1M  MSI  \[edu\]$", out, re.M),
          "edu not listed as claimed by the edu driver", out)
    f = re.search(r"^ *\d+ 00:03\.0 1b36:000d Red Hat USB xHCI controller  bar0 (0x[0-9a-f]+) 16K  MSI-X  \[xhci\]$", out, re.M)
    check(f, "xHCI not listed with its BAR", out)
    check(int(f[1], 16) >= 1 << 32, f"xHCI BAR at {f[1]}, expected above 4 GiB (OVMF puts 64-bit BARs there)")
    check(re.search(r"^ *\d+ 00:04\.0 1b36:0010 Red Hat NVMe controller  bar0 0x[0-9a-f]+ 16K  MSI-X  \[nvme\]$", out, re.M),
          "NVMe not listed as claimed by the nvme driver", out)
    # The virtio entropy device: modern only (1af4:1044), its registers in
    # a 64-bit BAR, MSI-X.
    check(re.search(r"^ *\d+ 00:08\.0 1af4:1044 Red Hat unclassified device .* bar4 0x[0-9a-f]+ 16K  MSI-X  \[rng\]$", out, re.M),
          "the virtio entropy device not listed as claimed by the rng driver", out)
    # The virtio disk, the same way (1af4:1042).
    check(re.search(r"^ *\d+ 00:09\.0 1af4:1042 Red Hat storage controller .* bar4 0x[0-9a-f]+ 16K  MSI-X  \[vblk\]$", out, re.M),
          "the virtio disk not listed as claimed by the vblk driver", out)
    check("10 devices" in out, "not 10 devices", out)
    # Refused because glaze isn't a PCI task, whether or not someone else
    # has the device.
    for n in (0, 2):
        out = m.run(f"pci claim {n}")
        check(f"pci claim {n}: E_PERM" in out, f"glaze could claim device {n}", out)
    out = m.run("pci")
    check(not re.search(r"^ *0 .*\[", out, re.M), "the host bridge got an owner", out)


def test_edu(m, st):
    """The edu driver, a user task: its device's registers through a mapped
    BAR, a factorial finished by an MSI delivered as a message, DMA from and
    back into memory it got from the kernel, and the config writes the
    kernel refuses."""
    out = m.run("edu", timeout=15)
    check(re.search(r"edu: ok: id 1\.0; registers ok; 10! = 3628800 by MSI \(irq 16\); "
                    r"DMA 4096 bytes there and back at 0x[0-9a-f]+; BAR write E_PERM, MSI write E_PERM", out),
          "edu self-test failed", out)


def dma_in_use(m):
    out = m.run("stats")
    f = re.search(r"dma pool +(\d+) of 1024 pages in use", out)
    check(f, "no DMA line in stats", out)
    return int(f[1])


def test_edu_restart(m, st):
    """A driver that dies loses its device: the kernel turns bus mastering
    and MSI off, frees its MSI slot and DMA pages, and the restarted driver
    claims the device again and passes its self-test, with the same MSI
    slot and no DMA pages lost."""
    before = dma_in_use(m)
    start = m.pos
    out = m.run("edu crash", timeout=15)
    check("edu crash: E_DEAD" in out, "the crash call didn't fail with E_DEAD", out)
    m.pos = start  # the kernel's lines may come before or after the prompt
    m.expect(r"kiln: PCI 00:02\.0 released: its driver died \(bus mastering off, MSI off\)", 10)
    m.expect(r"kiln: restarted task \d+ 'edu'", 10)
    m.expect(r"kiln: PCI 00:02\.0 claimed by 'edu'", 10)
    test_edu(m, st)
    after = dma_in_use(m)
    check(after == before, f"DMA pages in use went from {before} to {after} across the restart")


def test_rng(m, st):
    """The virtio entropy driver, on the virtio library: it found the
    device, negotiated VERSION_1 and nothing else, and its self-test filled
    the whole queue in one notify, three rounds over (the ring's indexes
    wrap), each buffer exactly; READ gives as many bytes as asked, different
    each time, and refuses a bad count."""
    out = m.run("rng test", timeout=15)
    f = re.search(r"rng: ok: virtio rng 00:08\.0, features 0x100000000/0x[0-9a-f]+; "
                  r"queue 0: (\d+) entries, irq (\d+); 3 rounds of (\d+) reads \((\d+) bytes\), 1 notify each, (\d+) interrupts; "
                  r"peak (\d+) in flight\n", out)
    check(f, "rng self-test failed", out)
    n = int(f[1])
    check(n in (8, 16) and int(f[3]) == n, f"queue of {n} entries", out)
    check(int(f[4]) == 3 * sum(192 - s for s in range(n)), f"{f[4]} bytes", out)
    check(int(f[5]) >= 3, f"only {f[5]} interrupts for 3 rounds", out)
    seen = set()
    for want in (1, 32, 192):
        out = m.run(f"rng {want}")
        f = re.fullmatch(rf"rng: {want} bytes:((?: [0-9a-f]{{2}}){{{want}}})\n", out)
        check(f, f"rng {want}", out)
        check(want < 8 or set(f[1].split()) != {"00"}, f"rng {want} came back all zero", out)
        seen.add(f[1])
    check(len(seen) == 3, "two reads gave the same bytes")
    check(m.run("rng 32") != m.run("rng 32"), "two reads of 32 bytes were the same")
    for bad in (0, 193):
        check(m.run(f"rng {bad}") == f"rng {bad}: E_INVAL: asked for {bad} bytes, not 1 to 192\n",
              f"rng {bad} not refused, with the reason")
    check(raw(m, "call rng READ =4")[0] == "ok", "READ through call")


def test_rng_clients(m, st):
    """Four tasks reading at the same time, through copies of glaze's rng
    handle: their reads are in flight together (the driver's peak says
    so), each answered from its own buffer: 800 reads, none zero, no two
    alike."""
    before = free_kib(m)
    start = len(m.text())
    jobs = []
    up = re.search(r"^uptime\s+(\d+)\.(\d{3}) s", m.run("stats"), re.M)
    at = int(up[1]) * 1000 + int(up[2]) + 1000  # a second from now: all four started by then
    for i in range(4):
        out = m.run(f"start +rng hello rng 4 200 {at} {300 + 400 * i}")
        f = re.search(r"start: job (\d+): task \d+ 'hello'\n", out)
        check(f, "start hello rng", out)
        jobs.append(f[1])
    words = []
    since(m, start, r"hello: rng:(?: [0-9a-f]{8}){200}\n(?:.|\n)*hello: rng:(?: [0-9a-f]{8}){200}\n(?:.|\n)*"
                    r"hello: rng:(?: [0-9a-f]{8}){200}\n(?:.|\n)*hello: rng:(?: [0-9a-f]{8}){200}\n", timeout=20)
    for j in jobs:
        out = m.run(f"wait {j} 20000", timeout=30)
        check("exited with 0" in out, f"job {j}", out)
    lines = re.findall(r"hello: rng:((?: [0-9a-f]{8}){200})\n", m.text()[start:])
    check(len(lines) == 4, f"{len(lines)} of 4 readers reported", m.tail())
    for l in lines:
        words += l.split()
    check("00000000" not in words, "a read came back zero")
    check(len(set(words)) == len(words), f"{len(words) - len(set(words))} reads came back the same as another")
    out = m.run("rng test", timeout=15)
    f = re.search(r"peak (\d+) in flight", out)
    check(f and int(f[1]) >= 2, "reads from different clients were never in flight together", out)
    check(free_kib(m) == before, "leaked memory")

def test_rng_restart(m, st):
    """Crashing the rng driver: the kernel shuts the device off and releases
    it, and the restarted driver resets it, sets its queue up again, and
    works."""
    start = len(m.text())
    out = m.run("rng crash", timeout=15)
    check("rng crash: E_DEAD" in out, "the crash call didn't fail with E_DEAD", out)
    since(m, start, r"kiln: PCI 00:08\.0 released: its driver died \(bus mastering off, MSI off\)")
    since(m, start, r"kiln: restarted task \d+ 'rng'")
    since(m, start, r"kiln: PCI 00:08\.0 claimed by 'rng'")
    test_rng(m, st)

def date_of(secs):
    """What the time service shows for `secs` seconds since 1970, worked out
    with Python's datetime: shifted by whole 400-year cycles (146097 days,
    a whole number of weeks) into its range."""
    days, s = divmod(secs, 86400)
    k = days // 146097
    d = datetime.date(1970, 1, 1) + datetime.timedelta(days=days - k * 146097)
    y = d.year + 400 * k
    era = f"{y} AD" if y >= 1 else f"{1 - y} BC"
    return f"{d.strftime('%A')} {d.day} {d.strftime('%B')} {era}, {s // 3600:02}:{s // 60 % 60:02}:{s % 60:02} UTC"


def time_now(m):
    """glaze's `time`: (seconds, where from), after checking the date shown
    is those seconds'."""
    out = m.run("time")
    f = re.fullmatch(r"(.+) \((-?\d+), ([^)]+)\)\n", out)
    check(f, "time", out)
    secs = int(f[2])
    check(f[1] == date_of(secs), f"time shows {f[1]!r} for {secs}, expected {date_of(secs)!r}")
    return secs, f[3]


def test_time(m, st):
    """The time service counts on from the CMOS clock (QEMU's is the host's
    UTC), shows any i64 of seconds as a date, BC or AD, reads dates back,
    and lets glaze (with the SET right) make it 500 BC."""
    # The kernel reads the CMOS clock as soon as its own clock starts, so
    # within a few ms of uptime 0 (more, if it caught the clock updating).
    f = re.search(r"^cmos clock    (-?\d+) s since 1970 at (\d+) us uptime$", m.run("stats"), re.M)
    check(f and abs(int(f[1]) - time.time()) < 600 and int(f[2]) < 100_000, "stats: the CMOS clock at boot", f[0] if f else "")
    secs, src = time_now(m)
    check(src == "from the CMOS clock", "where the time came from", src)
    check(abs(secs - time.time()) < 5, f"the time service says {secs}, the host {time.time():.0f}")
    time.sleep(2.2)
    later, _ = time_now(m)
    check(2 <= later - secs <= 4, f"2.2 s later the clock moved {later - secs} s")
    for t in (0, -1, 951782400, -62135596800, -62135596801, -77914137600, 2**63 - 1, -2**63, 1797166245):
        check(m.run(f"time {t}") == f"{t}: {date_of(t)}\n", f"time {t}")
    for text, t in (("500 BC", -77914137600), ("44-3-15 12:00 BC", -63517780800), ("1-12-31 23:59:59 bc", -62135596801),
                    ("2000-02-29", 951782400), ("292277026596-12-04 15:30:07", 2**63 - 1),
                    ("292277022658-01-27 08:29:52 BC", -2**63)):
        check(m.run(f"time {text}") == f"{t}: {date_of(t)}\n", f"time {text}")
    for text, why in (("0 AD", "there was no year 0 (1 BC is followed by 1 AD)"), ("2001-02-29", "no such day in that month"),
                      ("2000-13-01", "no such month"), ("2000 24:00", "no such time of day"),
                      ("9223372036854775808", "too far from 1970 for 64 bits of seconds"),
                      ("292277022658-01-27 08:29:51 BC", "too far from 1970 for 64 bits of seconds"),
                      ("half past nine", "expected YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD] [UTC]")):
        check(m.run(f"time {text}") == f"time: {why}\n", f"time {text}")
    # Setting it needs the SET right: a copy of glaze's handle without it
    # is refused by the kernel, and reading through it still works.
    noset = new_handle(m, "dup time call")
    check(raw(m, f"call {noset} SET 5") == ("E_PERM", "ready"), "SET without the right was not refused")
    check(raw(m, f"call {noset} NOW")[0] == "ok", "NOW without SET")
    m.run(f"close {noset}")
    out = m.run("time set 500 BC")
    check(out == f"time: set to {date_of(-77914137600)} (-77914137600)\n", "time set 500 BC", out)
    secs, src = time_now(m)
    check(src == "as set" and -77914137600 <= secs <= -77914137600 + 2, "after time set 500 BC", f"{secs}, {src}")
    # Two seconds before the last an i64 holds: it runs on into 292
    # billion BC.
    out = m.run("time set 9223372036854775806")
    check(out == f"time: set to {date_of(2**63 - 2)} (9223372036854775806)\n", "time set to the end", out)
    time.sleep(3.2)
    secs, _ = time_now(m)
    check(-2**63 <= secs <= -2**63 + 3, f"3 s after the last second but two the clock says {secs}")
    check(m.run("time set") == "usage: time set <seconds since 1970 | YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD]>\n", "time set alone")
    check(m.run("time set 0 AD") == "time: there was no year 0 (1 BC is followed by 1 AD)\n", "time set to a bad date")
    check(time_now(m)[1] == "as set", "a bad SET changed the clock")


def test_time_restart(m, st):
    """What SET said lives only in the time service: the restarted service
    starts again from the CMOS clock."""
    m.run("time set 500 BC")
    start = len(m.text())
    out = m.run("time crash")
    check(out.endswith("time: E_DEAD\n"), "the crash call didn't fail with E_DEAD", out)
    since(m, start, r"kiln: restarted task \d+ 'time'")
    secs, src = time_now(m)
    check(src == "from the CMOS clock" and abs(secs - time.time()) < 5, "after a restart", f"{secs}, {src}")


def test_echo(m, st):
    out = m.run("echo hello   kiln world")
    check(out == "hello kiln world\n", "echo output wrong", out)


def test_unknown_command(m, st):
    out = m.run("frobnicate")
    check("frobnicate: command not found" in out, "no 'command not found'", out)


def test_ctrl_c_cancels_line(m, st):
    m.type("echo never\x03")
    m.expect(r"\^C\n")
    m.expect(re.escape(PROMPT))
    out = m.run("echo after")
    check(out == "after\n", "line after ^C wrong", out)


def test_help(m, st):
    out = m.run("help")
    for cmd in ("echo", "cat", "ps", "stats", "ping", "handles", "trace", "wasm", "crash", "exit", "poweroff"):
        check(re.search(rf"^\s+{cmd}\b", out, re.M), f"help does not list '{cmd}'", out)


def tids_in(ranges):
    """The task numbers in a boot log list like "1-4, 11"."""
    tids = set()
    for part in ranges.split(", "):
        a, _, b = part.partition("-")
        tids.update(range(int(a), int(b or a) + 1))
    return tids


def check_task_layout(m, rows):
    """The boot tasks are tasks 1, 2, ... in the boot manifest's order, and
    init's services follow in /etc/init's order; the boot log's "started
    tasks" lines name every boot task's number once, and each task they
    list is one of its line's."""
    check(sorted(BOOT_PRIVILEGES) == sorted(BOOT_TASKS), "the manifest's privileges", BOOT_PRIVILEGES)
    for i, name in enumerate(BOOT_TASKS):
        if name in rows:
            check(rows[name][0] == i + 1, f"boot task '{name}' is task {rows[name][0]}, expected {i + 1}")
            check(rows[name][5] == BOOT_PRIVILEGES[name], f"boot task '{name}' has privileges {rows[name][5]}, the manifest {BOOT_PRIVILEGES[name]}")
    for i, name in enumerate(INIT_SERVICES):
        check(name in rows and rows[name][0] == len(BOOT_TASKS) + 1 + i,
              f"'{name}' is not task {len(BOOT_TASKS) + 1 + i}: {rows.get(name)}")
        want = "---s" if name in INIT_SPAWNERS else "----"
        check(rows[name][5] == want, f"'{name}' has privileges {rows[name][5]}, expected {want}")
    check(rows["idle"][5] == "----", f"idle has privileges {rows['idle'][5]}")
    lines = re.findall(r"kiln: started tasks ([\d, -]+?)((?: '\w+' at 0x[0-9a-f]+)*)\n", m.text())
    check(len(lines) == 2, "two lines of boot tasks", lines)
    listed = []
    for ranges, names in lines:
        tids = tids_in(ranges)
        listed += sorted(tids)
        for name in re.findall(r"'(\w+)'", names):
            check(rows[name][0] in tids, f"'{name}' (task {rows[name][0]}) is on the line for tasks {ranges}")
    check(sorted(listed) == list(range(1, len(BOOT_TASKS) + 1)), f"the boot log lists tasks {listed}")


def test_ps(m, st):
    rows = ps(m)
    check_task_layout(m, rows)
    expect = {
        "idle": (0, "ready"),
        # The boot tasks: drivers and servers, and init.
        "console": "recv-blocked",
        "names": "recv-blocked",
        "init": "sleeping",
        "diskfs": "recv-blocked",
        "rng": "recv-blocked",
        "vblk": "recv-blocked",
        # Spawned by init, from the initial ramdisk, as /etc/init lists them.
        "ping": "recv-blocked",
        "upper": "recv-blocked",
        "wc": "recv-blocked",
        "wasm": "recv-blocked",
        "shout": "recv-blocked",
        "time": "recv-blocked",
        "glaze": "running",
    }
    check(rows["idle"][:2] == (0, "ready"), f"idle is {rows['idle'][:2]}")
    del expect["idle"]
    for name, state in expect.items():
        check(name in rows, f"ps has no '{name}' row: {rows}")
        ok = rows[name][1] in CONSOLE_STATES if name == "console" else rows[name][1] == state
        check(ok, f"ps '{name}' is {rows[name][1]}, expected {state}")
        check(rows[name][3] == 0, f"'{name}' already restarted {rows[name][3]} times")
    st.glaze_pages = rows["glaze"][2]


# Where a KX image may start: from USER_BASE to 1 MiB below the stack top,
# minus the image itself.
USER_BASE = 0x40_0000
IMAGE_LIMIT = 0x8000_0000 - 0x10_0000


def glaze_base(m):
    """glaze's own idea of where its image starts (`stats`)."""
    out = m.run("stats")
    f = re.search(r"glaze image\s+at 0x([0-9a-f]+)", out)
    check(f, "stats printed no image line", out)
    return int(f[1], 16)


def test_load_bases(m, st):
    """Every task's image is at its own random page-aligned base, and the
    program really runs there."""
    rows = ps(m)
    bases = {name: row[4] for name, row in rows.items() if name != "idle"}
    for name, base in bases.items():
        check(base % 4096 == 0, f"'{name}' base {base:#x} is not page-aligned")
        check(USER_BASE <= base and base + rows[name][2] * 4096 <= IMAGE_LIMIT + 256 * 4096,
              f"'{name}' base {base:#x} is outside the image area")
    for name, base in st.boot_bases.items():
        check(bases[name] == base, f"ps shows '{name}' at {bases[name]:#x}, the kernel log {base:#x}")
    # Eight tasks (four running the same program) in ~500,000 slots: a
    # repeat would mean the bases aren't random.
    check(len(set(bases.values())) == len(bases), f"two tasks share a base: {bases}")
    check(USER_BASE not in bases.values(), f"a task is at the link address: {bases}")
    check(glaze_base(m) == bases["glaze"], f"glaze sees itself at {glaze_base(m):#x}, ps at {bases['glaze']:#x}")
    st.glaze_base = bases["glaze"]


def in_glaze(st, addr):
    return st.glaze_base <= addr < st.glaze_base + st.glaze_pages * 4096


def expect_new_glaze_base(m, st, why, restart):
    f = m.expect(r"kiln: restarted task \d+ 'glaze' at 0x([0-9a-f]+)\s")
    m.expect(rf"\[glaze restarted by the kernel, restart #{restart}\]")
    m.expect(re.escape(PROMPT))
    base = int(f[1], 16)
    check(base != st.glaze_base, f"glaze restarted ({why}) at the same base {base:#x}")
    check(glaze_base(m) == base, f"glaze sees itself at {glaze_base(m):#x}, the kernel loaded it at {base:#x}")
    st.glaze_base = base


def test_handles(m, st):
    """glaze boots holding exactly the handles /etc/init gives it, each with
    the name glaze finds it by."""
    out = m.run("handles")
    rows = {}
    for line in out.splitlines():
        f = re.match(r"\s*(\d+)\s+(\S+)\s+(\w+)\s+('[^']*'|0x[0-9a-f]+)\s+(\w+)\s+(\S+)\s+(\d+)\s*(.*)$", line)
        if f:
            check(f[2] not in rows, f"two handles are called {f[2]!r}", out)
            rows[f[2]] = (f[3], f[4], f[5], f[6], int(f[7]), f[8].split())
    # An endpoint's epoch counts its owner's restarts (0 for a driver that
    # isn't running: user mode, tools/um_test.py, has no devices).
    restarts = collections.defaultdict(int, {name: row[3] for name, row in ps(m).items()})
    want = {
        "console": ("client", "'glaze'", "console", "ready", restarts["console"], ["call", "grant", "trace", "POWER"]),
        "ping": ("client", "'glaze'", "ping", "idle", restarts["ping"], ["send", "call", "grant", "trace"]),
        "self": ("owner", "0x00000000", "glaze", "-", restarts["glaze"], ["recv", "mint"]),
    }
    for name in ("upper", "rev", "grep", "wc"):
        want[name] = ("client", "'glaze'", "pipe", "idle", restarts[name], ["call", "grant", "trace", "WIRE"])
    want["wasm"] = ("client", "'glaze'", "wasm", getattr(st, "wasm_state", "empty"), restarts["wasm"], ["call", "grant", "trace"])
    want["edu"] = ("client", "'glaze'", "edu", "ready", restarts["edu"], ["call", "trace"])
    want["usb"] = ("client", "'glaze'", "usb", "ready", restarts["xhci"], ["call", "trace"])
    want["acpi"] = ("client", "'glaze'", "acpi", "ready", restarts["acpi"], ["call", "trace", "POWER"])
    # The root directory: its badge is the root's inode number, 1.
    want["fs"] = ("client", "0x00000001", "fs", "ready", restarts["fs"], ["call", "grant", "trace", "WRITE"])
    # The ramdisk, read-only.
    want["block"] = ("client", "'glaze'", "block", "ready", restarts["ramdisk"], ["call", "trace"])
    # The NVMe disk, through a protocol that has no way to write.
    want["disk"] = ("client", "'glaze'", "disk", "ready", restarts["nvme"], ["call", "trace"])
    # The name server: glaze may register, and pass what it looks up on.
    want["names"] = ("client", "'glaze'", "names", "ready", restarts["names"], ["call", "grant", "trace", "REGISTER"])
    # The disk volume's root directory (/disk).
    want["diskfs"] = ("client", "0x00000001", "fs", "ready", restarts["diskfs"], ["call", "grant", "trace", "WRITE"])
    # The virtio entropy driver.
    want["rng"] = ("client", "'glaze'", "rng", "ready", restarts["rng"], ["call", "grant", "trace"])
    # The time service, which glaze may set.
    want["time"] = ("client", "'glaze'", "time", "ready", restarts["time"], ["call", "grant", "trace", "SET"])
    # The virtio disk, as the NVMe one.
    want["vblk"] = ("client", "'glaze'", "disk", "ready", restarts["vblk"], ["call", "trace"])
    check(rows == want, f"glaze's handles are {rows}, expected {want}", out)


def test_stats(m, st):
    st.free_at_boot = free_kib(m)
    out = m.run("stats")
    for key in ("uptime", "ctx switches", "ipc messages", "syscalls"):
        check(re.search(rf"^{key}\s+\d", out, re.M), f"stats has no '{key}'", out)
    check(st.free_at_boot > 0, "no free memory reported")


def test_ping_ipc(m, st):
    out = m.run("ping 5000", timeout=60)
    f = re.search(r"5000 round trips to the ping server in ~\d+ ms: (\d+) cycles per call\+reply", out)
    check(f, "ping did not complete 5000 round trips", out)
    st.info.append(f"ping: {f[1]} cycles per call+reply")


def elapsed(out, what):
    f = re.search(rf"{re.escape(what)}\s+(timed out|failed|returned) after (\d+) ms \(result (0x[0-9a-f]+)\)", out)
    check(f, f"no result for {what!r}", out)
    return f[1], int(f[2]), int(f[3], 16)


def test_syscall_preserves_registers(m, st):
    out = m.run("regs 20000", timeout=60)
    check("regs: 20000 system calls preserved all 12 registers" in out, "a system call changed a register", out)


def test_fpu(m, st):
    """User programs use SSE, and each task has FPU registers of its own:
    tasks fill theirs (all of SSE's, or AVX's where the CPU has it, MXCSR
    and the x87 control word) with values of their own and check them after
    every yield and sleep while each other and the rest of the system run,
    then while two of them spin at once and preempt each other; a new task
    starts with the default state."""
    start = len(m.text())
    kept = r"hello: fpu: (\d+) rounds, (?:x|y)mm0-15, MXCSR and FCW kept; preempted mid-spin in (\d+)\n"

    def jobs(*cmds):
        ids = []
        for c in cmds:
            out = m.run(f"start {c}")
            f = re.search(r"start: job (\d+): task \d+ 'hello'\n", out)
            check(f, c, out)
            ids.append(f[1])
        return ids

    # Many short rounds: yields and sleeps, with each other and everyone else.
    ids = jobs("hello fpu 1 300 100000", "hello fpu 2 300 100000")
    out = m.run("run hello fpu 3 300 100000", timeout=60)
    check(re.search(kept, out), "registers changed", out)
    for j in ids:
        out = m.run(f"wait {j} 60000", timeout=70)
        check("exited with 0" in out, f"job {j}", out)
    # A few long rounds, two tasks spinning at once: the timer takes the CPU
    # from one in the middle of its spin and gives it to the other.
    ids = jobs("hello fpu 4 6 40000000", "hello fpu 5 6 40000000")
    for j in ids:
        out = m.run(f"wait {j} 120000", timeout=130)
        check("exited with 0" in out, f"job {j}", out)
    text = m.text()[start:]
    got = re.findall(kept, text)
    check(len(got) == 5, f"{len(got)} of 5 tasks kept their registers", text)
    check(all(int(p) >= 1 for r, p in got if r == "6"), "a spinning task was never preempted", text)
    starts = re.findall(r"hello: fpu: started with MXCSR (0x[0-9a-f]+), FCW (0x[0-9a-f]+)\n", text)
    check(starts == [("0x1f80", "0x37f")] * 5, "a task didn't start with the default FPU state", text)
    check(text.count("hello: fpu: sum of 1/k^2 = 1.644924, 2/3 = 0.666667\n") == 5, "floating point", text)


def test_heap(m, st):
    """Programs have a heap (`alloc`): a vector of 100000, strings, a map
    and thousands of boxes of random sizes, all checked and dropped; the
    second pass reuses the first's memory; the kernel gets it all back when
    the task ends. Asking for more than a task may have: `try_reserve`
    refuses, a plain allocation panics, and the task ends with status 101."""
    m.run("run hello")  # glaze's buffer for loading programs: made the first time
    before = free_kib(m)
    out = m.run("run hello heap", timeout=60)
    passes = re.findall(r"hello: heap: pass (\d): (.+?); (\d+) bytes in use, (\d+) KiB from the kernel, "
                        r"peak (\d+) KiB, (\d+) allocations, (\d+) frees\n", out)
    check(len(passes) == 2, "two passes", out)
    for p in passes:
        check(p[1] == "all there", f"pass {p[0]}: what was stored came back wrong", out)
        check(p[2] == "0", f"pass {p[0]}: bytes left in use", out)
        check(p[5] == p[6], f"pass {p[0]}: allocations and frees differ", out)
    check(int(passes[0][3]) >= int(passes[0][4]) > 1000, "the peak", out)
    check(passes[1][3] == passes[0][3], "the second pass took more memory from the kernel", out)
    check(re.search(r"run: task \d+ 'hello' exited with 0\n$", out), "exit status", out)
    check(free_kib(m) == before, "the heap's memory wasn't freed with the task")
    out = m.run("run hello heap oom", timeout=30)
    check("hello: heap: try_reserve of 128 MiB: refused\n" in out, "try_reserve", out)
    check(re.search(r"panic: panicked at .+\nmemory allocation of 134217728 bytes failed\n", out), "the panic", out)
    check("got" not in out and re.search(r"run: task \d+ 'hello' exited with 101\n$", out), "a panic's exit status", out)
    check(free_kib(m) == before, "leaked memory")


def test_ipc_timeouts(m, st):
    out = m.run("timeout")
    E_TIMEOUT = (1 << 64) - 6
    for what, ms in (("recv on my endpoint, 50 ms timeout:", 50), ("call with no reply, 100 ms timeout:", 100)):
        res, t, code = elapsed(out, what)
        check(res == "timed out" and code == E_TIMEOUT, f"{what} {res} with {code:#x}", out)
        # At least the timeout, and (with a one-shot timer set for the
        # deadline itself, not the next tick) barely more.
        check(ms <= t <= ms + 5, f"{what} took {t} ms", out)
    res, t, code = elapsed(out, "recv poll (0 ms):")
    check(res == "timed out" and t <= 1, f"recv poll: {res} after {t} ms", out)
    check("ping server still answers: yes" in out, "ping server broken after a timed-out call", out)
    check("ping handle after the dropped call: uncertain" in out, "a delivered, unanswered call left the state known", out)
    check("ping handle after RESET: idle" in out, "RESET did not bring the ping handle back to idle", out)
    rows = ps(m)
    check(rows["ping"][1] == "recv-blocked", f"ping server is {rows['ping'][1]}")


def raw(m, cmd):
    """Run a glaze `call`/`send` command; return (result name, state after)."""
    out = m.run(cmd)
    f = re.search(r": (\w+) \(0x[0-9a-f]+\), state now (\S+)", out)
    check(f, f"no result for {cmd!r}", out)
    return f[1], f[2]


def test_protocols(m, st):
    steps = [
        # The console's protocol has no label 99. If the console had seen it,
        # it would have answered E_INVAL.
        ("call console 99", "E_PROTOCOL", "ready"),
        ("call ping END", "E_PROTOCOL", "idle"),  # END while idle
        ("send ping BEGIN", "E_PROTOCOL", "idle"),  # BEGIN must be a call
        ("call ping BEGIN", "ok", "session"),
        ("call ping BEGIN", "E_PROTOCOL", "session"),
        ("call ping ECHO", "ok", "session"),
        ("call ping END", "ok", "idle"),
        # A call that times out after the server took it leaves the state
        # unknown: only rules for any state (ECHO, DROP, RESET) match.
        ("call ping BEGIN", "ok", "session"),
        ("call ping DROP 50", "E_TIMEOUT", "uncertain"),
        ("call ping END", "E_PROTOCOL", "uncertain"),
        ("call ping BEGIN", "E_PROTOCOL", "uncertain"),
        ("call ping ECHO", "ok", "uncertain"),
        ("call ping RESET", "ok", "idle"),
        ("call ping BEGIN", "ok", "session"),
        ("call ping END", "ok", "idle"),
        ("call self 1", "E_BADHANDLE", "-"),  # an owner handle can't call
        ("call 31 1", None, None),
        ("call nosuch 1", None, None),
    ]
    for cmd, want_res, want_state in steps:
        if want_res is None:
            out = m.run(cmd)
            check(out in ("call: no handle in slot 31\n", "call: no handle 'nosuch'\n"), f"{cmd!r} found a handle", out)
            continue
        res, state = raw(m, cmd)
        check((res, state) == (want_res, want_state), f"{cmd!r}: {res}, state {state}; expected {want_res}, state {want_state}")
    rows = ps(m)
    check(rows["ping"][1] == "recv-blocked" and rows["ping"][3] == 0, f"ping server is unwell: {rows['ping']}")


def new_handle(m, cmd):
    out = m.run(cmd)
    f = re.search(r": new handle in slot (\d+)", out)
    check(f, f"{cmd!r} made no handle", out)
    return int(f[1])


def handle_rows(m):
    out = m.run("handles")
    rows = {}
    for line in out.splitlines():
        f = re.match(r"\s*(\d+)\s+(\S+)\s+(\w+)\s+('[^']*'|0x[0-9a-f]+)\s+(\w+)\s+(\S+)\s+(\d+)\s*(.*)$", line)
        if f:
            rows[int(f[1])] = (f[3], f[4], f[5], f[8].split())
    return rows


def test_handle_passing(m, st):
    # A copy of the console handle without POWER can't power off: the
    # kernel refuses (E_PERM) and the console never hears of it.
    nopower = new_handle(m, "dup console call grant")
    check(raw(m, f"call {nopower} POWEROFF") == ("E_PERM", "ready"), "poweroff without POWER was not refused")
    # Rights only shrink: asking for POWER back gives a copy without it.
    again = new_handle(m, f"dup {nopower} call grant POWER")
    check(handle_rows(m)[again][3] == ["call", "grant"], f"dup added rights: {handle_rows(m)[again]}")
    m.run(f"close {again}")

    # glaze passes ping the POWER-less console handle; ping writes through it.
    out = m.run(f"call ping PRINT +{nopower} hello from ping")
    check(re.search(r"^ping: hello from ping$", out, re.M), "ping did not write through the passed handle", out)
    check(": ok (0x0)" in out, "PRINT failed", out)
    check(nopower in handle_rows(m), "passing a handle took it away from glaze")

    # Passing needs GRANT on the handle passed, and only client handles pass.
    nogrant = new_handle(m, "dup console call")
    out = m.run(f"call ping PRINT +{nogrant} should not appear")
    check(": E_PERM" in out and "ping: should" not in out, "a handle without GRANT was passed", out)
    check(raw(m, "call ping PRINT +self owner")[0] == "E_BADHANDLE", "an owner handle was passed")
    check(raw(m, "call ping PRINT +31 empty")[0] == "E_BADHANDLE", "an empty slot was passed")

    # Fill ping's table, two passed handles at a time. Each call also needs a
    # slot for its reply handle, so with 46 free slots (48, less slot 0 and
    # ping's own endpoint) 22 calls fit and the 23rd fails as a whole.
    kept = 0
    for i in range(30):
        out = m.run("call ping KEEP +ping +ping")
        if ": E_NOSPACE" in out:
            break
        f = re.search(r"reply args\[0\] = (\d+)", out)
        check(f and int(f[1]) == kept + 2, f"KEEP #{i + 1}", out)
        kept += 2
    check(kept == 44, f"ping's table took {kept} passed handles before E_NOSPACE, expected 44")
    # Nothing was half-passed: one handle (two slots with the reply) still fits.
    out = m.run("call ping KEEP +ping")
    check("reply args[0] = 45" in out, "a failed message left a handle behind", out)
    out = m.run("call ping FREE")
    check("reply args[0] = 45" in out, "FREE", out)

    # Minting: the owner of glaze's endpoint makes a badged client handle.
    visitor = new_handle(m, "mint self visitor call")
    check(handle_rows(m)[visitor] == ("client", "'visitor'", "glaze", ["call"]), f"minted {handle_rows(m)[visitor]}")
    for cmd, err in (("mint 3 1 recv", "E_INVAL"), ("mint 1 x call", "E_BADHANDLE"),
                     (f"mint 3 {1 << 63} call", "E_INVAL"), (f"dup 3 call", "E_BADHANDLE")):
        out = m.run(cmd)
        check(f": {err}" in out, f"{cmd!r} should fail with {err}", out)

    for h in (nopower, nogrant, visitor):
        m.run(f"close {h}")
    test_handles(m, st)  # back to the boot handles
    rows = ps(m)
    check(rows["ping"][1] == "recv-blocked" and rows["console"][1] in CONSOLE_STATES, f"a server is stuck: {rows}")


def test_sleep(m, st):
    out = m.run("sleep 200")
    f = re.search(r"slept (\d+) ms \(asked for 200\)", out)
    check(f and 200 <= int(f[1]) <= 205, "sleep 200 took the wrong time", out)


def timer_irqs(m):
    f = re.search(r"^timer irqs\s+(\d+)", m.run("stats"), re.M)
    check(f, "stats shows no timer irqs")
    return int(f[1])


SPUN = r"spun (\d+) ms: timer irqs \+(\d+), context switches \+(\d+)"


def test_tickless(m, st):
    """No periodic tick: the timer goes off only when something is due."""
    # Idle for 300 ms: one interrupt for the sleep's own deadline, and maybe
    # one left over from a slice timer nobody needed in the end (a 100 Hz
    # tick would have given 30).
    n0 = timer_irqs(m)
    m.run("sleep 300")
    n = timer_irqs(m) - n0
    check(1 <= n <= 3, f"{n} timer interrupts during a 300 ms sleep")
    # Busy, with nothing else ready: glaze keeps the CPU throughout (at most
    # one leftover alarm, which finds nothing to do).
    out = m.run("spin 200")
    f = re.search(SPUN, out)
    check(f and int(f[1]) >= 200 and int(f[2]) <= 1 and f[3] == "0", "an uncontested spin was interrupted", out)
    # A key arrives mid-spin, so the console becomes ready: the time-slice
    # timer preempts glaze for it, then glaze finishes. (Backspace on an
    # empty line, so glaze ignores the key afterwards.)
    m.type("spin 400\r")
    m.expect(r"spin 400\n")
    time.sleep(0.15)
    m.type("\x7f")
    f = m.expect(SPUN)
    check(int(f[2]) >= 1 and int(f[3]) >= 2, f"a key during a spin: timer irqs +{f[2]}, switches +{f[3]}")
    m.expect(re.escape(PROMPT))


def test_crash_restarts_glaze(m, st):
    m.type("crash kernel\r")
    m.expect(r"reading kernel memory at 0xffffffff80000000")
    m.expect(r"kiln: task \d+ 'glaze' killed: page fault .*\(protection violation on read at 0xffffffff80000000\)")
    expect_new_glaze_base(m, st, "after a crash", 1)
    check("isolation is broken" not in m.text(), "user mode read kernel memory")
    rows = ps(m)
    check(rows["glaze"][3] == 1, f"glaze restarts = {rows['glaze'][3]}, expected 1")
    check(rows["glaze"][2] == st.glaze_pages, f"glaze has {rows['glaze'][2]} pages after restart, {st.glaze_pages} before")


def test_kernel_log_off_screen(m, st):
    """Once the console has the screen, the kernel's log goes to serial only.
    After a clear, the console's text fills the top rows; the kernel's own
    log is far longer, so a line it drew would land below, uncovered."""
    m.run("clear")
    m.type("crash\r")
    m.expect(r"kiln: task \d+ 'glaze' killed")
    m.expect(r"\[glaze restarted by the kernel, restart #\d+\]")
    m.expect(re.escape(PROMPT))
    time.sleep(0.3)
    rows, _ = read_screen(*screendump(st.monitor, "build/test-screen.ppm"))
    on_screen = [r.rstrip() for r in rows if "killed" in r or r.startswith("kiln: ")]
    check(not on_screen, f"kernel log lines on the console's screen: {on_screen}")


def test_exit_restarts_glaze(m, st):
    m.type("exit\r")
    m.expect(r"bye \(the kernel will restart me\)")
    expect_new_glaze_base(m, st, "after exit", 2)


def test_nx_stack(m, st):
    m.type("crash nx\r")
    m.expect(r"jumping to code on the stack at 0x7fff")
    m.expect(r"kiln: task \d+ 'glaze' killed: page fault at rip=0x7fff[0-9a-f]+ \(instruction fetch from non-executable page")
    expect_new_glaze_base(m, st, "after an NX fault", 3)
    check("NX is not enforced" not in m.text(), "user code ran from the stack")


def test_wx_text(m, st):
    m.type("crash wx\r")
    f = m.expect(r"writing to my own code at 0x([0-9a-f]+)\.\.\.")
    check(in_glaze(st, int(f[1], 16)), f"glaze's code at {f[1]} is outside its image at {st.glaze_base:#x}")
    m.expect(rf"kiln: task \d+ 'glaze' killed: page fault .*\(protection violation on write at 0x{f[1]}\)")
    expect_new_glaze_base(m, st, "after a W^X fault", 4)
    check("text is writable" not in m.text(), "user code wrote to its own text")


def nx_image_data(m, st, kind, what, restart):
    """Data in the image (read-only or writable) is mapped without execute
    permission."""
    m.type(f"crash {kind}\r")
    f = m.expect(rf"jumping to {what} data at 0x([0-9a-f]+)\.\.\.")
    check(in_glaze(st, int(f[1], 16)), f"glaze's {what} data at {f[1]} is outside its image at {st.glaze_base:#x}")
    m.expect(rf"kiln: task \d+ 'glaze' killed: page fault at rip=0x{f[1]} \(instruction fetch from non-executable page")
    expect_new_glaze_base(m, st, f"after an NX fault in {what} data", restart)
    check("it is executable" not in m.text(), f"user code ran from {what} data")


def test_nx_rodata(m, st):
    nx_image_data(m, st, "rodata", "read-only", 5)


def test_nx_data(m, st):
    nx_image_data(m, st, "data", "writable", 6)


def test_int80_is_gone(m, st):
    # Every system call so far went through `syscall`; the old `int 0x80`
    # gate must no longer be reachable from user mode (#GP, error = vector*8+2).
    m.type("crash int80\r")
    f = m.expect(r"kiln: task \d+ 'glaze' killed: general protection fault at rip=0x([0-9a-f]+) \(error code 0x402\)")
    check(in_glaze(st, int(f[1], 16)), f"the fault at rip={f[1]} is outside glaze's image at {st.glaze_base:#x}")
    expect_new_glaze_base(m, st, "after int 0x80", 7)
    check("int 0x80 still works" not in m.text(), "int 0x80 still enters the kernel")


def test_ipc_after_restarts(m, st):
    # The new glaze instance can still talk to the console and ping servers.
    out = m.run("ping 100")
    check("100 round trips" in out, "ping failed after glaze restarts", out)
    rows = ps(m)
    check(rows["console"][3] == 0 and rows["ping"][3] == 0, f"a server restarted: {rows}")
    test_handles(m, st)  # a restarted glaze gets the same handles back


def test_no_leak_across_restarts(m, st):
    for _ in range(3):
        m.type("crash\r")
        m.expect(r"\[glaze restarted by the kernel, restart #\d+\]")
        m.expect(re.escape(PROMPT))
    free = free_kib(m)
    check(free == st.free_at_boot, f"free memory {free} KiB after 8 restarts, {st.free_at_boot} KiB at boot")


def test_ping_restart(m, st):
    """A server crash doesn't cut its clients off: the endpoint survives."""
    free = free_kib(m)
    check(raw(m, "call ping BEGIN") == ("ok", "session"), "BEGIN")
    # glaze was waiting for the reply when ping died: E_DEAD, and since ping
    # took the call, glaze can't know whether it acted on it.
    out = m.run("call ping CRASH")
    check(re.search(r"kiln: task \d+ 'ping' killed: page fault", out), "ping did not crash", out)
    f = re.search(r": (\w+) \(0x[0-9a-f]+\), state now (\S+)", out)
    check(f and (f[1], f[2]) == ("E_DEAD", "uncertain"), "a call to a crashing server", out)
    # The same handle reaches the new instance (a call made before the
    # restart finishes waits for it).
    check(raw(m, "call ping ECHO") == ("ok", "uncertain"), "ECHO after the restart")
    check(re.search(r"kiln: restarted task \d+ 'ping'", m.text()), "ping was not restarted")
    check(raw(m, "call ping END")[0] == "E_PROTOCOL", "END from the uncertain state")
    check(raw(m, "call ping RESET") == ("ok", "idle"), "RESET after the restart")
    out = m.run("ping 1000", timeout=60)
    check("1000 round trips" in out, "ping failed after the ping server restarted", out)
    rows = ps(m)
    check(rows["ping"][3] == 1 and rows["ping"][1] == "recv-blocked", f"ping: {rows['ping']}")
    check(rows["console"][3] == 0, f"the console restarted: {rows['console']}")
    test_handles(m, st)  # ping's endpoint is now at epoch 1
    after = free_kib(m)
    check(after == free, f"free memory {after} KiB after ping restarted, {free} KiB before")


def test_replay(m, st):
    """A replayable call survives its server's crash: the kernel delivers it
    again to the restarted instance, at most once."""
    free = free_kib(m)
    r0 = ps(m)["ping"][3]

    def call(cmd):
        out = m.run(cmd)
        f = re.search(r": (\w+) \(0x[0-9a-f]+\), state now (\S+)", out)
        check(f, f"no result for {cmd!r}", out)
        return out, (f[1], f[2])

    check(raw(m, "call ping BEGIN") == ("ok", "session"), "BEGIN")
    # FLAKY =1: the first instance dies holding the call, the new one gets it
    # again (with the console handle passed along) and answers. glaze just
    # sees the answer, and its handle is still in a known state.
    out, res = call("call ping FLAKY =1 +1")
    check(out.count("killed: page fault") == 1, "ping should crash once", out)
    check(f"died in a call from task {ps(m)['glaze'][0]}; replaying it" in out, "no replay", out)
    check(res == ("ok", "session"), f"a replayed call: {res}", out)
    check("reply args[0] = 1" in out, "the server should see one replay", out)
    check(ps(m)["ping"][3] == r0 + 1, "ping restarts after one replay")
    # FLAKY =2 kills the replay too: one replay only, then E_DEAD.
    out, res = call("call ping FLAKY =2")
    check(out.count("killed: page fault") == 2, "ping should crash twice", out)
    check(out.count("replaying it") == 1, "a call is replayed at most once", out)
    check(res == ("E_DEAD", "uncertain"), f"a call out of replays: {res}", out)
    # CRASH isn't replayable: E_DEAD at once.
    check(raw(m, "call ping RESET") == ("ok", "idle"), "RESET")
    out, res = call("call ping CRASH")
    check("replaying" not in out and res == ("E_DEAD", "uncertain"), f"CRASH: {res}", out)
    check(raw(m, "call ping ECHO") == ("ok", "uncertain"), "ECHO after the restarts")
    rows = ps(m)
    check(rows["ping"][3] == r0 + 4, f"ping: {rows['ping']}")
    check(rows["console"][3] == 0, f"the console restarted: {rows['console']}")
    check(raw(m, "call ping RESET") == ("ok", "idle"), "RESET at the end")
    test_handles(m, st)
    after = free_kib(m)
    check(after == free, f"free memory {after} KiB after the replays, {free} KiB before")


TRACE_LINE = re.compile(r"^\s*(\d+)\.(\d{3}) ms  (\S+)\s+(\S+)\s+(.*?)\s*$")


def trace_events(out):
    """The events a glaze trace printed: [(time in us, actor, verb, rest)]."""
    evs = []
    for line in out.splitlines():
        f = TRACE_LINE.match(line)
        if f:
            evs.append((int(f[1]) * 1000 + int(f[2]), f[3], f[4], f[5]))
    return evs


def test_trace(m, st):
    """The kernel's IPC trace shows each message's path: sent, refused,
    delivered, answered, failed or replayed, in order, on the endpoints
    glaze holds R_TRACE handles for."""

    def ping_events(cmd):
        out = m.run(cmd)
        evs = trace_events(out)
        check(evs, f"{cmd!r} traced nothing", out)
        check([e[0] for e in evs] == sorted(e[0] for e in evs), "trace not in time order", out)
        # Leave out the output: glaze's WRITEs and, where the UART sends at
        # line rate (tools/bochs.py), the console's interrupts for it (the
        # UART's, and the kernel's log growing).
        output = lambda a, v, r: " WRITE" in r or ((a, v) == ("kiln", "irq") and r.endswith("-> console"))
        return out, [(a, v, r) for _, a, v, r in evs if not output(a, v, r) and ("ping" in (a + r) or a == "kiln")]

    out, evs = ping_events("trace call 2 ECHO =41")
    want = [
        ("glaze", "call", "ping ECHO =41  [idle]"),
        ("ping", "took", "ECHO from glaze"),
    ]
    check(evs[:2] == want, f"ECHO trace: {evs}", out)
    check(len(evs) == 3 and re.fullmatch(r"ping", evs[2][0]) and re.fullmatch(r"ECHO -> ok =42 to glaze  \(\d+ us\)", evs[2][2]),
          f"ECHO reply: {evs}", out)
    # The command's own output goes through the console, traced too.
    check(re.search(r"glaze\s+call\s+console WRITE", out) and re.search(r"console\s+reply\s+WRITE -> ok", out),
          "the console WRITE calls were not traced", out)

    # Refused by the protocol: never delivered.
    out, evs = ping_events("trace call 2 END")
    check(evs == [("glaze", "REJECT", "ping END: E_PROTOCOL in state idle")], f"END in idle: {evs}", out)
    out, evs = ping_events("trace send 2 ECHO")
    check(evs == [("glaze", "REJECT", "ping ECHO: E_PROTOCOL in state idle")], f"ECHO as a send: {evs}", out)
    out, evs = ping_events("trace call 2 BEGIN")
    check(evs[0] == ("glaze", "call", "ping BEGIN  [idle -> session]"), f"BEGIN: {evs}", out)

    # A missing protocol right.
    slot = new_handle(m, "dup console call")
    out = m.run(f"trace call {slot} REBOOT")
    check(re.search(r"glaze\s+REJECT\s+console REBOOT: E_PERM", out), "REBOOT without POWER", out)

    # Tracing needs R_TRACE: the copy above doesn't have it.
    out = m.run(f"trace on {slot}")
    check(f"trace on {slot}: E_PERM" in out, "traced without R_TRACE", out)
    traceable = new_handle(m, "dup console call trace")
    out = m.run(f"trace off {traceable}")
    check(f"trace off {traceable}: ok" in out, "a copy with R_TRACE may trace", out)
    for h in (slot, traceable):
        m.run(f"close {h}")

    # A call nobody answers: delivered, then the timeout.
    out, evs = ping_events("trace call 2 DROP 30")
    check(evs[:2] == [("glaze", "call", "ping DROP  [session]"), ("ping", "took", "DROP from glaze")]
          and evs[2:] == [("glaze", "FAIL", "ping DROP: E_TIMEOUT, state now uncertain")],
          f"DROP: {evs}", out)
    t = {(a, v): ts for ts, a, v, r in trace_events(out)}
    waited = t[("glaze", "FAIL")] - t[("ping", "took")]
    check(30_000 <= waited <= 36_000, f"the timeout came after {waited} us, not 30 ms", out)

    # A replayed call: the dead instance took it, the kernel queued it again,
    # the new instance took it and answered.
    out, evs = ping_events("trace call 2 FLAKY =1")
    check([e[:2] for e in evs] == [("glaze", "call"), ("ping", "took"), ("kiln", "replay"), ("ping", "took"), ("ping", "reply")],
          f"FLAKY: {evs}", out)
    check(evs[2][2] == "FLAKY from glaze to the restarted ping" and evs[3][2] == "FLAKY from glaze (replay 1)"
          and evs[4][2].startswith("FLAKY -> ok =1 to glaze"), f"FLAKY: {evs}", out)
    check(raw(m, "call ping RESET") == ("ok", "idle"), "RESET")

    # Tracing off: nothing is recorded.
    m.run("ping 5")
    out = m.run("trace show")
    check("(no IPC traced)" in out, "events recorded while tracing was off", out)

    # In the background, ping only: five round trips, three events each, and
    # nothing from the console (not traced).
    m.run("trace on ping")
    m.run("ping 5")
    m.run("trace off")
    out = m.run("trace show")
    evs = trace_events(out)
    check(len(evs) == 15 and all("console" not in e[1] + e[3] for e in evs), f"5 pings: {len(evs)} events", out)
    check([e[2] for e in evs[:3]] == ["call", "took", "reply"], "ping round trip", out)

    # A reply to a caller that gave up, and a keyboard interrupt.
    m.run("trace on console")
    m.run("call console READ 20")
    m.run("x")  # the key ends the read glaze gave up on
    m.run("trace off")
    out = m.run("trace show")
    check(re.search(r"glaze\s+FAIL\s+console READ: E_TIMEOUT", out), "READ timeout not traced", out)
    check(re.search(r"console\s+late\s+reply to glaze, who stopped waiting", out), "late reply not traced", out)
    check(re.search(r"kiln\s+irq\s+4 -> console", out), "keyboard interrupt not traced", out)

    # More than the ring holds: the oldest are lost, and glaze says so.
    out = m.run("trace ping 200", timeout=60)
    f = re.search(r"\((\d+) events were overwritten before they were shown: the kernel keeps the last 256\)", out)
    check(f and int(f[1]) > 300, "no lost events reported", out)
    check(len(trace_events(out)) <= 256, f"{len(trace_events(out))} events shown from a ring of 256", out)
    test_handles(m, st)


def test_pipelines(m, st):
    """glaze chains filter servers like Unix pipes: a command's output goes
    through each stage by IPC and ends at the console. The pipe protocol and
    the WIRE right are enforced by the kernel, and errors come back up."""
    free = free_kib(m)
    out = m.run("echo hello kiln world | upper")
    check(out == "HELLO KILN WORLD\n", "echo | upper", out)
    out = m.run("echo hello kiln world | rev | upper | console")
    check(out == "DLROW NLIK OLLEH\n", "echo | rev | upper | console", out)

    # Any command is a source; grep takes an argument; wc counts at the end.
    # (The tasks without privileges: what ps shows of the console's state
    # may differ from one run to the next; see CONSOLE_STATES.)
    plain = [l for l in m.run("ps").splitlines() if "----" in l]
    out = m.run("ps | grep ---- | wc")
    f = re.fullmatch(r"\s*(\d+)\s+(\d+)\s+(\d+)\n", out)
    check(f, "ps | grep | wc printed no counts", out)
    words = sum(len(l.split()) for l in plain)
    check((int(f[1]), int(f[2])) == (len(plain), words) and int(f[3]) > 0,
          f"wc counted {f.groups()}, expected {len(plain)} lines and {words} words", out)
    out = m.run("help | grep pipe")
    check(out and all("pipe" in l for l in out.splitlines()), "help | grep pipe", out)

    # The keyboard as a source.
    m.type("cat | rev | upper\r")
    m.expect(r"\^C to end\)\n")
    m.type("hello there\r")
    m.expect(r"EREHT OLLEH\n")
    m.type("\x03")
    m.expect(re.escape(PROMPT))

    for cmd, msg in (("echo a | ping", "'ping' is not a filter"), ("echo a | upper | upper", "each filter can appear once"),
                     ("| upper", "usage")):
        out = m.run(cmd)
        check(msg in out, f"{cmd!r} should say {msg!r}", out)

    # The kernel enforces the stream's order, and only WIRE may connect.
    check(raw(m, "call upper DATA") == ("E_PROTOCOL", "idle"), "DATA before OPEN")
    # END let go of the downstream, so OPEN finds the filter unconnected.
    check(raw(m, "call upper OPEN") == ("E_INVAL", "idle"), "OPEN after the pipelines ended")
    nowire = new_handle(m, "dup rev call grant")
    check(raw(m, f"call {nowire} CONNECT +console") == ("E_PERM", "idle"), "CONNECT without WIRE")
    m.run(f"close {nowire}")

    # An error downstream comes back up: upper writes to an endpoint whose
    # protocol takes nothing, so its DATA call fails with that error.
    sink = new_handle(m, "mint self sink call grant")
    check(raw(m, f"call upper CONNECT +{sink}") == ("ok", "idle"), "CONNECT to a sink")
    check(raw(m, "call upper OPEN") == ("ok", "streaming"), "OPEN")
    check(raw(m, "call upper DATA hi") == ("E_PROTOCOL", "streaming"), "the downstream error did not come back")
    check(raw(m, "call upper END") == ("ok", "idle"), "END")
    m.run(f"close {sink}")

    # The trace shows the chain: wiring from the end, OPEN and END passed on,
    # DATA nested call within call down to the console.
    out = m.run("trace echo hi | upper | rev")
    check(out.startswith("IH\n"), "trace echo hi | upper | rev", out)
    evs = [(a, v, r.split("  ")[0]) for _, a, v, r in trace_events(out)]
    order = [("glaze", "call", "rev CONNECT"), ("glaze", "call", "upper CONNECT"), ("glaze", "call", "upper OPEN"),
             ("upper", "call", "rev OPEN"), ("upper", "call", "rev DATA"), ("rev", "call", "console WRITE"),
             ("glaze", "call", "upper END"), ("upper", "call", "rev END")]
    pos = [evs.index(e) if e in evs else -1 for e in order]
    check(-1 not in pos and pos == sorted(pos), f"pipeline trace order: {list(zip(order, pos))}", out)

    # Stages let go of their handles: many pipelines in a row still work.
    for i in range(40):
        out = m.run("echo x | rev | upper")
        check(out == "X\n", f"pipeline {i}", out)
    test_handles(m, st)
    after = free_kib(m)
    check(after == free, f"free memory {after} KiB after the pipelines, {free} KiB before")


def wasm_paste(m, data):
    """`wasm load` a module typed over the serial port as base64."""
    m.type("wasm load\r")
    m.expect(r"empty line; \^C cancels\)\n")
    b64 = base64.b64encode(data).decode()
    for i in range(0, len(b64), 76):
        m.type(b64[i : i + 76] + "\r")
    m.type("\r")
    start = m.pos
    end = m.expect(re.escape(PROMPT), 30)
    return m.text()[start : end.start()]


def test_wasm(m, st):
    """The wasm server runs WebAssembly modules sent to it at run time. A
    module can't touch anything outside its own memory, can't run forever
    and can't crash the server: each of those ends the run with a trap."""
    free = free_kib(m)
    restarts = ps(m)["wasm"][3]
    out = m.run("wasm")
    for name in ("hello", "fib", "primes", "traps", "ops"):
        check(re.search(rf"^\s+{name}\s+\d+ bytes", out, re.M), f"'wasm' does not list {name}", out)

    out = m.run("wasm run hello")
    check(out.startswith("Hello from WebAssembly, sandboxed in kiln's wasm server!\n"), "wasm run hello", out)
    check(re.search(r"wasm: main done \(\d+ instructions\)", out), "hello's summary", out)
    out = m.run("wasm run fib 20")
    f = re.search(r"wasm: main returned (-?\d+) \((\d+) instructions\)", out)
    check(f and f[1] == "6765", "fib 20 should be 6765", out)
    fib_fuel = int(f[2])
    out = m.run("wasm run primes 100")
    primes = [p for p in range(2, 100) if all(p % d for d in range(2, p))]
    check(out.startswith("".join(f"{p}\n" for p in primes)), "primes below 100", out)
    check("main returned 25 " in out, "primes should return 25", out)
    # Every integer instruction, against what V8 computed for the same code.
    out = m.run("wasm run ops")
    check("main returned 0 " in out, "ops: an integer operation differs from V8 (the number is the case)", out)
    # i32 results are signed.
    check("grow returned -1 " in m.run("wasm run traps.grow"), "memory.grow past the maximum should return -1")

    # Its output is the shell's output, so it can feed a pipeline (the wasm
    # server opens a pipe session of its own and joins the stream).
    out = m.run("wasm run primes 100 | wc")
    nbytes = sum(len(str(p)) + 1 for p in primes)
    check(re.search(rf"^\s+25\s+25\s+{nbytes}$", out, re.M), "wasm run primes | wc", out)
    out = m.run("wasm run hello | upper | rev")
    check(out.startswith("!REVRES MSAW S'NLIK NI DEXOBDNAS ,YLBMESSABEW MORF OLLEH\n"), "wasm | upper | rev", out)

    # Every way to fail is a trap, reported, and the server carries on.
    for func, why in (("oob", "out-of-bounds memory access"), ("unreachable", "unreachable executed"),
                      ("div0 0", "integer divide by zero"), ("spin", "out of fuel"), ("deep", "call stack exhausted")):
        out = m.run(f"wasm run traps.{func}")
        check(f"trap: {why}" in out and "E_TRAP" in out, f"traps.{func} should trap with {why!r}", out)
    check("returned 0 " in m.run("wasm run traps.div0 4"), "1/4 is 0")
    out = m.run(f"wasm run fib 20 fuel={fib_fuel - 1}")
    check("out of fuel" in out, "fib 20 with one instruction too few", out)
    check("returned 6765" in m.run(f"wasm run fib 20 fuel={fib_fuel}"), "fib 20 with just enough fuel")
    check("no exported function" in m.run("wasm run traps.nope"), "a missing export")
    check("no module 'nope'" in m.run("wasm run nope"), "an unknown module")

    # A module typed in at run time, assembled here from text. Its start
    # function runs first, and globals are fresh on every run.
    mod = wat2wasm.assemble("""(module
      (import "env" "print" (func $print (param i32 i32)))
      (memory 1) (data (i32.const 0) "pasted!\\n")
      (global $n (mut i32) (i32.const 0))
      (func $init (global.set $n (i32.const 40)))
      (start $init)
      (func (export "main") (call $print (i32.const 0) (i32.const 8)))
      (func (export "add") (param i32 i32) (result i32)
        (global.set $n (i32.add (global.get $n) (i32.const 1)))
        (i32.add (i32.add (local.get 0) (local.get 1)) (global.get $n))))""")
    out = wasm_paste(m, mod)
    check(f"wasm: sent {len(mod)} bytes" in out, "wasm load", out)
    check(m.run("wasm call").startswith("pasted!\n"), "wasm call runs the pasted module")
    for _ in range(2):
        out = m.run("wasm call add 1 -2")
        check("add returned 40 " in out, "start function and fresh globals", out)

    # Modules that are malformed, or use what the runtime lacks, are refused.
    for data, why in ((b"\x7fELF" + bytes(60), "not a WebAssembly module"),
                      (mod[:-5], "runs past"),
                      (wat2wasm.assemble('(module (func (export "main") (result i32) (i32.const 1) (i32.const 2) (i32.add) (i32.add)))'),
                       "value stack underflow"),
                      (bytes.fromhex("0061736d01000000010401600000030201000a0901070043000000000b"), "floating point")):
        wasm_paste(m, data)
        out = m.run("wasm call")
        check("bad module: " in out and why in out and "E_INVAL" in out, f"a bad module should be refused with {why!r}", out)
    out = wasm_paste(m, bytes(40000))
    check("E_NOSPACE" in out and "at most 32768 bytes" in out, "an oversized module", out)

    # The kernel enforces the protocol: chunks only between BEGIN and RUN.
    # (The oversized upload above was refused part way, still loading.)
    # A refused RUN is an error reply, which leaves the state as it was.
    check(raw(m, "call wasm RUN") == ("E_INVAL", "loading"), "RUN of the refused upload")
    check(raw(m, "call wasm BEGIN") == ("ok", "loading"), "BEGIN")
    check(raw(m, "call wasm RUN") == ("E_INVAL", "loading"), "RUN of an empty module")
    m.run("wasm run hello")
    check(raw(m, "call wasm CHUNK") == ("E_PROTOCOL", "loaded"), "CHUNK after RUN, without BEGIN")

    # The trace shows the upload and the run.
    out = m.run("trace wasm run fib 3")
    evs = [(a, v, r.split("  ")[0]) for _, a, v, r in trace_events(out)]
    for e in (("glaze", "call", "wasm BEGIN"), ("glaze", "call", "wasm CHUNK"), ("glaze", "call", "wasm RUN")):
        check(e in evs, f"trace has no {e}", out)

    # Each RUN passes the server a handle, which it lets go of: many runs in
    # a row (more than a task has handle slots) still print.
    for i in range(40):
        out = m.run("wasm run hello")
        check(out.startswith("Hello from WebAssembly"), f"wasm run {i}", out)
    check(ps(m)["wasm"][3] == restarts, "the wasm server restarted")
    st.wasm_state = "loaded"
    test_handles(m, st)
    after = free_kib(m)
    check(after == free, f"free memory {after} KiB after the wasm runs, {free} KiB before")


# ---------------------------------------------------------------------------
# The file system
# ---------------------------------------------------------------------------


def fs_info(m, cmd="fs"):
    """`fs` (or `fs disk`), as {field: value}: segs, free, head, seq,
    checkpoint, since (chunks since it), live, files, bytes, dirs, nodes,
    next_ino, chunks, checkpoints, cleaned, adopted (ramdisk restarts), and
    the mount line."""
    out = m.run(cmd)
    f = {}
    for rx, keys in (
        (r"(\d+) segments, (\d+) free", ["segs", "free"]),
        (r"log:\s+head at block (\d+), chunk (\d+); checkpoint (\d+), (\d+) chunks since; (\d+) blocks live",
         ["head", "seq", "checkpoint", "since", "live"]),
        (r"contents: (\d+) files? \((\d+) bytes\), (\d+) director(?:y|ies); (\d+) of 4096 nodes; next inode (\d+)",
         ["files", "bytes", "dirs", "nodes", "next_ino"]),
        (r"since:\s+(\d+) chunks, (\d+) checkpoints, (\d+) segments cleaned", ["chunks", "checkpoints", "cleaned"]),
    ):
        g = re.search(rx, out)
        check(g, f"fs report has no match for {rx!r}", out)
        f.update(zip(keys, map(int, g.groups())))
    g = re.search(r"(\d+) ramdisk restarts", out)
    f["adopted"] = int(g[1]) if g else 0
    g = re.search(r"mount:\s+(.*)", out)
    f["mount"] = g[1] if g else ""
    return f


def since(m, start, pattern, timeout=15):
    """Wait for `pattern` anywhere after text position `start` (kernel and
    server lines land before or after glaze's prompt); returns the match."""
    rx = re.compile(pattern)
    deadline = time.monotonic() + timeout
    while True:
        f = rx.search(m.text(), start)
        if f:
            return f
        if time.monotonic() > deadline:
            raise TestFailure(f"timed out waiting for {pattern!r}\n" + m.tail())
        time.sleep(0.05)


def fs_crash(m):
    """Crash the fs server; returns how many chunks the new one replayed,
    and its mount line's summary."""
    start = len(m.text())
    out = m.run("fs crash")
    check("fs crash: E_DEAD" in out, "fs crash", out)
    since(m, start, r"kiln: restarted task \d+ 'fs'")
    return since(m, start, r"fs: mounted: replayed (\d+) chunks in \d+ us: (.*)\n")


def test_fs(m, st):
    """Files and directories on the volume the initial ramdisk holds: make,
    write (redirects), append, read, list, stat, remove, and the errors."""
    i = fs_info(m)
    # The programs init starts and hello in /bin, and /etc/init, as the
    # build put them.
    files = [f"build/kx/{p}.kx" for p in INITRD_PROGRAMS] + ["initrd/etc/init"]
    sizes = sum(os.path.getsize(f) for f in files)
    check((i["files"], i["dirs"], i["bytes"], i["next_ino"]) == (len(files), 2, sizes, len(files) + 4)
          and i["mount"].startswith("replayed 0 chunks"),
          f"not the initial ramdisk's volume (which ends with a checkpoint): {i}")
    m.run("mkdir docs")
    m.run("echo hello world > docs/a.txt")
    m.run("echo second line >> docs/a.txt")
    out = m.run("cat docs/a.txt")
    check(out == "hello world\nsecond line\n", "cat shows the wrong contents", out)
    m.run("mkdir docs/sub")
    out = m.run("ls docs")
    check(re.search(r"^\s+24  a\.txt\n\s+dir  sub/\n$", out), "ls lists the wrong entries", out)
    out = m.run("ls")
    check(re.fullmatch(r"\s+dir  bin/\n\s+dir  etc/\n\s+dir  docs/\n", out), "ls / lists the wrong entries", out)
    out = m.run("stat docs/a.txt")
    check(re.fullmatch(r"docs/a\.txt: file, 24 bytes, inode (\d+)\n", out), "stat", out)
    out = m.run("stat docs")
    check(re.fullmatch(rf"docs: directory, 2 entries, inode {len(files) + 4}\n", out), "stat of a directory", out)
    # Every open mints a handle in the fs server's table to pass back; it
    # must let go of its copy (it has 32 slots).
    for _ in range(40):
        check(m.run("stat docs/a.txt").startswith("docs/a.txt: file"), "stat failed after many opens")
    # A file holding no newline still leaves the prompt on its own line.
    m.run("echo -n > docs/empty")
    for cmd, want in (
        ("cat docs/missing", "cat: docs/missing: E_NOENT"),
        ("cat docs", "cat: docs: E_INVAL"),
        ("mkdir docs/a.txt", "mkdir: docs/a.txt: E_EXIST"),
        ("rm docs", "rm: docs: E_NOTEMPTY"),
        ("rm docs/nothing", "rm: docs/nothing: E_NOENT"),
        ("ls docs/a.txt/x", "ls: docs/a.txt/x: E_NOENT"),
        ("echo x > docs/a.txt/x", ">: docs/a.txt/x: E_NOENT"),
    ):
        out = m.run(cmd)
        check(out == want + "\n", f"{cmd!r} printed {out!r}, expected {want!r}")
    m.run("rm docs/empty")
    m.run("rm docs/sub")
    out = m.run("ls docs")
    check(re.fullmatch(r"\s+24  a\.txt\n", out), "rm left entries behind", out)
    i = fs_info(m)
    check((i["files"], i["dirs"], i["bytes"]) == (len(files) + 1, 3, 24 + sizes), f"volume contents {i}")
    check(i["chunks"] > 0 and i["since"] > 0, f"nothing logged: {i}")


def test_fs_redirect_pipelines(m, st):
    """A file takes any output: a pipeline's last stage writes to it, and
    cat feeds a pipeline from one."""
    m.run("echo quiet words | upper | rev > docs/loud")
    out = m.run("cat docs/loud")
    check(out == "SDROW TEIUQ\n", "the pipeline didn't end in the file", out)
    out = m.run("cat docs/a.txt | grep second | upper")
    check(out == "SECOND LINE\n", "cat didn't feed the pipeline", out)
    out = m.run("cat docs/a.txt | wc > docs/count")
    out = m.run("cat docs/count")
    check(re.fullmatch(r"\s+2\s+4\s+24\n", out), "wc's counts (lines, words, bytes) didn't reach the file", out)
    # The wasm server writes a module's output through the copy of glaze's
    # output it is passed: here a file, so the copy needs the fs WRITE right.
    m.run("wasm run hello > docs/w")
    m.run("wasm run hello | upper >> docs/w")
    out = m.run("cat docs/w")
    check(out == "Hello from WebAssembly, sandboxed in kiln's wasm server!\n"
          "HELLO FROM WEBASSEMBLY, SANDBOXED IN KILN'S WASM SERVER!\n", "wasm output into a file", out)
    m.run("rm docs/w")
    m.run("cat docs/loud > docs/copy")
    check(m.run("cat docs/copy") == "SDROW TEIUQ\n", "cat > copy")
    m.run("rm docs/copy")
    m.run("rm docs/count")


def test_fs_confinement(m, st):
    """A directory handle reaches only what is below it, and a copy without
    WRITE (made with dup) is read-only, and so is everything opened through
    it: the kernel refuses the writes."""
    for cmd in ("cat ../a.txt", "cat docs/../docs/a.txt", "ls docs/.", "cat docs//a.txt"):
        out = m.run(cmd)
        check(out.endswith(": E_INVAL\n"), f"{cmd!r} wasn't refused", out)
    m.run("cd docs")
    check(m.run("pwd").startswith("/docs (handle "), "pwd")
    check(m.run("cat a.txt") == "hello world\nsecond line\n", "cat relative to cd")
    out = m.run("cat ../a.txt")
    check(out == "cat: ../a.txt: E_INVAL\n", "no way up from a directory handle", out)
    m.run("cd /")
    out = m.run("dup fs call grant")
    f = re.fullmatch(r"dup: new handle in slot (\d+)\n", out)
    check(f, "dup", out)
    ro = int(f[1])
    m.run(f"cd +{ro}")
    check(m.run("cat docs/a.txt") == "hello world\nsecond line\n", "a read-only handle reads")
    for cmd, err in (("echo x > docs/b", ">: docs/b"), ("mkdir new", "mkdir: new"), ("rm docs/a.txt", "rm: docs/a.txt")):
        out = m.run(cmd)
        check(out == err + ": E_PERM\n", f"{cmd!r} through a read-only handle wasn't refused", out)
    m.run("cd docs")  # opened through the read-only handle: read-only too
    out = m.run("echo y >> a.txt")
    check(out == ">: a.txt: E_PERM\n", "a handle opened through a read-only one could write", out)
    out = m.run("call fs APPEND")
    check("E_INVAL" in out, "APPEND to a directory", out)
    m.run("cd /")
    m.run(f"close {ro}")
    check(m.run("cat docs/a.txt") == "hello world\nsecond line\n", "nothing was written")


def test_fs_restart(m, st):
    """The fs server dies; the restarted one mounts the volume on the
    ramdisk again, rolling forward the chunks since the checkpoint, and
    handles from before (glaze's current directory, opened by the old
    instance) still work: their badges are inode numbers."""
    before = fs_info(m)
    m.run("cd docs")
    f = fs_crash(m)
    check(int(f[1]) == before["since"], f"replayed {f[1]} chunks, {before['since']} were written since the checkpoint")
    want = f"{before['files']} files, {before['dirs']} directories, {before['bytes']} bytes"
    check(f[2] == want, f"after the restart: {f[2]}, expected {want}")
    check(m.run("cat a.txt") == "hello world\nsecond line\n", "the old cwd handle stopped working")
    m.run("echo after restart >> a.txt")
    m.run("cd /")
    check(m.run("cat docs/a.txt").endswith("after restart\n"), "writing after the restart")
    after = fs_info(m)
    check(after["mount"].startswith(f"replayed {before['since']} chunks"), f"mount line {after['mount']!r}")
    check(after["next_ino"] == before["next_ino"], f"next inode {after['next_ino']} != {before['next_ino']}")


def test_fs_cleaning(m, st):
    """Overwriting a file thousands of times goes round the 4 MiB ramdisk
    many times: checkpoints free the segments it leaves dead, the file stays
    right, and a restart rolls forward only what came after the last
    checkpoint. Files far past the old limits (64 KiB a file, 1 MiB in all)
    go in 256 KiB calls. Deleting every other small file leaves segments
    half live, which `fs compact` cleans."""
    before = fs_info(m)
    out = m.run("fs churn docs/churn 9000", 60)
    f = re.fullmatch(r"fs churn: 9000 writes in (\d+) ms\n", out)
    check(f, "churn", out)
    st.info.append(f"fs: 9000 overwrites (with the log on the ramdisk) in {f[1]} ms")
    out = m.run("cat docs/churn")
    check(out.startswith("pass     9000 of     9000....") and len(out) == 193, "the last write isn't what's there", out)
    i = fs_info(m)
    check(i["checkpoints"] >= before["checkpoints"] + 5 and i["since"] < 9000, f"no checkpoints: {i}")
    f = fs_crash(m)
    check(int(f[1]) == i["since"], f"replayed {f[1]}, {i['since']} were written since the checkpoint")
    check(m.run("cat docs/churn").startswith("pass     9000 of     9000"), "after the restart")
    m.run("rm docs/churn")
    out = m.run("fs fill docs/big 1000", 60)
    f = re.fullmatch(r"fs fill: 1000 KiB written in (\d+) ms, read back in (\d+) ms: ok\n", out)
    check(f, "a 1 MB file on the ramdisk", out)
    st.info.append(f"fs: a 1000 KiB file written in {f[1]} ms, read back in {f[2]} ms")
    out = m.run("cp docs/big docs/big2")
    check(out == "cp: 1024000 bytes\n", "cp of a big file", out)
    i = fs_info(m)
    check(i["bytes"] > 2_000_000, f"over 2 MB in files: {i}")
    f = fs_crash(m)
    check(m.run("stat docs/big2").startswith("docs/big2: file, 1024000 bytes"), "the copy after a restart")
    m.run("rm docs/big2")
    m.run("rm docs/big")
    # Output into a volume that fills up: the write that doesn't fit is
    # reported, through cat's own writes and through print!.
    out = m.run("fs fill docs/big 1500", 60)
    check(out.startswith("fs fill: 1500 KiB written"), "a 1500 KiB file", out)
    out = m.run("cat docs/big > docs/big2", 60)
    check(out == ">: docs/big2: E_FULL\n", "cat into a full volume", out)
    f = re.match(r"docs/big2: file, (\d+) bytes", m.run("stat docs/big2"))
    check(f and 0 < int(f[1]) < 1536000, "the copy was made, then filled the volume")
    # A small append rewrites one block, and the cleaner can often make
    # room for that even after cat's large writes were refused; refill
    # whatever room it found with cat until ls's write is refused too.
    for _ in range(10):
        out = m.run("cat docs/big >> docs/big2", 60)
        check(out == ">: docs/big2: E_FULL\n", "cat refilling a full volume", out)
        out = m.run("ls docs >> docs/big2")
        if out:
            break
    check(out == ">: docs/big2: E_FULL\n", "ls into a full volume", out)
    m.run("rm docs/big2")
    m.run("rm docs/big")
    for n in range(48):
        m.run(f"echo small file {n} > docs/s{n}")
    for n in range(0, 48, 2):
        m.run(f"rm docs/s{n}")
    out = m.run("fs compact")
    f = re.fullmatch(r"fs compact: cleaned (\d+) segments; (\d+) of 31 free\n", out)
    check(f and int(f[1]) >= 1, "fs compact cleaned nothing", out)
    after = fs_info(m)
    check(after["cleaned"] >= int(f[1]), f"cleaned count {after}")
    check(m.run("cat docs/a.txt").endswith("after restart\n"), "cleaning lost data")
    check(m.run("cat docs/s47") == "small file 47\n", "cleaning lost a small file")
    f = fs_crash(m)
    check(m.run("cat docs/s45") == "small file 45\n", "after cleaning and a restart")
    for n in range(1, 48, 2):
        m.run(f"rm docs/s{n}")
    # The memory a big read or write goes through: it must be there, be
    # writable to be read into, and hold what is asked. Through a handle to
    # a file longer than the memory, so only the range check can refuse.
    m.run("fs fill docs/r 20")
    out = m.run("call fs OPEN =0 docs/r")
    f = re.search(r"reply handle in slot (\d+)\n", out)
    check(f, "OPEN gave no handle", out)
    fh = int(f[1])
    rw = int(re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", m.run("shm new 4"))[1])
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    for args, want in (("", "E_BADHANDLE"), (f" +{ro}", "E_PERM"), (f" +{rw}", "E_INVAL")):
        out = m.run(f"call {fh} READ_MEM =0 =16385 =0{args}")
        check(f"READ_MEM (13): {want}" in out, f"READ_MEM{args}: expected {want}", out)
    # The fs server closes what it is passed: more calls than it has slots.
    for i in range(50):
        out = m.run(f"call {fh} READ_MEM ={i * 64} =16384 =0 +{rw}")
        check("READ_MEM (13): ok" in out and "reply args[0] = 16384" in out, f"READ_MEM {i} of 50", out)
    m.run(f"close {ro}")
    m.run(f"close {fh}")
    m.run("shm free")
    m.run("rm docs/r")


def test_fs_ramdisk(m, st):
    """glaze may read the ramdisk but not write it or take its storage (the
    kernel checks the right). When the ramdisk dies, the fs server, which
    holds its storage, gives it to the new one: nothing is lost, and a
    later fs restart finds it all."""
    out = m.run("call block WRITE =0")
    check("E_PERM" in out, "glaze wrote the ramdisk", out)
    for label in ("STORAGE", "ADOPT"):
        out = m.run(f"call block {label}")
        check("E_PERM" in out, f"glaze could {label} the ramdisk's storage", out)
    out = m.run("call block READ =0")
    check("call block READ (2): ok" in out, "glaze can't read the ramdisk", out)
    start = len(m.text())
    m.run("call block CRASH")
    since(m, start, r"kiln: restarted task \d+ 'ramdisk'")
    out = m.run("ls docs")
    since(m, start, r"fs: the ramdisk restarted; gave it back its storage \(4096 KiB, nothing lost\)")
    check("a.txt" in out and "loud" in out, "ls after the ramdisk restart", out)
    i = fs_info(m)
    check(i["adopted"] == 1, f"ramdisk restarts {i}")
    f = fs_crash(m)
    want = f"{i['files']} files, {i['dirs']} directories, {i['bytes']} bytes"
    check(f[2] == want, f"after both restarts: {f[2]}, expected {want}")
    check(m.run("cat docs/loud") == "SDROW TEIUQ\n", "the volume didn't survive both restarts")


def test_fs_trace(m, st):
    """Tracing shows a file write: glaze's calls to the fs server, and none
    from it to the ramdisk, whose storage it writes as memory."""
    out = m.run("trace echo hi > docs/t")
    check(re.search(r"glaze\s+call\s+fs OPEN_RW", out) and re.search(r"glaze\s+call\s+fs APPEND", out)
          and not re.search(r"fs\s+call\s+ramdisk", out), "trace of a file write", out)
    m.run("rm docs/t")


def test_poweroff(m, st):
    """`poweroff` goes through the ACPI server (the firmware's \\_S5), not
    the kernel's QEMU-only fallback."""
    m.type("poweroff\r")
    status = m.wait_exit(15)
    check("poweroff failed" not in m.text(), "glaze printed 'poweroff failed'")
    check("acpi: powering off" in m.text(), "the ACPI server didn't power off", m.tail())
    check("kiln: powering off" not in m.text(), "the kernel's fallback powered off, not the ACPI server", m.tail())
    check(status != PANIC_EXIT, "kernel panicked during poweroff\n" + m.tail())
    check(status == 0, f"QEMU exited with status {status}, expected 0\n" + m.tail())


# ---------------------------------------------------------------------------
# The framebuffer: a model of the console's terminal, and screenshots
# ---------------------------------------------------------------------------

FONT_RS = os.path.join(os.path.dirname(__file__), "..", "user", "drivers", "console", "src", "font.rs")
CW, CH = 8, 16
SCREEN_BG = (0x10, 0x18, 0x20)


def load_font():
    """The console's glyphs, parsed from user/drivers/console/src/font.rs: {char code: 16 rows}."""
    rows = re.findall(r"\[((?:0x[0-9a-f]{2}, ){15}0x[0-9a-f]{2})\]", open(FONT_RS).read())
    return {0x20 + i: [int(b, 16) for b in r.split(", ")] for i, r in enumerate(rows)}


def model_terminal(stream, cols, rows):
    """What the console's terminal shows after `stream`: (cells, cursor).
    Mirrors Term::put in user/drivers/console/src/main.rs, minus colours."""
    cells = [[" "] * cols for _ in range(rows)]
    cx = cy = 0
    esc = None

    def newline():
        nonlocal cx, cy
        cx, cy = 0, cy + 1
        if cy == rows:
            cells.pop(0)
            cells.append([" "] * cols)
            cy = rows - 1

    def put(c):
        nonlocal cx, cy, esc
        if esc == "esc":
            esc = "csi" if c == "[" else None
            return
        if esc == "csi":
            if c.isdigit() or c == ";":
                return
            if c == "J":
                for row in cells:
                    row[:] = [" "] * cols
                cx = cy = 0
            elif c == "H":
                cx = cy = 0
            esc = None
            return
        if c == "\x1b":
            esc = "esc"
        elif c == "\n":
            newline()
        elif c == "\r":
            cx = 0
        elif c == "\x08":
            cx = max(cx - 1, 0)
        elif c == "\t":
            for _ in range(4 - cx % 4):
                put(" ")
        else:
            cells[cy][cx] = c
            cx += 1
            if cx == cols:
                newline()

    for c in stream:
        put(c)
    return cells, (min(cx, cols - 1), cy)


def hmp(path, cmd):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    s.settimeout(5)
    out = b""
    try:
        while not out.endswith(b"(qemu) "):
            out += s.recv(65536)
        s.sendall(cmd.encode() + b"\n")
        out = b""
        while not out.endswith(b"(qemu) "):
            out += s.recv(65536)
    finally:
        s.close()
    return out.decode(errors="replace")


def screendump(monitor, path):
    """The screen as (width, height, rgb bytes), from QEMU's monitor at the
    socket path `monitor`."""
    if os.path.exists(path):
        os.remove(path)
    hmp(monitor, f"screendump {os.path.abspath(path)}")
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    check(m, f"{path} is not a binary PPM")
    w, h = int(m[1]), int(m[2])
    return w, h, data[m.end():]


def read_screen(w, h, rgb):
    """Read the text off a screenshot: each 8x16 cell is matched against the
    console font (ink is any pixel that isn't the background). Returns the
    rows as strings ('?' for a cell that matches no glyph, such as the
    cursor) and, per row, each cell's ink colour (None for a blank cell)."""
    font = {tuple(rows): chr(c) for c, rows in load_font().items()}
    bg = bytes(SCREEN_BG)
    lines, colors = [], []
    for y in range(h // CH):
        line, cols = [], []
        for x in range(w // CW):
            bits, ink = [], None
            for r in range(CH):
                off = ((y * CH + r) * w + x * CW) * 3
                b = 0
                for i in range(CW):
                    px = rgb[off + 3 * i : off + 3 * i + 3]
                    if px != bg:
                        b |= 0x80 >> i
                        ink = ink or px
                bits.append(b)
            line.append(font.get(tuple(bits), "?"))
            cols.append(ink)
        lines.append("".join(line))
        colors.append(cols)
    return lines, colors


def check_screen(m, st, what):
    """Compare every pixel of the text area with the model of the terminal:
    ink (anything but the background) where a glyph or the cursor has a set
    bit, background elsewhere."""
    time.sleep(0.5)  # the console writes to serial before it draws
    w, h, rgb = screendump(st.monitor, "build/test-screen.ppm")
    cols, rows = w // CW, h // CH
    stream = m.raw[m.raw.rindex("\x1b[2J\x1b[H"):]
    cells, (curx, cury) = model_terminal(stream, cols, rows)
    font = load_font()
    bg = bytes(SCREEN_BG)
    bad = []
    for y in range(rows):
        for x in range(cols):
            glyph = font.get(ord(cells[y][x]), [0] * 16)
            for r in range(CH):
                bits = 0xFF if (x, y) == (curx, cury) and r >= CH - 2 else glyph[r]
                off = ((y * CH + r) * w + x * CW) * 3
                for i in range(CW):
                    ink = rgb[off + 3 * i : off + 3 * i + 3] != bg
                    if ink != bool(bits & (0x80 >> i)):
                        bad.append((x, y, cells[y][x]))
                        break
                else:
                    continue
                break
    check(not bad, f"{what}: {len(bad)} cells differ from the model, e.g. "
          + ", ".join(f"({x},{y}) {c!r}" for x, y, c in bad[:8]))
    return cells


def test_screen(m, st):
    """The framebuffer shows what the terminal model says, after a clear,
    after scrolling (only changed cells are redrawn), and with the cursor."""
    m.run("clear")
    cells = check_screen(m, st, "after clear")
    check("".join(cells[0]).startswith("kiln> "), "the prompt is not on the first row after clear")
    for i in range(60):  # 3 lines each: more than a 50-row screen
        m.run(f"echo screen-line-{i:02} the quick brown fox jumps over the lazy dog")
    cells = check_screen(m, st, "after scrolling")
    text = ["".join(r).rstrip() for r in cells]
    check(any("screen-line-59" in t for t in text), "the last line is not on screen")
    check(not any("screen-line-00 " in t for t in text), "the screen did not scroll")


TESTS = [
    test_boot,
    test_boot_log_on_screen,
    test_echo,
    test_unknown_command,
    test_ctrl_c_cancels_line,
    test_help,
    test_screen,
    test_ps,
    test_load_bases,
    test_handles,
    test_stats,
    test_ping_ipc,
    test_syscall_preserves_registers,
    test_fpu,
    test_heap,
    test_ipc_timeouts,
    test_protocols,
    test_handle_passing,
    test_sleep,
    test_tickless,
    test_crash_restarts_glaze,
    test_exit_restarts_glaze,
    test_nx_stack,
    test_wx_text,
    test_nx_rodata,
    test_nx_data,
    test_int80_is_gone,
    test_ipc_after_restarts,
    test_no_leak_across_restarts,
    test_ping_restart,
    test_replay,
    test_trace,
    test_pipelines,
    test_wasm,
    test_fs,
    test_fs_redirect_pipelines,
    test_fs_confinement,
    test_fs_restart,
    test_fs_cleaning,
    test_fs_ramdisk,
    test_fs_trace,
    test_spawn,
    test_spawn_confined,
    test_handle_names,
    test_shm,
    test_shm_surfaces,
    test_spawn_bad_images,
    test_jobs,
    test_restartable,
    test_task_slots,
    test_services,
    test_endpoint_reuse,
    test_restart_handles,
    test_names_restart,
    test_pci,
    test_edu,
    test_edu_restart,
    test_rng,
    test_rng_clients,
    test_rng_restart,
    test_time,
    test_time_restart,
    test_nvme,
    test_nvme_read,
    test_nvme_sum,
    test_nvme_restart,
    test_vblk,
    test_vblk_read,
    test_vblk_sum,
    test_vblk_restart,
    test_disk_fs,
    test_disk_fs_restart,
    test_disks_unchanged,
    test_usb,
    test_usb_keyboard,
    test_usb_poke,
    test_acpi,
    test_acpi_sci,
    test_acpi_check,
    test_acpi_power_right,
    test_usb_long_line,
    test_console_input_right,
    test_kernel_log_off_screen,  # restarts glaze: after the restart-counting tests
    test_poweroff,
]


class State:
    def __init__(self, boot_timeout, esp):
        self.boot_timeout = boot_timeout
        self.esp = esp
        self.info = []


# QEMU's xHCI with plain MSI (the kernel doesn't do MSI-X yet; with
# msix=off QEMU drops MSI too unless asked for it).
# QEMU's xHCI offers MSI-X only (its default): the kernel binds entry 0.
XHCI = "qemu-xhci,id=xhci,msi=off,msix=on"


def qemu_command(qemu, accel, cpu, memory, ovmf_code, ovmf_vars, esp, monitor=None,
                 serial=True, debug_exit=True, xhci=XHCI, usb_keyboard=False, acpi_table=None, nvme=None,
                 virtio_rng=True, vblk=None):
    """`monitor`: a Unix socket path for the HMP monitor (screendump), or None.
    `serial=False` gives the machine no COM1 at all, like most laptops.
    `debug_exit=False` leaves out the exit device, so a kernel panic halts
    instead of ending QEMU (to look at the screen afterwards)."""
    mon = f"unix:{monitor},server,nowait" if monitor else "none"
    return [
        qemu,
        "-machine", "q35", "-accel", accel, "-cpu", cpu, "-m", memory, "-net", "none",
        # One CPU, room to hot-add two more (an ACPI GPE: see test_acpi_sci).
        "-smp", "1,maxcpus=3",
        "-drive", f"if=pflash,format=raw,readonly=on,file={ovmf_code}",
        "-drive", f"if=pflash,format=raw,file={ovmf_vars}",
        "-drive", f"format=raw,file=fat:rw:{esp}",
        "-display", "none", "-monitor", mon, "-serial", "stdio" if serial else "none",
        *(["-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"] if debug_exit else []),
        # PCI devices for the drivers: edu (MSI and DMA, for the edu driver's
        # self-test) and an xHCI controller (USB, for the laptop's keyboard).
        "-device", "edu", "-device", xhci,
        # A virtio entropy device (modern only) for the rng driver.
        *(["-device", "virtio-rng-pci,disable-legacy=on,addr=08.0"] if virtio_rng else []),
        # A USB keyboard takes QEMU's key events (sendkey) from the PS/2 one.
        # `usb_keyboard` may also be the device's own option string.
        *(["-device", usb_keyboard if isinstance(usb_keyboard, str) else "usb-kbd,bus=xhci.0"] if usb_keyboard else []),
        # An NVMe disk (an image file) for the NVMe driver.
        *(["-drive", f"if=none,id=nvme0,format=raw,file={nvme}", "-device", "nvme,serial=kiln-test,drive=nvme0"] if nvme else []),
        # A virtio disk (an image file) for the virtio block driver.
        *(["-drive", f"if=none,id=vblk0,format=raw,file={vblk}",
           "-device", "virtio-blk-pci,disable-legacy=on,drive=vblk0,serial=kiln-vblk,addr=09.0"] if vblk else []),
        # An extra SSDT (a battery, AC adapter and lid for the ACPI server).
        *(["-acpitable", f"file={acpi_table}"] if acpi_table else []),
        "-no-reboot",  # a triple fault ends the run instead of rebooting forever
    ]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--qemu", default="qemu-system-x86_64")
    ap.add_argument("--ovmf-code", required=True)
    ap.add_argument("--ovmf-vars", required=True, help="writable copy of the OVMF variable store")
    ap.add_argument("--esp", default="build/esp")
    ap.add_argument("--accel", default="tcg", help="e.g. kvm,kernel-irqchip=split")
    ap.add_argument("--cpu", default="qemu64,+smep,+smap")
    ap.add_argument("--memory", default="256M")
    ap.add_argument("--log", default="build/test-serial.log")
    ap.add_argument("--boot-timeout", type=float, default=60)
    ap.add_argument("-k", metavar="SUBSTR", help="stop after the last test whose name contains SUBSTR")
    args = ap.parse_args()

    tests = TESTS
    if args.k:
        last = max((i for i, t in enumerate(TESTS) if args.k in t.__name__), default=None)
        if last is None:
            sys.exit(f"no test matches {args.k!r}")
        tests = TESTS[: last + 1]  # tests depend on the ones before them

    monitor = os.path.abspath("build/test-monitor.sock")
    if os.path.exists(monitor):
        os.remove(monitor)
    cmd = qemu_command(args.qemu, args.accel, args.cpu, args.memory, args.ovmf_code, args.ovmf_vars, args.esp, monitor,
                       usb_keyboard=True, acpi_table=test_devices_aml(), nvme=nvme_image(),
                       vblk=nvme_image("build/test-vblk.img"))
    st = State(args.boot_timeout, args.esp)
    st.nvme = os.path.abspath("build/test-nvme.img")
    st.nvme_hash = file_hash(st.nvme)
    st.vblk = os.path.abspath("build/test-vblk.img")
    st.vblk_hash = outside_kiln_hash(st.vblk)
    st.monitor = monitor
    m = Machine(cmd, args.log)
    passed = 0
    t0 = time.monotonic()
    try:
        for test in tests:
            name = test.__name__.removeprefix("test_")
            start = time.monotonic()
            try:
                test(m, st)
            except TestFailure as e:
                print(f"FAIL  {name}\n  {e}")
                break
            passed += 1
            print(f"ok    {name} ({time.monotonic() - start:.1f} s)")
    finally:
        m.close()

    for line in st.info:
        print(f"      {line}")
    print(f"\n{passed}/{len(tests)} passed in {time.monotonic() - t0:.1f} s (serial log: {args.log})")
    sys.exit(0 if passed == len(tests) else 1)


if __name__ == "__main__":
    main()
