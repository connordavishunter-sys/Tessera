"""Tasks: the FPU, sleeping and the tickless timer, crashes and restarts,
spawning, jobs, task slots and init's services."""

import re
import time

from ktest.check import check
from ktest.kiln import MAX_TASKS, SPAWN_MEM_PAGES
from ktest.session import PROMPT
from ktest.shell import expect_new_glaze_base, free_kib, ps, raw, since


def spawned(out, name):
    """The kernel's line for a task glaze spawned: its slot."""
    f = re.search(rf"kiln: task \d+ 'glaze' spawned task (\d+) '{name}' \(\d+ pages\) at 0x[0-9a-f]+\n", out)
    check(f, f"no spawn line for '{name}'", out)
    return int(f[1])


def test_spawn(m, st):
    """`run` reads a program from the initial ramdisk, the kernel loads it
    into a free slot, and glaze gets its exit status: what it passed to
    exit, or a fault."""
    last = max(row[0] for row in ps(m).values())
    out = m.run("run hello")
    tid = spawned(out, "hello")
    check(tid > last, f"spawned into slot {tid}: up to {last} are the boot tasks and what init starts")
    check(re.search(r"^hello: I am 'hello', spawned at 0x[0-9a-f]+ with \d+ pages, and no arguments$", out, re.M), "hello", out)
    check(out.endswith(f"run: task {tid} 'hello' exited with 0\n"), "exit status", out)
    out = m.run("run hello exit 7")
    check("hello: exiting with 7\n" in out and re.search(r"run: task \d+ 'hello' exited with 7\n$", out), "exit 7", out)
    out = m.run("run hello crash")
    check(re.search(r"kiln: task \d+ 'hello' killed: page fault at rip=0x[0-9a-f]+ \(read of unmapped page at 0x10\)", out)
          and re.search(r"run: task \d+ 'hello' was killed by a fault\n$", out), "crash", out)
    out = m.run("run hello some  spaced words")
    check("hello: some  spaced words\n" in out, "the arguments arrived changed", out)
    out = m.run("run /bin/hello.kx exit 3")
    check(re.search(r"run: task \d+ 'hello' exited with 3\n$", out), "run by path", out)
    # Its output is glaze's: a pipeline or a file takes it.
    out = m.run("run hello piped | upper")
    check("HELLO: PIPED\n" in out, "run into a pipeline", out)
    m.run("run hello into a file > docs/hello.out")
    check(m.run("cat docs/hello.out").startswith("hello: into a file\n"), "run into a file")
    m.run("rm docs/hello.out")


def test_spawn_confined(m, st):
    """A spawned task holds only what it was given: a console without POWER
    and the name server without REGISTER, and no right to spawn. glaze can
    give it more of its own handles, if they carry GRANT, but never a boot
    endpoint's owner handle."""
    out = m.run("run hello handles")
    check("hello: my handles: 2:console=client console 3:names=client names\n" in out, "handles", out)
    out = m.run("run hello power")
    check("hello: reboot through my console handle: E_PERM\n" in out, "a spawned task could reboot", out)
    out = m.run("run hello spawn")
    check("hello: spawn: E_PERM\n" in out, "a spawned task could spawn", out)
    out = m.run("run +ping hello handles")
    check("hello: my handles: 2:console=client console 3:names=client names 4:arg1=client ping\n" in out,
          "passing glaze's ping handle", out)
    for cmd, err in (("run +self hello", "E_PERM"),  # glaze's own endpoint: kept for its restarts
                     ("run +edu hello", "E_PERM"),  # edu: no GRANT
                     ("run +31 hello", "E_BADHANDLE")):
        out = m.run(cmd)
        check(out == f"run: hello: {err}\n", f"{cmd!r}: expected {err}", out)


