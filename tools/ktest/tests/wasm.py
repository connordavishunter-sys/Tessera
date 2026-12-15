"""The wasm runtime."""

import base64
import re

import wat2wasm

from ktest.check import check
from ktest.session import PROMPT
from ktest.shell import free_kib, ps, raw, trace_events
from ktest.tests.ipc import test_handles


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
