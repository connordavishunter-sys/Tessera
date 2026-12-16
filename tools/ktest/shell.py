"""Helpers that drive glaze and read what it prints, shared by the tests of
several areas."""

import datetime
import re
import time

from ktest.check import check, TestFailure
from ktest.session import PROMPT


def ps(m):
    """Run `ps` and return {name: (tid, state, pages, restarts, base,
    privileges, mem, limit)} (limit None: none)."""
    out = m.run("ps")
    rows = {}
    for line in out.split("\n"):
        f = re.match(r"\s*(\d+)\s+(\S+)\s+(\S+)\s+[\d.]+\s+(\d+)\s+(\d+)\s+(\d+|-)\s+(\d+)\s+([dpas-]{4})\s+0x([0-9a-f]+)\s*$", line)
        if f:
            rows[f[2]] = (int(f[1]), f[3], int(f[4]), int(f[7]), int(f[9], 16), f[8], int(f[5]), None if f[6] == "-" else int(f[6]))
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


def wait_for(m, pattern, timeout):
    """Wait for `pattern` anywhere in the serial output so far, without
    moving the read position."""
    deadline = time.monotonic() + timeout
    while not re.search(pattern, m.text()):
        if time.monotonic() > deadline:
            raise TestFailure(f"timed out waiting for {pattern!r}\n" + m.tail())
        time.sleep(0.05)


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


def glaze_base(m):
    """glaze's own idea of where its image starts (`stats`)."""
    out = m.run("stats")
    f = re.search(r"glaze image\s+at 0x([0-9a-f]+)", out)
    check(f, "stats printed no image line", out)
    return int(f[1], 16)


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


def raw(m, cmd):
    """Run a glaze `call`/`send` command; return (result name, state after)."""
    out = m.run(cmd)
    f = re.search(r": (\w+) \(0x[0-9a-f]+\), state now (\S+)", out)
    check(f, f"no result for {cmd!r}", out)
    return f[1], f[2]


def new_handle(m, cmd):
    out = m.run(cmd)
    f = re.search(r": new handle in slot (\d+)", out)
    check(f, f"{cmd!r} made no handle", out)
    return int(f[1])


TRACE_LINE = re.compile(r"^\s*(\d+)\.(\d{3}) ms  (\S+)\s+(\S+)\s+(.*?)\s*$")


def trace_events(out):
    """The events a glaze trace printed: [(time in us, actor, verb, rest)]."""
    evs = []
    for line in out.splitlines():
        f = TRACE_LINE.match(line)
        if f:
            evs.append((int(f[1]) * 1000 + int(f[2]), f[3], f[4], f[5]))
    return evs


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
