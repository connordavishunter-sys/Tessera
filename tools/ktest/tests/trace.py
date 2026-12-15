"""The kernel's trace and IPC replay."""

import re

from ktest.check import check
from ktest.shell import free_kib, new_handle, ps, raw, trace_events
from ktest.tests.ipc import test_handles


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
