#!/usr/bin/env python3
"""Boot kiln in QEMU and drive the glaze shell over the serial port.

Run it through `make test`, which builds the image and passes the QEMU and
OVMF paths. The whole suite shares one boot (booting is the slow part), so
the tests run in order and later ones may rely on earlier ones; the run stops
at the first failure. The tests are in tools/ktest/tests/, a module per
area; ktest/tests/__init__.py has their order.

QEMU runs headless with COM1 on our stdin/stdout and an `isa-debug-exit`
device, so a kernel panic ends the run right away (exit status 33) instead of
hanging until a timeout. Everything QEMU prints goes to the log file.

Exit status: 0 if every test passed, 1 otherwise.
"""

import argparse
import os
import sys
import time

from ktest import runner
from ktest.images import file_hash, nvme_image, outside_kiln_hash
from ktest.qemu import qemu_command
from ktest.session import Machine
from ktest.tests import SUITE
from ktest.tests.acpi import devices_aml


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

    tests = runner.up_to(runner.named(SUITE), args.k)
    monitor = os.path.abspath("build/test-monitor.sock")
    qmp = os.path.abspath("build/test-qmp.sock")
    for sock in (monitor, qmp):
        if os.path.exists(sock):
            os.remove(sock)
    cmd = qemu_command(args.qemu, args.accel, args.cpu, args.memory, args.ovmf_code, args.ovmf_vars, args.esp, monitor,
                       usb_keyboard=True, usb_pointers=True, acpi_table=devices_aml(), nvme=nvme_image(),
                       vblk=nvme_image("build/test-vblk.img"), qmp=qmp)
    st = runner.State(args.boot_timeout, args.esp)
    st.nvme = os.path.abspath("build/test-nvme.img")
    st.nvme_hash = file_hash(st.nvme)
    st.vblk = os.path.abspath("build/test-vblk.img")
    st.vblk_hash = outside_kiln_hash(st.vblk)
    st.monitor = monitor
    st.qmp = qmp
    m = Machine(cmd, args.log)
    t0 = time.monotonic()
    try:
        passed, _ = runner.run(tests, lambda name, test: test(m, st))
    finally:
        m.close()
    sys.exit(runner.report(passed, len(tests), t0, f"serial log: {args.log}", st.info))


if __name__ == "__main__":
    main()