def test_spawn_bad_images(m, st):
    """The kernel validates what it is asked to load, and refuses without
    changing anything."""
    before = free_kib(m)
    out = m.run("run /etc/init")
    check(re.search(r"kiln: task \d+ 'glaze' could not spawn 'init': .+\n", out) and out.endswith("run: /etc/init: E_INVAL\n"),
          "a text file was loaded", out)
    m.run("echo KX not really > docs/fake.kx")
    out = m.run("run /docs/fake.kx")
    check(out.endswith("run: /docs/fake.kx: E_INVAL\n"), "a fake image", out)
    m.run("rm docs/fake.kx")
    out = m.run("run nothere")
    check(out == "run: nothere: E_NOENT\n", "a missing program", out)
    check(free_kib(m) == before, "a refused spawn leaked memory")


def test_jobs(m, st):
    """`start` keeps a task as a job: wait for it with a timeout, kill it
    whether it is sleeping or running, and its memory comes back."""
    before = free_kib(m)
    sysi = m.run("stats")
    out = m.run("start hello forever")
    check(re.search(r"start: job 1: task (\d+) 'hello'\n$", out), "start", out)
    out = m.run("start hello spin")
    check(re.search(r"start: job 2: task (\d+) 'hello'\n$", out), "start", out)
    out = m.run("jobs")
    check(re.search(r"^ 1  task\s+\d+  hello\s+running$", out, re.M) and re.search(r"^ 2  task\s+\d+  hello\s+running$", out, re.M),
          "jobs", out)
    rows = [l for l in m.run("ps").splitlines() if "hello" in l]
    check(len(rows) == 2 and "sleeping" in rows[0] and re.search(r"ready|running", rows[1]), "ps", "\n".join(rows))
    out = m.run("wait 1 100")
    check(out == "wait: job 1 is still running\n", "wait with a timeout", out)
    for j in (1, 2):
        out = m.run(f"kill {j}")
        check(re.fullmatch(r"kill: task \d+ 'hello' was killed\n", out), f"kill {j}", out)
    check(m.run("jobs") == "no jobs (start <program> makes one)\n", "jobs after the kills")
    out = m.run("start hello sleep 50")
    time.sleep(0.2)
    out = m.run("jobs")
    check(re.search(r"^ 1  task\s+\d+  hello\s+exited with 0$", out, re.M), "a job that ended", out)
    out = m.run("wait 1")
    check(re.fullmatch(r"wait: task \d+ 'hello' exited with 0\n", out), "wait for an ended job", out)
    check(free_kib(m) == before, "spawned tasks leaked memory")
    n0 = int(re.search(r"spawned\s+(\d+) tasks since boot", sysi)[1])
    n1 = int(re.search(r"spawned\s+(\d+) tasks since boot", m.run("stats"))[1])
    check(n1 == n0 + 3, f"stats counted {n1 - n0} spawns, glaze made 3")


