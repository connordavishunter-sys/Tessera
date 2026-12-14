#!/usr/bin/env python3
"""Drive kiln in user mode (a Linux process, arch/um) through glaze.

The same tests as tools/qemu_test.py where they apply: everything but the
hardware (the boot log of a PC, PCI, USB, NVMe, ACPI, the framebuffer and
QEMU's monitor). The kernel runs with its stdin and stdout on a pipe,
which its emulated COM1 reads and writes, as QEMU's serial port does.

Run by `make um-test`; TEST_ARGS="-k name" stops after that test.
"""

import argparse
import os
import re
import sys
import time

import qemu_test as q
from qemu_test import PROMPT, TestFailure, check

# The user-mode boot programs: the PC's drivers aren't started.
UM_PROGRAMS = ("console", "ramdisk", "fs", "names", "init")


def test_um_boot(m, st):
    m.expect(r"kiln: microkernel booting", timeout=st.boot_timeout)
    m.expect(rf"kiln: kernel image at 0x[0-9a-f]+ \(phys 0x0, 0 KiB\), {len(UM_PROGRAMS) + 1} boot modules")
    m.expect(r"kiln: ACPI: no tables")
    m.expect(r"kiln: user mode: a Linux process \(pid \d+\), 256 MiB of memory in a memfd")
    m.expect(r"kiln: tickless: CLOCK_MONOTONIC, timer through poll")
    m.expect(r"kiln: PCI: 0 functions\n")
    m.expect(r"kiln: \d+ kernel stacks of \d+ KiB, each above an unmapped guard page")
    f = m.expect(r"kiln: started tasks 1-4, 11 'console' at 0x([0-9a-f]+)\s")
    st.boot_bases = {"console": int(f[1], 16)}
    m.expect(r"kiln: starting scheduler")
    for tid, task in ((13, "ping"), (20, "time"), (21, "glaze")):
        f = m.expect(rf"kiln: task 9 'init' spawned task {tid} '{task}' \(\d+ pages\) at 0x([0-9a-f]+)\s")
        st.boot_bases[task] = int(f[1], 16)
    m.expect(r"Type 'help' for a list of commands\.")
    m.expect(re.escape(PROMPT))


def test_um_ps(m, st):
    """The boot tasks of user mode (no drivers for devices) and init's."""
    rows = q.ps(m)
    expect = {
        "idle": (0, "ready"), "console": (1, "recv-blocked"), "ramdisk": (5, "recv-blocked"),
        "fs": (6, "recv-blocked"), "names": (8, "recv-blocked"), "init": (9, "sleeping"),
        "ping": (13, "recv-blocked"), "upper": (14, "recv-blocked"), "wc": (17, "recv-blocked"),
        "wasm": (18, "recv-blocked"), "shout": (19, "recv-blocked"), "time": (20, "recv-blocked"),
        "glaze": (21, "running"),
    }
    for name, (tid, state) in expect.items():
        check(name in rows, f"ps has no '{name}' row: {rows}")
        check(rows[name][:2] == (tid, state), f"ps '{name}' is {rows[name][:2]}, expected {(tid, state)}")
        check(rows[name][3] == 0, f"'{name}' already restarted {rows[name][3]} times")
    for name in ("edu", "xhci", "acpi", "nvme", "diskfs", "rng"):
        check(name not in rows, f"'{name}' runs in user mode, which has no devices for it")
    st.glaze_pages = rows["glaze"][2]


def test_um_poweroff(m, st):
    m.type("poweroff\n")
    m.expect(r"kiln: powering off \(the process exits\)")
    status = m.wait_exit(10)
    check(status == 0, f"the process didn't exit with 0 (status {status})")


# qemu_test's tests that don't need a PC's devices, in its order (they
# build on each other).
SHARED = [
    "echo", "unknown_command", "ctrl_c_cancels_line", "help",
    "um_ps", "load_bases", "handles", "stats", "ping_ipc",
    "syscall_preserves_registers", "heap", "ipc_timeouts", "protocols", "handle_passing", "sleep", "tickless",
    "crash_restarts_glaze", "exit_restarts_glaze", "nx_stack", "wx_text", "nx_rodata", "nx_data",
    "int80_is_gone", "ipc_after_restarts", "no_leak_across_restarts", "ping_restart", "replay", "trace",
    "pipelines", "wasm", "fs", "fs_redirect_pipelines", "fs_confinement", "fs_restart", "fs_cleaning",
    "fs_ramdisk", "fs_trace", "spawn", "spawn_confined", "shm", "shm_surfaces", "spawn_bad_images", "jobs", "restartable",
    "task_slots", "services", "endpoint_reuse", "restart_handles", "names_restart", "time", "time_restart",
]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--kernel", default="kernel/target/x86_64-unknown-linux-gnu/release/kiln")
    ap.add_argument("--boot", default="build/um")
    ap.add_argument("--log", default="build/um-test.log")
    ap.add_argument("--boot-timeout", type=float, default=30)
    ap.add_argument("-k", metavar="SUBSTR", help="stop after the last test whose name contains SUBSTR")
    ap.add_argument("--all", action="store_true", help="run every qemu_test test, going on after failures")
    args = ap.parse_args()

    UM_TESTS = {"um_ps": test_um_ps, "ps": test_um_ps}
    names = [t.__name__.removeprefix("test_") for t in q.TESTS] if args.all else SHARED
    tests = [test_um_boot] + [UM_TESTS.get(n) or getattr(q, "test_" + n) for n in names if n not in ("boot", "poweroff")] + [test_um_poweroff]
    if args.k:
        last = max((i for i, t in enumerate(tests) if args.k in t.__name__), default=None)
        if last is None:
            sys.exit(f"no test matches {args.k!r}")
        tests = tests[: last + 1]

    st = q.State(args.boot_timeout, args.boot)
    m = q.Machine([args.kernel, "--boot", args.boot], args.log)
    passed, failed = 0, []
    t0 = time.monotonic()
    try:
        for test in tests:
            name = test.__name__.removeprefix("test_")
            start = time.monotonic()
            try:
                test(m, st)
            except (TestFailure, AttributeError, KeyError, OSError) as e:
                print(f"FAIL  {name}\n  {e}")
                failed.append(name)
                if not args.all:
                    break
                continue
            passed += 1
            print(f"ok    {name} ({time.monotonic() - start:.1f} s)")
    finally:
        m.close()
    for line in st.info:
        print(f"      {line}")
    print(f"\n{passed}/{len(tests)} passed in {time.monotonic() - t0:.1f} s (log: {args.log})")
    if args.all and failed:
        print("failed: " + " ".join(failed))
    sys.exit(0 if passed == len(tests) else 1)


if __name__ == "__main__":
    main()
