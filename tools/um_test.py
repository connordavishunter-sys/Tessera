#!/usr/bin/env python3
"""Drive kiln in user mode (a Linux process, arch/um) through glaze.

The same tests as tools/qemu_test.py where they apply: everything but the
hardware (the boot log of a PC, PCI, USB, NVMe, ACPI, the framebuffer and
QEMU's monitor). The kernel runs with its stdin and stdout on a pipe,
which its emulated COM1 reads and writes, as QEMU's serial port does.

Run by `make um-test`; TEST_ARGS="-k name" stops after that test.
"""

import argparse
import re
import sys
import time

from ktest import runner
from ktest.check import TestFailure, check
from ktest.session import PROMPT, Machine
from ktest.shell import ps
from ktest.tests import BY_NAME, SUITE
from ktest.tests.glaze import check_task_layout

# The user-mode boot programs: the PC's drivers aren't started.
UM_PROGRAMS = ("console", "ramdisk", "fs", "names", "init", "input", "display")


def test_um_boot(m, st):
    m.expect(r"kiln: microkernel booting", timeout=st.boot_timeout)
    m.expect(rf"kiln: kernel image at 0x[0-9a-f]+ \(phys 0x0, 0 KiB\), {len(UM_PROGRAMS) + 1} boot modules")
    m.expect(r"kiln: ACPI: no tables")
    m.expect(r"kiln: user mode: a Linux process \(pid \d+\), 256 MiB of memory in a memfd")
    m.expect(r"kiln: tickless: CLOCK_MONOTONIC, timer through poll")
    m.expect(r"kiln: PCI: 0 functions\n")
    m.expect(r"kiln: \d+ kernel stacks of \d+ KiB, each above an unmapped guard page")
    f = m.expect(r"kiln: started tasks [\d, -]+ 'console' at 0x([0-9a-f]+)\s")
    st.boot_bases = {"console": int(f[1], 16)}
    m.expect(r"kiln: starting scheduler")
    for task in ("ping", "time", "glaze"):
        f = m.expect(rf"kiln: task \d+ 'init' spawned task \d+ '{task}' \(\d+ pages\) at 0x([0-9a-f]+)\s")
        st.boot_bases[task] = int(f[1], 16)
    m.expect(r"Type 'help' for a list of commands\.")
    m.expect(re.escape(PROMPT))


def test_um_ps(m, st):
    """The boot tasks of user mode (no drivers for devices) and init's."""
    rows = ps(m)
    check_task_layout(m, rows)
    expect = {
        "idle": "ready", "console": "recv-blocked", "ramdisk": "recv-blocked", "fs": "recv-blocked",
        "names": "recv-blocked", "init": "reply-blocked", "ping": "recv-blocked", "upper": "recv-blocked",
        "wc": "recv-blocked", "wasm": "recv-blocked", "shout": "recv-blocked", "time": "recv-blocked",
        "glaze": "running", "input": "recv-blocked", "display": "recv-blocked",
    }
    for name, state in expect.items():
        check(name in rows, f"ps has no '{name}' row: {rows}")
        check(rows[name][1] == state, f"ps '{name}' is {rows[name][1]}, expected {state}")
        check(rows[name][3] == 0, f"'{name}' already restarted {rows[name][3]} times")
    for name in ("edu", "xhci", "acpi", "nvme", "diskfs", "rng", "vblk", "net"):
        check(name not in rows, f"'{name}' runs in user mode, which has no devices for it")
    st.glaze_pages = rows["glaze"][2]


def test_um_poweroff(m, st):
    m.type("poweroff\n")
    m.expect(r"kiln: powering off \(the process exits\)")
    status = m.wait_exit(10)
    check(status == 0, f"the process didn't exit with 0 (status {status})")


# The QEMU suite's tests that don't need a PC's devices, in its order (they
# build on each other).
SHARED = [
    "echo", "unknown_command", "ctrl_c_cancels_line", "help",
    "um_ps", "load_bases", "handles", "stats", "ping_ipc",
    "syscall_preserves_registers", "heap", "ipc_timeouts", "protocols", "handle_passing", "sleep", "tickless",
    "crash_restarts_glaze", "exit_restarts_glaze", "nx_stack", "wx_text", "nx_rodata", "nx_data",
    "int80_is_gone", "ipc_after_restarts", "no_leak_across_restarts", "ping_restart", "replay", "trace",
    "pipelines", "wasm", "fs", "fs_redirect_pipelines", "fs_confinement", "fs_rename_and_times", "fs_restart", "fs_cleaning",
    "fs_ramdisk", "fs_trace", "spawn", "spawn_confined", "handle_names", "shm", "shm_surfaces", "spawn_bad_images", "jobs", "events", "restartable",
    "task_handles_passed", "restart_backoff", "task_slots", "threads", "thread_ends", "services", "endpoint_reuse", "restart_handles", "names_restart", "time", "time_restart",
]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--kernel", default="kernel/target/x86_64-unknown-linux-gnu/release/kiln")
    ap.add_argument("--boot", default="build/um")
    ap.add_argument("--log", default="build/um-test.log")
    ap.add_argument("--boot-timeout", type=float, default=30)
    ap.add_argument("-k", metavar="SUBSTR", help="stop after the last test whose name contains SUBSTR")
    ap.add_argument("--all", action="store_true", help="run every test of the QEMU suite, going on after failures")
    args = ap.parse_args()

    UM_TESTS = {"um_ps": test_um_ps, "ps": test_um_ps}
    names = [n for n, _ in runner.named(SUITE)] if args.all else SHARED
    tests = runner.named([test_um_boot]) + [(n, UM_TESTS.get(n) or BY_NAME[n]) for n in names if n not in ("boot", "poweroff")]
    tests = runner.up_to(tests + runner.named([test_um_poweroff]), args.k)

    st = runner.State(args.boot_timeout, args.boot)
    m = Machine([args.kernel, "--boot", args.boot], args.log)
    t0 = time.monotonic()
    try:
        passed, failed = runner.run(tests, lambda name, test: test(m, st), keep_going=args.all,
                                    catch=(TestFailure, AttributeError, KeyError, OSError))
    finally:
        m.close()
    status = runner.report(passed, len(tests), t0, f"log: {args.log}", st.info)
    if args.all and failed:
        print("failed: " + " ".join(failed))
    sys.exit(status)

if __name__ == "__main__":
    main()
