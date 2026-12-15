"""The time service and the CMOS clock."""

import re
import time

from ktest.check import check
from ktest.shell import date_of, new_handle, raw, since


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


FRAMES = (r"frames: (?P<got>\d+) ticks at (?P<hz>\d+) Hz \(every (?P<period>\d+) us\) in (?P<ms>\d+) ms, "
          r"(?P<msgs>\d+) messages: (?P<missed>\d+) missed, (?P<off>\d+) off schedule, (?P<bad_next>\d+) with a wrong next\n"
          r"frames: wake latency min/avg/max (?P<min>\d+)/(?P<avg>\d+)/(?P<max>\d+) us\n")


def frames(m, n, hz=60, late=0):
    out = m.run(f"frames {n} {hz} {late}", timeout=n / hz + 10)
    f = re.fullmatch(FRAMES, out)
    check(f, f"frames {n} {hz} {late}", out)
    return {k: int(v) for k, v in f.groupdict().items()}, out


def test_frames(m, st):
    """A 60 Hz frame tick, from an endpoint's timer: every tick is due
    exactly a period after the one before (the schedule doesn't drift with
    when the owner wakes), says when the next is due, and arrives within a
    millisecond or two, none missed. The same with two tasks spinning: a
    task its timer wakes runs next, rather than after the busy tasks'
    slices (10 ms each, which would miss frames)."""
    want = {"got": 60, "hz": 60, "period": 16667, "ms": 59 * 16667 // 1000, "missed": 0, "off": 0, "bad_next": 0}
    got, out = frames(m, 60)
    check(msg="an idle machine's frame tick", output=out, got={k: got[k] for k in want} | {"slow": got["max"] > 2000},
          want=want | {"slow": False})
    st.info.append(f"frames: wake latency idle {got['avg']} us avg, {got['max']} us max")
    # Asleep for the first 100 ms: six ticks come in one message (the last
    # of them due at 100 ms), then the rest on time and on schedule.
    got, out = frames(m, 30, 60, 100)
    check(msg="a receiver that fell behind", output=out,
          got={k: got[k] for k in ("got", "missed", "off", "bad_next")} | {"messages": got["msgs"]},
          want={"got": 30, "missed": 5, "off": 0, "bad_next": 0, "messages": 25})
    jobs = []
    for _ in range(2):
        out = m.run("start hello spin")
        f = re.search(r"start: job (\d+): task \d+ 'hello'\n", out)
        check(f, "start hello spin", out)
        jobs.append(f[1])
    try:
        got, out = frames(m, 60)
    finally:
        for j in jobs:
            check("was killed" in m.run(f"kill {j}"), f"kill job {j}")
    check(msg="the frame tick beside two busy tasks", output=out,
          got={k: got[k] for k in want} | {"slow": got["max"] > 2000}, want=want | {"slow": False})
    st.info.append(f"frames: wake latency busy {got['avg']} us avg, {got['max']} us max")
