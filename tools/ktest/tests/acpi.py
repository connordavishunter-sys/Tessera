"""The ACPI server: the test SSDT's devices, the SCI, and power rights."""

import os
import re
import subprocess
import time

from ktest.check import check
from ktest.qemu import hmp
from ktest.shell import new_handle, raw


def devices_aml():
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
