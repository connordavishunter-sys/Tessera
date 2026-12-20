"""std: programs written against Rust's standard library, built from kstd/ for
x86_64-unknown-kiln (hello-std). They are in the image only with KSTD=1
(`make test KSTD=1`), which needs the nightly toolchain's rust-src; without
them these tests say so in the report and pass."""

import os
import re

from ktest.check import check
from ktest.shell import free_kib


def _built(st):
    if os.path.exists("build/kx/hello-std.kx"):
        return True
    note = "std: not run; make test KSTD=1 builds hello-std (kstd/README.md)"
    if note not in st.info:
        st.info.append(note)
    return False


def test_std(m, st):
    """A program with std starts, takes its arguments from glaze, prints to
    the console and standard error, uses collections, the clock, sleep, a
    lock and a thread-local, and ends with the status it asked for; a panic
    prints std's message and ends with 101; standard output goes into a
    pipeline like any kiln program's. No memory is lost."""
    if not _built(st):
        return
    before = free_kib(m)
    out = m.run("run hello-std a bb", timeout=60)
    for want in (
        r"^hello from std, on kiln$",
        r'^args: \["hello-std", "a", "bb"\]$',
        r'^words: \{"brown": 1, "dog": 1, "end": 1, "fox": 1, "jumps": 1, "lazy": 1, "over": 1, "quick": 1, "the": 3\}$',
        r"^hashmap: 1000 entries, h\[999\] = value 999$",
        r"^vec: sum of 100000 numbers = 4999950000$",
        r"^mutex: 6$",
        r"^thread_local: 8$",
        r"^this is stderr$",
        r"^run: task \d+ 'hello-std' exited with 0$",
    ):
        check(re.search(want, out, re.M), f"hello-std: {want}", out)
    slept = re.search(r"^slept 20 ms: measured (\d+) ms$", out, re.M)
    check(slept and 20 <= int(slept[1]) < 200, "sleep(20 ms) took", out)

    out = m.run("run hello-std exit 7", timeout=30)
    check(re.search(r"^run: task \d+ 'hello-std' exited with 7$", out, re.M), "process::exit(7)", out)

    out = m.run("run hello-std panic", timeout=30)
    check(re.search(r"^thread 'main' \(\d+\) panicked at src/main.rs:\d+:\d+:\nasked to$", out, re.M), "panic message", out)
    check(re.search(r"^run: task \d+ 'hello-std' exited with 101$", out, re.M), "panic status", out)

    out = m.run("run hello-std | upper", timeout=30)
    check("HELLO FROM STD, ON KILN\n" in out and "VEC: SUM OF 100000 NUMBERS = 4999950000\n" in out, "pipeline", out)
    check(free_kib(m) == before, "memory left behind", (free_kib(m), before))


def test_std_threads(m, st):
    """std's threads: four threads count under one lock, results come back
    through join, a channel wakes a waiting receiver, a thread's
    thread-locals are dropped as it ends, scoped threads borrow the stack,
    a thread has its name; a panic in a thread ends the task with 101. No
    memory is lost."""
    if not _built(st):
        return
    before = free_kib(m)
    out = m.run("run hello-std threads", timeout=60)
    for want in (
        r"^threads: results \[0, 10, 20, 30\], counter 4000$",
        r"^channel: \[0, 1, 4, 9, 16\]$",
        r"^dropped thread-local of worker$",
        r"^thread-locals: main has its own: true$",
        r"^scope: \[10, 20, 30, 40\]$",
        r'^name: Some\("named"\)$',
        r"^run: task \d+ 'hello-std' exited with 0$",
    ):
        check(re.search(want, out, re.M), f"hello-std threads: {want}", out)

    out = m.run("run hello-std thread-panic", timeout=30)
    check(re.search(r"^in a thread$", out, re.M), "thread panic message", out)
    check(re.search(r"^run: task \d+ 'hello-std' exited with 101$", out, re.M), "thread panic status", out)
    check(free_kib(m) == before, "memory left behind", (free_kib(m), before))


def test_std_futex(m, st):
    """std blocks in the kernel's futex: a thread waiting on a condition
    variable wakes when notified (not before, and without polling), a timed
    wait ends on time, and 2000 turns of ping-pong between two threads lose
    no wake-up. No memory is lost."""
    if not _built(st):
        return
    before = free_kib(m)
    out = m.run("run hello-std futex", timeout=90)
    woke = re.search(r"^futex: waiter woke after (\d+) ms", out, re.M)
    check(woke and 100 <= int(woke[1]) < 300, "waiter woke when notified", out)
    timed = re.search(r"^futex: timed out=true after (\d+) ms", out, re.M)
    check(timed and 50 <= int(timed[1]) < 200, "timed wait", out)
    check(re.search(r"^futex: ping-pong turns=4000 in \d+ ms$", out, re.M), "ping-pong lost a wake-up", out)
    check(re.search(r"^run: task \d+ 'hello-std' exited with 0$", out, re.M), "futex run status", out)
    check(free_kib(m) == before, "memory left behind", (free_kib(m), before))


def test_std_tls(m, st):
    """Thread-local storage: each thread has a thread pointer of its own
    (`%fs:0` holds its own address, kept by the kernel across context
    switches), and `#[thread_local]` statics work through it: initial
    values from .tdata, zeros from .tbss, an over-aligned one, and std's
    `thread_local!`. Eight threads write theirs and yield, and none sees
    another's; the main thread's survive them. No memory is lost."""
    if not _built(st):
        return
    before = free_kib(m)
    out = m.run("run hello-std tls", timeout=90)
    for want in (
        r"^tls: main thread pointer is its own block: true$",
        r"^tls: main: true$",
        r"^tls: 8 threads ok: true$",
        r"^tls: thread pointers distinct \(blocks of their own\): true$",
        r"^tls: main kept its values: true$",
        r"^run: task \d+ 'hello-std' exited with 0$",
    ):
        check(re.search(want, out, re.M), f"hello-std tls: {want}", out)
    check(free_kib(m) == before, "memory left behind", (free_kib(m), before))