def test_restartable(m, st):
    """A task spawned with SPAWN_RESTART (glaze's -r, as init starts glaze
    and the servers) is restarted from the kernel's copy of its image, with
    the handles it was given, on the same endpoint. Exiting with 0, or being
    killed, ends it for good; nothing leaks."""
    before = free_kib(m)
    out = m.run("serve -r p2 ping ping")
    f = re.search(r"serve: job (\d+): task (\d+) 'p2'\n$", out)
    check(f, "serve -r", out)
    job, tid = f[1], int(f[2])
    h = re.fullmatch(r"names: 'p2' \(ping\) is in slot (\d+)\n", m.run("names get p2"))[1]
    for n in (1, 2):
        start = len(m.text())
        out = m.run(f"call {h} CRASH")
        check(f"kiln: task {tid} 'p2' killed: page fault" in out, f"p2 did not crash ({n})", out)
        check(raw(m, f"call {h} ECHO") == ("ok", "uncertain"), f"ECHO after restart {n}")
        since(m, start, rf"kiln: restarted task {tid} 'p2' at 0x[0-9a-f]+")
        row = ps(m)["p2"]
        check(row[0] == tid and row[3] == n, f"p2 after {n} crashes: {row}")
    # The job's task handle names it through the restarts.
    check(m.run(f"wait {job} 0") == f"wait: job {job} is still running\n", "wait on a restarted job")
    check("was killed" in m.run(f"kill {job}"), "kill a restartable job")
    time.sleep(0.2)
    check("p2" not in ps(m), "a killed restartable task came back")
    check(raw(m, f"call {h} ECHO")[0] == "E_DEAD", "its endpoint outlived the kill")
    m.run(f"close {h}")
    m.run("names")  # drops the dead registration
    # Exiting with 0 is done, not a crash.
    out = m.run("run -r hello exit 0")
    check(re.search(r"run: task \d+ 'hello' exited with 0\n$", out) and "restarted" not in out, "run -r hello exit 0", out)
    # The kernel won't keep a memory object for the restarts.
    f = re.search(r"shm: 1 pages in slot (\d+)", m.run("shm new 1"))
    out = m.run(f"start -r +{f[1]} hello")
    m.run("shm free")
    check(out == "start: hello: E_INVAL\n", "a memory handle to a restartable task", out)
    check(free_kib(m) == before, "restartable tasks leaked memory")


def test_task_handles_passed(m, st):
    """A task handle can be copied with fewer rights (WAIT, KILL, grant)
    and passed on, as a session manager would get the apps it is to end:
    the task given it may end the task only if the handle carries KILL,
    and can't be given it at all without grant."""
    before = free_kib(m)
    out = m.run("start hello forever")
    f = re.search(r"start: job (\d+): task (\d+) 'hello'\n$", out)
    check(f, "start hello forever", out)
    job, tid = f[1], f[2]
    row = [l for l in m.run("handles").splitlines() if re.match(r"\s*\d+\s+-\s+task\s", l)]
    check(len(row) == 1 and row[0].endswith(" grant WAIT KILL"), "a spawned task's handle: grant WAIT KILL", row)
    # Without KILL: hello may wait, but not end it.
    d = re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup %{job} grant wait"))
    check(d, "dup a task handle")
    out = m.run(f"run +{d[1]} hello end", timeout=20)
    check(f"hello: arg1 is task {tid}\n" in out and "hello: kill: E_PERM\n" in out and "hello: wait: E_TIMEOUT\n" in out,
          "a task handle without KILL", out)
    m.run(f"close {d[1]}")
    # Without grant it isn't passed.
    d = re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup %{job} wait kill"))
    out = m.run(f"run +{d[1]} hello end")
    check(out == "run: hello: E_PERM\n", "a task handle without grant was passed", out)
    m.run(f"close {d[1]}")
    # The job's own handle: hello ends the task, and glaze's handle sees it.
    out = m.run(f"run +%{job} hello end")
    check("hello: kill: ok\n" in out and f"hello: task {tid} was killed\n" in out, "ending a task through a passed handle", out)
    check(re.search(rf"^ {job}  task\s+{tid}  hello\s+killed$", m.run("jobs"), re.M), "the job after another task ended it")
    out = m.run(f"wait {job}")
    check(re.fullmatch(rf"wait: task {tid} 'hello' was killed\n", out), "wait", out)
    # The kernel won't keep a task handle for a restartable task's restarts.
    out = m.run("start hello forever")
    job = re.search(r"start: job (\d+)", out)[1]
    out = m.run(f"start -r +%{job} hello")
    check(out == "start: hello: E_INVAL\n", "a task handle to a restartable task", out)
    check("was killed" in m.run(f"kill {job}"), "kill")
    check(free_kib(m) == before, "leaked memory")


