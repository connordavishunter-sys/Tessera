"""Boot: the kernel's log to glaze's prompt, the log on screen, and power-off."""

import os
import re
import time

from ktest.check import check
from ktest.kiln import BOOT_MODULES, BOOT_PROGRAMS, INITRD_DIRS, INITRD_FILES
from ktest.qemu import screendump
from ktest.screen import read_screen
from ktest.session import PANIC_EXIT, PROMPT
from ktest.shell import wait_for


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
    m.expect(r"kiln: PCI 00:0a\.0 1af4:1041 Red Hat Ethernet controller, MSI-X\n")
    m.expect(r"kiln: PCI 00:1f\.2 8086:2922 Intel SATA controller \(AHCI\), MSI\n")
    m.expect(r"kiln: PCI: 11 functions\n")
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
    wait_for(m, r"usb: ready, 1 controller, 1 keyboard, 2 pointers\n", 20)
    wait_for(m, r"nvme: ready: QEMU NVMe Ctrl, 64\.0 MiB, GPT with 4 partitions, largest free space 9\.9 MiB, kiln data on p4\n", 20)
    wait_for(m, r"vblk: ready: virtio disk kiln-vblk, 64\.0 MiB, GPT with 4 partitions, largest free space 9\.9 MiB, kiln data on p4\n", 20)
    # The network server got its address from QEMU's DHCP server.
    wait_for(m, r"net: 10\.0\.2\.15/24 from DHCP, router 10\.0\.2\.2\n", 20)
    wait_for(m, r"acpi: ready: DSDT and 1 SSDTs in \d+ ms, \d+ KiB, SCI on IRQ 9, 0 warnings\n", 20)
    # The ramdisk starts with the initial ramdisk image, which the fs
    # server mounts; init starts the service /etc/init lists.
    wait_for(m, rf"fs: mounted: replayed 0 chunks in \d+ us: {INITRD_FILES} files, {INITRD_DIRS} directories, \d+ bytes\n", 20)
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
    order = [row("kiln: I/O APIC 0 at "), row("kiln: PCI: "), row("kiln: starting scheduler"),
             row("kiln - a tiny x86_64 microkernel"), row("kiln> ")]
    check(order == sorted(order), f"boot log and banner out of order on screen: rows {order}")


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
