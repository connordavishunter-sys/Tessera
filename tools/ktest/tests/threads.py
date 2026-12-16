"""Threads: several flows of control in one task, sharing its memory,
handles and memory limit."""

import re

from ktest.check import check
from ktest.kiln import MAX_THREADS
from ktest.shell import free_kib, ps, wait_for

# Where thread stacks go (kernel/src/mm.rs): thread i's ends at
# THREAD_STACKS + i * THREAD_STRIDE.
THREAD_STACKS = 0x4_0000_0000 + (1 << 31)
THREAD_STRIDE = 2 << 20


def test_threads(m, st):
    """Four threads churn the heap at once, each checking its own blocks
    (the heap's lock); two threads answer calls that the first makes on an
    endpoint of their task, and a reply comes from whichever received the
    call; a sleeping thread lets the first run; the heap ends as it began,
    and no memory is lost."""
    before = free_kib(m)
    out = m.run("run hello threads", timeout=60)
    f = re.search(r"^hello: threads: joined with \[10, 11, 12, 13\], (\d+) blocks checked; 200 of 200 calls answered, "
                  r"200 by the two threads; one slept (\d+) ms while I ran (\d+) times; heap as it was\n", out, re.M)
    check(f, "hello threads", out)
    check(int(f[1]) > 4 * 1000, "blocks checked", out)
    check(int(f[2]) >= 30 and int(f[3]) > 0, "a sleeping thread", out)
    check(re.search(r"run: task \d+ 'hello' exited with 0\n$", out), "hello threads exit status", out)
    check(free_kib(m) == before, "memory left behind", (free_kib(m), before))


def test_thread_ends(m, st):
    """A fault or `exit` in any thread ends the task; running off a thread's
    stack faults in the guard below it; a killed thread ends alone, and the
    task goes on; a task has at most MAX_THREADS more threads, and a stack
    over its memory limit is refused. `ps` lists a task's threads, and
    killing the task ends them all. A restartable task whose threads were
    running restarts with none, and its new threads' stacks stay theirs.
    No memory is lost."""
    before = free_kib(m)
    out = m.run("run hello threads crash")
    f = re.search(r"kiln: task (\d+) 'hello' killed: page fault at rip=0x[0-9a-f]+ \(read of unmapped page at 0x10\)\n", out)
    check(f and re.search(r"run: task (\d+) 'hello' was killed by a fault\n$", out), "a thread's fault", out)
    check(re.search(r"run: task (\d+)", out)[1] != f[1], "the fault was the thread's, not the first's", out)
    out = m.run("run hello threads exit")
    check(re.search(r"run: task \d+ 'hello' exited with 7\n$", out), "exit from a thread", out)
    out = m.run("run hello threads overflow")
    f = re.search(r"'hello' killed: page fault at rip=0x[0-9a-f]+ \(write to unmapped page at 0x([0-9a-f]+)\)\n", out)
    check(f and re.search(r"was killed by a fault\n$", out) and "still here" not in out, "running off a thread's stack", out)
    top = THREAD_STACKS + THREAD_STRIDE
    check(top - THREAD_STRIDE <= int(f[1], 16) < top - 4 * 4096, "the fault is in the guard below the stack", (hex(int(f[1], 16)), hex(top)))
    out = m.run("run hello threads kill")
    check(re.search(rf"^hello: threads: kill: ok ok, joined with 257 257; another ended with 5\n", out, re.M)
          and out.endswith("exited with 0\n"), "kill threads", out)
    out = m.run("run hello threads many")
    check(re.search(rf"^hello: threads: many: {MAX_THREADS}, then E_NOSPACE; {MAX_THREADS} killed; {MAX_THREADS} again\n", out, re.M), "many threads", out)
    out = m.run("run -m 1 hello threads big")
    check(re.search(r"^hello: threads: big: E_INVAL, E_LIMIT\n", out, re.M), "stacks too big", out)
    # ps shows the threads; killing the task ends them.
    out = m.run("start hello threads hold")
    job = re.search(r"start: job (\d+): task (\d+) 'hello'\n", out)
    check(job, "start hello threads hold", out)
    wait_for(m, "hello: threads: holding", 5)
    rows = ps(m)
    check(all(f"hello/{i}" in rows for i in (1, 2, 3)) and "hello/4" not in rows, "ps shows the threads", rows.keys())
    check(rows["hello/1"][2] == 2 and rows["hello/1"][6] == rows["hello"][6], "a thread's row: its stack, its task's memory", rows["hello/1"])
    check("was killed" in m.run(f"kill {job[1]}"), "kill the task")
    rows = ps(m)
    check(not any(n.startswith("hello") for n in rows), "threads outlived their task", rows.keys())
    out = m.run("run -r hello threads restart", timeout=20)
    check(re.search(r"kiln: task \d+ 'hello' killed: page fault", out)
          and re.search(r"^hello: threads: restarted 1 times; 3 threads kept their stacks\n", out, re.M)
          and out.endswith("exited with 0\n"), "a restartable task with threads, crashed by one", out)
    check(free_kib(m) == before, "memory left behind", (free_kib(m), before))