def test_restart_backoff(m, st):
    """A restartable task that keeps dying soon after it starts is in a
    crash loop: the kernel waits before each restart (RESTART_BACKOFF_MS),
    twice as long each time. Killing it while it waits ends it for good."""
    before = free_kib(m)
    start = len(m.text())
    out = m.run("start -r hello crash")
    f = re.search(r"start: job (\d+): task (\d+) 'hello'\n", out)
    check(f, "start -r hello crash", out)
    job, tid = f[1], f[2]
    times = []
    for ms in (50, 100, 200, 400, 800):
        since(m, start, rf"kiln: task {tid} 'hello' died within 500 ms of starting; restarting it in {ms} ms\n")
        times.append(time.monotonic())
    # The waits grow: the last gap is about 400 ms (some of it may have
    # passed before this saw the line).
    check(times[-1] - times[0] > 0.5, "the restarts weren't slowed down", times)
    mark = len(m.text())
    out = m.run(f"kill {job}")
    check(re.fullmatch(rf"kill: task {tid} 'hello' was killed\n", out), "kill a task waiting to restart", out)
    time.sleep(1.2)
    check(not re.search(rf"kiln: restarted task {tid} 'hello'", m.text()[mark:]), "a killed task was restarted")
    check("hello" not in ps(m), "a killed crash loop came back")
    check(free_kib(m) == before, "leaked memory")


def test_task_slots(m, st):
    """The kernel has MAX_TASKS task slots: slot 0 is idle, then the boot
    tasks (some not loaded: user mode has no device drivers), then what
    init starts, so the rest fit, and the next spawn is refused. Killing
    them frees them all."""
    before = free_kib(m)
    last = max(row[0] for row in ps(m).values())
    free = MAX_TASKS - 1 - last
    # A few as glaze's jobs, the rest by a hello that may spawn, which
    # takes a slot itself, until the kernel refuses.
    jobs = 4
    for j in range(1, jobs + 1):
        out = m.run("start hello forever")
        check(out.endswith(f"start: job {j}: task {last + j} 'hello'\n"), f"start {j}", out)
    out = m.run("run -s +fs hello fill", 20)
    check(re.search(rf"^hello: fill: spawned {free - jobs - 1}, then E_NOSPACE\n", out, re.M), f"{free} free slots filled", out)
    for j in range(1, jobs + 1):
        check("was killed" in m.run(f"kill {j}"), f"kill {j}")
    check(m.run("run hello exit 1").endswith("exited with 1\n"), "spawning after the slots were freed")
    check(free_kib(m) == before, "spawned tasks leaked memory")


def test_memory_limit(m, st):
    """A spawned task's memory is counted against a limit: its image and
    stack, its heap and the memory objects it made that are alive. Past
    it, mem_alloc and mem_create fail with E_LIMIT, and a closed object
    gives its pages back. Boot tasks have none; init gives glaze 256 MiB
    (/etc/init's mem=256), glaze's children kiln.kconfig's default unless
    `-m` asks for less, and a child never more than its spawner. An image
    bigger than the limit isn't loaded."""
    rows = ps(m)
    check(rows["init"][7] is None and rows["fs"][7] is None, "boot tasks have no limit", rows["init"])
    check(rows["glaze"][7] == 256 << 8, "glaze's 256 MiB", rows["glaze"])
    check(rows["ping"][7] == SPAWN_MEM_PAGES, "init's other services: the default", rows["ping"])
    check(0 < rows["glaze"][6] <= rows["glaze"][7], "glaze's memory, counted", rows["glaze"])
    before = free_kib(m)
    out = m.run("run -m 1 hello eat")
    f = re.search(r"^hello: eat: from (\d+) pages, a 64-page object, then (\d+) of heap, then E_LIMIT; "
                  r"the object closed, 64 more, then E_LIMIT; mem_create: E_LIMIT; (\d+) of 256 pages\n", out, re.M)
    check(f, "eating 1 MiB", out)
    start, heap, used = int(f[1]), int(f[2]), int(f[3])
    check(start + 64 + heap <= 256 < start + 64 + heap + 16 and used == start + heap + 64, "up to the limit, not past it", out)
    out = m.run("run hello limit")
    check(re.search(rf"^hello: limit: {SPAWN_MEM_PAGES} pages, ", out, re.M), "the default for glaze's", out)
    out = m.run("run -m 8 -s +fs hello tight 1000000")
    check(re.search(rf"^hello: limit: {8 << 8} pages, ", out, re.M), "no more than the spawner's", out)
    out = m.run("run -s +fs hello tight 100")
    check(re.search(r"^hello: limit: 100 pages, ", out, re.M), "less, when asked", out)
    out = m.run("run -s +fs hello tight 10")
    check(re.search(r"^hello: tight 10: E_LIMIT\n", out, re.M), "an image bigger than the limit", out)
    check(free_kib(m) == before, "memory left behind", (free_kib(m), before))


