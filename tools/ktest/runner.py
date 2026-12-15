"""The driver every suite shares: pick the tests, run them in order, report.

A suite is a list of (name, function) pairs. The QEMU suite (qemu_test.py),
user mode (um_test.py) and Bochs (bochs.py) run theirs on one machine, the
tests building on each other; boot_test.py boots a machine per scenario
inside each function.
"""

import sys
import time

from ktest.check import TestFailure


class State:
    """What tests leave for later ones (st.glaze_base, st.boot_bases...)
    and the run's settings."""

    def __init__(self, boot_timeout, esp):
        self.boot_timeout = boot_timeout
        self.esp = esp
        self.info = []  # lines to print after the results
        # What `ps` may show for the console between commands. QEMU's UART
        # takes each byte at once, so the console is always back in recv. A
        # UART that sends at line rate (tools/bochs.py's) interrupts the
        # console while glaze runs, and the kernel switches to a woken
        # driver at once only from idle: the console may be waiting its
        # turn there.
        self.console_states = ("recv-blocked",)
        self.monitor = None  # QEMU's HMP socket, when there is one
        self.qmp = None  # and its QMP one


def named(tests):
    """(name, function) pairs for test functions, without `test_`."""
    return [(t.__name__.removeprefix("test_"), t) for t in tests]


def up_to(tests, substr, only=False):
    """The tests to the last whose name contains `substr` (they depend on
    the ones before them), or with `only`, just those that match."""
    if not substr:
        return tests
    if only:
        return [(n, t) for n, t in tests if substr in n]
    last = max((i for i, (n, _) in enumerate(tests) if substr in n), default=None)
    if last is None:
        sys.exit(f"no test matches {substr!r}")
    return tests[: last + 1]


def run(tests, call, keep_going=False, catch=(TestFailure,)):
    """Run `call(name, function)` for each test in order, printing a line
    for each; stop at the first failure unless `keep_going`. Returns how
    many passed and the names of those that failed."""
    passed, failed = 0, []
    for name, fn in tests:
        start = time.monotonic()
        try:
            call(name, fn)
        except catch as e:
            print(f"FAIL  {name}\n  {e}", flush=True)
            failed.append(name)
            if keep_going:
                continue
            break
        passed += 1
        print(f"ok    {name} ({time.monotonic() - start:.1f} s)", flush=True)
    return passed, failed


def report(passed, total, t0, where, info=(), what="passed"):
    """The summary line (and any notes the tests left), and the exit status."""
    for line in info:
        print(f"      {line}")
    print(f"\n{passed}/{total} {what} in {time.monotonic() - t0:.1f} s ({where})")
    return 0 if passed == total else 1