def test_services(m, st):
    """init started shout from /etc/init and registered it. glaze can start
    services too: an endpoint of the task's own, registered by name, usable
    by anyone who looks it up, and gone (calls fail with E_DEAD, the name
    is dropped) when the task ends."""
    out = m.run("names")
    check(out == " shout            pipe\n", "names at boot", out)
    check(m.run("echo hi there | shout") == "HI THERE\n", "a pipeline through shout")
    out = m.run("run hello lookup shout quiet words")
    check("QUIET WORDS\n" in out, "a spawned task looked shout up and used it", out)
    out = m.run("serve loud pipe filter rev")
    tid = spawned(out, "loud")
    check(out.endswith(f"serve: job 1: task {tid} 'loud'\n"), "serve", out)
    check(m.run("names") == " shout            pipe\n loud             pipe\n", "names after serve")
    check(m.run("echo abc | loud | shout") == "CBA\n", "a pipeline through two spawned filters")
    out = m.run("serve shout pipe filter upper")
    check("serve: registering 'shout': E_EXIST\n" in out, "a name registered twice", out)
    m.run("kill 2")
    out = m.run("names get loud")
    f = re.fullmatch(r"names: 'loud' \(pipe\) is in slot (\d+)\n", out)
    check(f, "names get", out)
    slot = f[1]
    out = m.run("kill 1")
    check(re.fullmatch(rf"kill: task {tid} 'loud' was killed\n", out), "kill loud", out)
    out = m.run(f"call {slot} OPEN")
    check("E_DEAD" in out, "a call to a dead service's endpoint", out)
    out = m.run("names")
    check(out == "names: dropped 'loud': its server is gone\n shout            pipe\n", "the dead name wasn't dropped", out)
    m.run(f"close {slot}")
    out = m.run("echo abc | loud")
    check(out.startswith("pipeline: 'loud' is not a filter"), "a dead service in a pipeline", out)


def test_fpu(m, st):
    """User programs use SSE, and each task has FPU registers of its own:
    tasks fill theirs (all of SSE's, or AVX's where the CPU has it, MXCSR
    and the x87 control word) with values of their own and check them after
    every yield and sleep while each other and the rest of the system run,
    then while two of them spin at once and preempt each other; a new task
    starts with the default state."""
    start = len(m.text())
    kept = r"hello: fpu: (\d+) rounds, (?:x|y)mm0-15, MXCSR and FCW kept; preempted mid-spin in (\d+)\n"

    def jobs(*cmds):
        ids = []
        for c in cmds:
            out = m.run(f"start {c}")
            f = re.search(r"start: job (\d+): task \d+ 'hello'\n", out)
            check(f, c, out)
            ids.append(f[1])
        return ids

    # Many short rounds: yields and sleeps, with each other and everyone else.
    ids = jobs("hello fpu 1 300 100000", "hello fpu 2 300 100000")
    out = m.run("run hello fpu 3 300 100000", timeout=60)
    check(re.search(kept, out), "registers changed", out)
    for j in ids:
        out = m.run(f"wait {j} 60000", timeout=70)
        check("exited with 0" in out, f"job {j}", out)
    # A few long rounds, two tasks spinning at once: the timer takes the CPU
    # from one in the middle of its spin and gives it to the other.
    ids = jobs("hello fpu 4 6 40000000", "hello fpu 5 6 40000000")
    for j in ids:
        out = m.run(f"wait {j} 120000", timeout=130)
        check("exited with 0" in out, f"job {j}", out)
    text = m.text()[start:]
    got = re.findall(kept, text)
    check(len(got) == 5, f"{len(got)} of 5 tasks kept their registers", text)
    check(all(int(p) >= 1 for r, p in got if r == "6"), "a spinning task was never preempted", text)
    starts = re.findall(r"hello: fpu: started with MXCSR (0x[0-9a-f]+), FCW (0x[0-9a-f]+)\n", text)
    check(starts == [("0x1f80", "0x37f")] * 5, "a task didn't start with the default FPU state", text)
    check(text.count("hello: fpu: sum of 1/k^2 = 1.644924, 2/3 = 0.666667\n") == 5, "floating point", text)


def test_sleep(m, st):
    out = m.run("sleep 200")
    f = re.search(r"slept (\d+) ms \(asked for 200\)", out)
    check(f and 200 <= int(f[1]) <= 205, "sleep 200 took the wrong time", out)


def timer_irqs(m):
    f = re.search(r"^timer irqs\s+(\d+)", m.run("stats"), re.M)
    check(f, "stats shows no timer irqs")
    return int(f[1])


SPUN = r"spun (\d+) ms: timer irqs \+(\d+), context switches \+(\d+)"


def test_tickless(m, st):
    """No periodic tick: the timer goes off only when something is due."""
    # Idle for 300 ms: one interrupt for the sleep's own deadline, and maybe
    # one left over from a slice timer nobody needed in the end (a 100 Hz
    # tick would have given 30).
    n0 = timer_irqs(m)
    m.run("sleep 300")
    n = timer_irqs(m) - n0
    check(1 <= n <= 3, f"{n} timer interrupts during a 300 ms sleep")
    # Busy, with nothing else ready: glaze keeps the CPU throughout (at most
    # one leftover alarm, which finds nothing to do).
    out = m.run("spin 200")
    f = re.search(SPUN, out)
    check(f and int(f[1]) >= 200 and int(f[2]) <= 1 and f[3] == "0", "an uncontested spin was interrupted", out)
    # A key arrives mid-spin, so the console becomes ready: the time-slice
    # timer preempts glaze for it, then glaze finishes. (Backspace on an
    # empty line, so glaze ignores the key afterwards.)
    m.type("spin 400\r")
    m.expect(r"spin 400\n")
    time.sleep(0.15)
    m.type("\x7f")
    f = m.expect(SPUN)
    check(int(f[2]) >= 1 and int(f[3]) >= 2, f"a key during a spin: timer irqs +{f[2]}, switches +{f[3]}")
    m.expect(re.escape(PROMPT))


def test_crash_restarts_glaze(m, st):
    m.type("crash kernel\r")
    m.expect(r"reading kernel memory at 0xffffffff80000000")
    m.expect(r"kiln: task \d+ 'glaze' killed: page fault .*\(protection violation on read at 0xffffffff80000000\)")
    expect_new_glaze_base(m, st, "after a crash", 1)
    check("isolation is broken" not in m.text(), "user mode read kernel memory")
    rows = ps(m)
    check(rows["glaze"][3] == 1, f"glaze restarts = {rows['glaze'][3]}, expected 1")
    check(rows["glaze"][2] == st.glaze_pages, f"glaze has {rows['glaze'][2]} pages after restart, {st.glaze_pages} before")


def test_exit_restarts_glaze(m, st):
    m.type("exit\r")
    m.expect(r"bye \(the kernel will restart me\)")
    expect_new_glaze_base(m, st, "after exit", 2)
