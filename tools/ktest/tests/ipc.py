"""IPC: endpoints and handles, timeouts, the protocols, handle passing and
names, shared memory, pipelines, and servers that restart."""

import collections
import re
import time

from ktest.check import check
from ktest.kiln import MAX_ENDPOINTS, MAX_HANDLES
from ktest.session import PROMPT
from ktest.shell import free_kib, new_handle, ps, raw, since, trace_events


def test_handle_names(m, st):
    """A task finds its handles by name (`handle_find`): the boot manifest
    names a boot task's, its spawner a spawned task's. A copy made at run
    time, or one passed in a message, has no name."""
    want = {"console": "slot 2", "names": "slot 3", "self": "E_NOENT", "arg1": "E_NOENT", "": "E_INVAL",
            "consolex": "E_NOENT", "consol": "E_NOENT"}
    for name, res in want.items():
        out = m.run(f"run hello find {name}")
        check(f"hello: find '{name}': {res}\n" in out, f"find {name!r}: expected {res}", out)
    out = m.run("run +ping +time hello find arg2")
    check("hello: find 'arg2': slot 5\n" in out, "the second handle passed", out)
    # glaze's own: what /etc/init named them, in the order it lists them.
    rows = {name: slot for slot, name in re.findall(r"^\s*(\d+)\s+(\S+)\s", m.run("handles"), re.M)}
    check(rows.get("console") == "1" and rows.get("ping") == "2" and rows.get("vblk") == "19", "glaze's slots", rows)
    copy = new_handle(m, "dup ping call")
    out = m.run("handles")
    check(re.search(rf"^\s*{copy}\s+-\s+client\s", out, re.M), "a copy has a name", out)
    check(raw(m, f"call {copy} ECHO")[0] == "ok", "the copy works")
    check(m.run(f"close {copy}") == "close: ok\n", "close by slot")
    # A handle passed in a message arrives with no name, though glaze's
    # copy has one (ping says which name it got: none, so no args[0]).
    out = m.run("call ping PRINT +console named")
    check("ping: named\n" in out and "PRINT (6): ok" in out and "reply args[0]" not in out, "a passed handle kept its name", out)
    # A handle that came in a message: the name server's answer.
    out = m.run("names get shout")
    f = re.fullmatch(r"names: 'shout' \(pipe\) is in slot (\d+)\n", out)
    check(f, "names get", out)
    check(re.search(rf"^\s*{f[1]}\s+-\s+client\s", m.run("handles"), re.M), "a passed handle has a name", out)
    check(m.run(f"close {f[1]}") == "close: ok\n", "close")
    check(m.run("close nosuch") == "usage: close <slot|name>\n", "close by a name I don't have")


def shm_stat(m):
    f = re.search(r"^shared memory (\d+) objects, (\d+) pages$", m.run("stats"), re.M)
    check(f, "stats has no shared memory line")
    return int(f[1]), int(f[2])


def test_shm(m, st):
    """Memory objects: pages two tasks map at once. A handle shares them,
    read-only without WRITE (writing faults) and not at all without GRANT;
    the pages go when the last handle and mapping do."""
    alive = shm_stat(m)  # diskfs's window, lent to the NVMe driver
    before = free_kib(m)
    out = m.run("shm new 4")
    f = re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", out)
    check(f, "shm new", out)
    rw = int(f[1])
    out = m.run("handles")
    check(re.search(rf"^ *{rw}  -\s+memory  0x00000004 .* grant WRITE REVOKE$", out, re.M), "the memory handle", out)
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    check(re.search(rf"^ *{ro}  -\s+memory  0x00000004 .* grant$", m.run("handles"), re.M), "the read-only copy")
    out = m.run(f"run +{ro} hello shm")
    check("hello: shm: 4 pages, read-only, 0 words differ from the pattern\n" in out, "the child's read-only view", out)
    check(re.search(r"killed: page fault at rip=0x[0-9a-f]+ \(protection violation on write at 0x600000000\)", out)
          and out.endswith("was killed by a fault\n") and "wrote to it" not in out, "a read-only mapping was written", out)
    out = m.run(f"run +{rw} hello shm write")
    check("hello: shm: 4 pages, writable, 0 words differ from the pattern\nhello: shm: marked 4 pages\n" in out
          and out.endswith("exited with 0\n"), "the child's writable view", out)
    check(m.run("shm show") == "shm: 0xc0ffee00 0xc0ffee01 0xc0ffee02 0xc0ffee03\n", "glaze sees what the child wrote")
    out = m.run(f"run +{rw} hello shm unmap")
    check("hello: shm: unmap ok\n" in out and "after unmapping it" not in out
          and "(read of unmapped page at 0x600000000)" in out, "a mapping outlived mem_unmap", out)
    ng = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} WRITE"))[1])
    check(m.run(f"run +{ng} hello shm") == "run: hello: E_PERM\n", "a memory handle without GRANT was passed")
    for h in (ro, ng):
        check(m.run(f"close {h}") == "close: ok\n", "close")
    check(m.run("shm free") == "shm free: unmap ok, close ok\n", "shm free")
    check(shm_stat(m) == alive, "an object outlived its handles and mappings")
    check(free_kib(m) == before, "memory objects leaked")
    out = m.run("shm churn 600", 60)
    f = re.fullmatch(r"shm churn: 600 objects; free frames (\d+) -> (\d+), objects (\d+) -> (\d+)\n", out)
    check(f and f[1] == f[2] and f[3] == f[4] == str(alive[0]), "shm churn", out)
    for pages in (0, 16385):
        check(m.run(f"shm new {pages}") == "shm new: E_INVAL\n", f"an object of {pages} pages")
    out = m.run("run hello hoard")
    check("hello: hoard: made 32, then E_FULL\n" in out and out.endswith("exited with 0\n"), "the per-task quota", out)
    check(shm_stat(m) == alive, "the hoard was left behind")


def mem_pattern(pages, i):
    """ulib's mem_pattern: word i of an object of `pages` pages."""
    return ((i + 1) * 0x9E3779B97F4A7C15 % (1 << 64)) ^ pages


def test_shm_surfaces(m, st):
    """What a display server needs of shared memory: objects of up to 64
    MiB, 32 mappings a task with an unmapped guard after each, mapping part
    of an object, and taking an object back from everyone else."""
    alive = shm_stat(m)
    before = free_kib(m)
    # The largest object, whole, in a child.
    out = m.run("shm new 16384", 120)
    f = re.fullmatch(r"shm: 16384 pages in slot (\d+), mapped at 0x600000000\n", out)
    check(f, "a 64 MiB object", out)
    check(shm_stat(m) == (alive[0] + 1, alive[1] + 16384), "sysinfo counts the big object")
    out = m.run(f"run +{f[1]} hello shm write", 120)
    check("hello: shm: 16384 pages, writable, 0 words differ from the pattern\n" in out
          and out.endswith("exited with 0\n"), "the child's view of 64 MiB", out)
    check(m.run("shm free") == "shm free: unmap ok, close ok\n", "shm free")
    check(free_kib(m) == before, "the big object leaked")
    out = m.run("shm new 4")
    f = re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", out)
    check(f, "shm new", out)
    rw = int(f[1])
    # 31 more mappings of it beside glaze's own, each 4 pages and a 2 MiB
    # guard past the one before.
    out = m.run("shm maps")
    check(out == "shm maps: 31 more, then E_NOSPACE; 0 problems; unmapped 31; the highest ended at 0x603e80000\n",
          "32 mappings", out)
    # Part of an object: the ranges the kernel refuses, then pages 1..3,
    # with the guard right after them.
    out = m.run(f"run +{rw} hello shm part 1 2")
    refused = "".join(f"hello: shm: pages {r}: E_INVAL\n" for r in ("4+1", "0+5", "3+2", "1+18446744073709551615"))
    check(refused in out and "hello: shm: pages 1..3 of 4 at 0x600000000, 0 words differ from the pattern\n" in out
          and "(read of unmapped page at 0x600002000)" in out and "read 0x" not in out, "a partial mapping", out)
    out = m.run(f"run +{rw} hello shm part 3")
    check("hello: shm: pages 3..4 of 4 at 0x600000000, 0 words differ from the pattern\n" in out
          and "(read of unmapped page at 0x600001000)" in out, "a partial mapping to the end", out)
    # Revoke: a job holding a mapping loses it, and its handle and my other
    # copy are revoked; my handle and mapping still work.
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    out = m.run(f"start +{rw} hello shm hold 3000")
    job = re.search(r"start: job (\d+): task \d+ 'hello'\n$", out)
    check(job, "start", out)
    time.sleep(1)  # it maps the object, quietly, and sleeps
    check(m.run("shm revoke") == "shm revoke: took back 1 mapping\n", "revoke")
    out = m.run("handles")
    check(re.search(rf"^ *{rw}  -\s+memory  0x00000004 .* grant WRITE REVOKE$", out, re.M)
          and re.search(rf"^ *{ro}  -\s+memory  0x00000004\s+revoked .* grant$", out, re.M), "the handles after the revoke", out)
    out = m.run(f"wait {job[1]}", 30)
    check("hello: shm: 4 pages, 0 words differed; my handle is revoked\nhello: shm: map E_DEAD, dup E_DEAD\n" in out
          and "(read of unmapped page at 0x600000000)" in out and out.endswith("was killed by a fault\n"),
          "the job after the revoke", out)
    check(m.run(f"run +{ro} hello shm") == "run: hello: E_DEAD\n", "a revoked handle was passed")
    check(m.run(f"dup {ro} grant") == "dup: E_DEAD (0xfffffffffffffffe)\n", "a revoked handle was copied")
    check(m.run("shm revoke") == "shm revoke: took back 0 mappings\n", "revoke again")
    want = "shm: " + " ".join(hex(mem_pattern(4, n * 512 + 1)) for n in range(4)) + "\n"
    check(m.run("shm show") == want, "my own mapping after the revoke")
    check(m.run(f"close {ro}") == "close: ok\n", "close the revoked handle")
    check(m.run("shm free") == "shm free: unmap ok, close ok\n", "shm free")
    check(shm_stat(m) == alive, "an object outlived the revoke")
    check(free_kib(m) == before, "revoking leaked memory")


def test_endpoint_reuse(m, st):
    """Endpoints made at run time take the slots after the boot tasks' (to
    MAX_ENDPOINTS); a dead one's slot is reused once no handle names it, so
    starting and killing services more times than there are slots keeps
    working."""
    before = free_kib(m)
    # A handle to a dead endpoint pins its slot: through all the churn
    # below it must keep naming the dead endpoint, never a new one.
    m.run("serve old pipe filter upper")
    held = re.fullmatch(r"names: 'old' \(pipe\) is in slot (\d+)\n", m.run("names get old"))[1]
    m.run("kill 1")
    n = MAX_ENDPOINTS - 4  # more than the run-time slots
    for i in range(n):
        out = m.run(f"serve s{i} pipe filter upper")
        check(re.search(r"serve: job 1: task \d+ 's\d+'\n$", out), f"serve #{i}", out)
        if i % 20 == 0:
            check(m.run(f"echo n{i} | s{i}") == f"N{i}\n", f"service #{i}")
        # While s{i} runs (perhaps in the old one's task slot, perhaps on a
        # recycled endpoint slot), the held handle still reaches nothing.
        out = m.run(f"call {held} OPEN 500")
        check("E_DEAD" in out, f"with s{i} running, a handle to a dead endpoint didn't fail with E_DEAD", out)
        check("was killed" in m.run("kill 1"), f"kill #{i}")
    check(m.run("names") == f"names: dropped 's{n - 1}': its server is gone\n shout            pipe\n", "names after the churn")
    out = m.run(f"call {held} OPEN")
    check("E_DEAD" in out, "a handle to a dead endpoint came to name a new one", out)
    m.run(f"close {held}")
    check(free_kib(m) == before, "starting services leaked memory")


def test_restart_handles(m, st):
    """The handles a restartable task was given stay references while it
    runs, even once it closes its own copy: through more endpoint churn than
    there are slots, each restart's copy still names the dead endpoint it
    was given, never a live new one in the same slot."""
    before = free_kib(m)
    m.run("serve old pipe filter upper")
    old = re.fullmatch(r"names: 'old' \(pipe\) is in slot (\d+)\n", m.run("names get old"))[1]
    check("was killed" in m.run("kill 1"), "kill old")
    start = len(m.text())
    # It probes, closes its copy, and crashes 500 ms later, over and over
    # (no sooner: that would be a crash loop, which the kernel slows down).
    out = m.run(f"start -r +{old} hello probe 4 500")
    f = re.search(r"start: job (\d+): task \d+ 'hello'\n", out)
    check(f, "start -r hello probe", out)
    job = f[1]
    since(m, start, r"hello: probe 4: E_DEAD")
    m.run(f"close {old}")  # now only the kernel's restart copy names it
    m.run("names")  # drops 'old'
    for i in range(MAX_ENDPOINTS - 8):
        out = m.run(f"serve s{i} pipe filter upper")
        f = re.search(r"serve: job (\d+): task \d+ 's\d+'\n$", out)
        check(f, f"serve #{i}", out)
        # A restart while s{i} is alive (perhaps on a recycled slot).
        start = len(m.text())
        p = since(m, start, r"hello: probe 4: (\w+)\n")
        check(p[1] == "E_DEAD", f"with s{i} running, a restart's handle reached {p[1]}, not its dead endpoint")
        check("was killed" in m.run(f"kill {f[1]}"), f"kill #{i}")
    check("was killed" in m.run(f"kill {job}"), "kill hello")
    m.run("names")
    check(free_kib(m) == before, "leaked memory")


def test_names_restart(m, st):
    """The name server keeps its registrations in its handle table: a
    restart loses them, but init, which WATCHes the name server, registers
    its services again. The services run on throughout."""
    start = len(m.text())
    out = m.run("names crash")
    check("names crash: E_DEAD\n" in out, "names crash", out)  # init's line may come after it
    since(m, start, r"kiln: restarted task \d+ 'names'")
    since(m, start, r"init: registered 'shout' again\n")
    out = m.run("names")
    check(re.fullmatch(r" shout\s+pipe\n", out), "init's registrations after a restart", out)
    check(ps(m)["shout"][1] == "recv-blocked", "shout died with the name server")
    check(m.run("echo again | shout") == "AGAIN\n", "shout, found again")
    out = m.run("serve shout pipe filter upper")
    check("registering 'shout': E_EXIST" in out, "registering a name init registered again", out)
    m.run("kill " + re.search(r"serve: job (\d+)", out)[1])


def test_handles(m, st):
    """glaze boots holding exactly the handles /etc/init gives it, each with
    the name glaze finds it by."""
    out = m.run("handles")
    rows = {}
    for line in out.splitlines():
        f = re.match(r"\s*(\d+)\s+(\S+)\s+(\w+)\s+('[^']*'|0x[0-9a-f]+)\s+(\w+)\s+(\S+)\s+(\d+)\s*(.*)$", line)
        if f:
            check(f[2] not in rows, f"two handles are called {f[2]!r}", out)
            rows[f[2]] = (f[3], f[4], f[5], f[6], int(f[7]), f[8].split())
    # An endpoint's epoch counts its owner's restarts (0 for a driver that
    # isn't running: user mode, tools/um_test.py, has no devices).
    restarts = collections.defaultdict(int, {name: row[3] for name, row in ps(m).items()})
    want = {
        "console": ("client", "'glaze'", "console", "ready", restarts["console"], ["call", "grant", "trace", "POWER"]),
        "ping": ("client", "'glaze'", "ping", "idle", restarts["ping"], ["send", "call", "grant", "trace"]),
        "self": ("owner", "0x00000000", "glaze", "-", restarts["glaze"], ["recv", "mint"]),
    }
    for name in ("upper", "rev", "grep", "wc"):
        want[name] = ("client", "'glaze'", "pipe", "idle", restarts[name], ["call", "grant", "trace", "WIRE"])
    want["wasm"] = ("client", "'glaze'", "wasm", getattr(st, "wasm_state", "empty"), restarts["wasm"], ["call", "grant", "trace"])
    want["edu"] = ("client", "'glaze'", "edu", "ready", restarts["edu"], ["call", "trace"])
    want["usb"] = ("client", "'glaze'", "usb", "ready", restarts["xhci"], ["call", "trace"])
    want["acpi"] = ("client", "'glaze'", "acpi", "ready", restarts["acpi"], ["call", "grant", "trace", "POWER"])  # grant: for the shell's power off
    # The root directory: its badge is the root's inode number, 1.
    want["fs"] = ("client", "0x00000001", "fs", "ready", restarts["fs"], ["call", "grant", "trace", "WRITE"])
    # The ramdisk, read-only.
    want["block"] = ("client", "'glaze'", "block", "ready", restarts["ramdisk"], ["call", "trace"])
    # The NVMe disk, through a protocol that has no way to write.
    want["disk"] = ("client", "'glaze'", "disk", "ready", restarts["nvme"], ["call", "trace"])
    # The name server: glaze may register, and pass what it looks up on.
    want["names"] = ("client", "'glaze'", "names", "ready", restarts["names"], ["call", "grant", "trace", "REGISTER"])
    # The disk volume's root directory (/disk).
    want["diskfs"] = ("client", "0x00000001", "fs", "ready", restarts["diskfs"], ["call", "grant", "trace", "WRITE"])
    # The virtio entropy driver.
    want["rng"] = ("client", "'glaze'", "rng", "ready", restarts["rng"], ["call", "grant", "trace"])
    # The time service, which glaze may set.
    want["time"] = ("client", "'glaze'", "time", "ready", restarts["time"], ["call", "grant", "trace", "SET"])
    # The virtio disk, as the NVMe one.
    want["vblk"] = ("client", "'glaze'", "disk", "ready", restarts["vblk"], ["call", "trace"])
    # The input server: glaze may subscribe, not feed.
    want["input"] = ("client", "'glaze'", "input", "ready", restarts["input"], ["call", "trace"])
    # The display server: glaze may turn it on and off, and pass it to
    # clients (`run +display demo`).
    want["display"] = ("client", "'glaze'", "display", "ready", restarts["display"], ["call", "grant", "trace", "SHOW"])
    # The network server: glaze may pass it on (`run +net fetch`).
    want["net"] = ("client", "'glaze'", "net", "ready", restarts["net"], ["call", "grant", "trace"])
    check(msg="glaze's handles", output=out, got=rows, want=want)


def test_ping_ipc(m, st):
    out = m.run("ping 5000", timeout=60)
    f = re.search(r"5000 round trips to the ping server in ~\d+ ms: (\d+) cycles per call\+reply", out)
    check(f, "ping did not complete 5000 round trips", out)
    st.info.append(f"ping: {f[1]} cycles per call+reply")


def elapsed(out, what):
    f = re.search(rf"{re.escape(what)}\s+(timed out|failed|returned) after (\d+) ms \(result (0x[0-9a-f]+)\)", out)
    check(f, f"no result for {what!r}", out)
    return f[1], int(f[2]), int(f[3], 16)


def test_syscall_preserves_registers(m, st):
    out = m.run("regs 20000", timeout=60)
    check("regs: 20000 system calls preserved all 12 registers" in out, "a system call changed a register", out)


def test_ipc_timeouts(m, st):
    out = m.run("timeout")
    E_TIMEOUT = (1 << 64) - 6
    for what, ms in (("recv on my endpoint, 50 ms timeout:", 50), ("call with no reply, 100 ms timeout:", 100)):
        res, t, code = elapsed(out, what)
        check(res == "timed out" and code == E_TIMEOUT, f"{what} {res} with {code:#x}", out)
        # At least the timeout, and (with a one-shot timer set for the
        # deadline itself, not the next tick) barely more.
        check(ms <= t <= ms + 5, f"{what} took {t} ms", out)
    res, t, code = elapsed(out, "recv poll (0 ms):")
    check(res == "timed out" and t <= 1, f"recv poll: {res} after {t} ms", out)
    check("ping server still answers: yes" in out, "ping server broken after a timed-out call", out)
    check("ping handle after the dropped call: uncertain" in out, "a delivered, unanswered call left the state known", out)
    check("ping handle after RESET: idle" in out, "RESET did not bring the ping handle back to idle", out)
    rows = ps(m)
    check(rows["ping"][1] == "recv-blocked", f"ping server is {rows['ping'][1]}")


def test_protocols(m, st):
    steps = [
        # The console's protocol has no label 99. If the console had seen it,
        # it would have answered E_INVAL.
        ("call console 99", "E_PROTOCOL", "ready"),
        ("call ping END", "E_PROTOCOL", "idle"),  # END while idle
        ("send ping BEGIN", "E_PROTOCOL", "idle"),  # BEGIN must be a call
        ("call ping BEGIN", "ok", "session"),
        ("call ping BEGIN", "E_PROTOCOL", "session"),
        ("call ping ECHO", "ok", "session"),
        ("call ping END", "ok", "idle"),
        # A call that times out after the server took it leaves the state
        # unknown: only rules for any state (ECHO, DROP, RESET) match.
        ("call ping BEGIN", "ok", "session"),
        ("call ping DROP 50", "E_TIMEOUT", "uncertain"),
        ("call ping END", "E_PROTOCOL", "uncertain"),
        ("call ping BEGIN", "E_PROTOCOL", "uncertain"),
        ("call ping ECHO", "ok", "uncertain"),
        ("call ping RESET", "ok", "idle"),
        ("call ping BEGIN", "ok", "session"),
        ("call ping END", "ok", "idle"),
        ("call self 1", "E_BADHANDLE", "-"),  # an owner handle can't call
        ("call 31 1", None, None),
        ("call nosuch 1", None, None),
    ]
    for cmd, want_res, want_state in steps:
        if want_res is None:
            out = m.run(cmd)
            check(out in ("call: no handle in slot 31\n", "call: no handle 'nosuch'\n"), f"{cmd!r} found a handle", out)
            continue
        res, state = raw(m, cmd)
        check(msg=repr(cmd), got={"result": res, "state": state}, want={"result": want_res, "state": want_state})
    rows = ps(m)
    check(rows["ping"][1] == "recv-blocked" and rows["ping"][3] == 0, f"ping server is unwell: {rows['ping']}")


def handle_rows(m):
    out = m.run("handles")
    rows = {}
    for line in out.splitlines():
        f = re.match(r"\s*(\d+)\s+(\S+)\s+(\w+)\s+('[^']*'|0x[0-9a-f]+)\s+(\w+)\s+(\S+)\s+(\d+)\s*(.*)$", line)
        if f:
            rows[int(f[1])] = (f[3], f[4], f[5], f[8].split())
    return rows


def test_handle_passing(m, st):
    # A copy of the console handle without POWER can't power off: the
    # kernel refuses (E_PERM) and the console never hears of it.
    nopower = new_handle(m, "dup console call grant")
    check(raw(m, f"call {nopower} POWEROFF") == ("E_PERM", "ready"), "poweroff without POWER was not refused")
    # Rights only shrink: asking for POWER back gives a copy without it.
    again = new_handle(m, f"dup {nopower} call grant POWER")
    check(handle_rows(m)[again][3] == ["call", "grant"], f"dup added rights: {handle_rows(m)[again]}")
    m.run(f"close {again}")

    # glaze passes ping the POWER-less console handle; ping writes through it.
    out = m.run(f"call ping PRINT +{nopower} hello from ping")
    check(re.search(r"^ping: hello from ping$", out, re.M), "ping did not write through the passed handle", out)
    check(": ok (0x0)" in out, "PRINT failed", out)
    check(nopower in handle_rows(m), "passing a handle took it away from glaze")

    # Passing needs GRANT on the handle passed, and only client handles pass.
    nogrant = new_handle(m, "dup console call")
    out = m.run(f"call ping PRINT +{nogrant} should not appear")
    check(": E_PERM" in out and "ping: should" not in out, "a handle without GRANT was passed", out)
    check(raw(m, "call ping PRINT +self owner")[0] == "E_BADHANDLE", "an owner handle was passed")
    check(raw(m, "call ping PRINT +31 empty")[0] == "E_BADHANDLE", "an empty slot was passed")

    # Fill ping's table, two passed handles at a time. Each call also needs a
    # slot for its reply handle, so with MAX_HANDLES - 2 free slots (less
    # slot 0 and ping's own endpoint; 62 by default) 30 calls fit and the
    # 31st fails as a whole.
    free = MAX_HANDLES - 2
    expect = (free - 1) // 2 * 2
    kept = 0
    for i in range(expect // 2 + 5):
        out = m.run("call ping KEEP +ping +ping")
        if ": E_NOSPACE" in out:
            break
        f = re.search(r"reply args\[0\] = (\d+)", out)
        check(f and int(f[1]) == kept + 2, f"KEEP #{i + 1}", out)
        kept += 2
    check(kept == expect, f"ping's table took {kept} passed handles before E_NOSPACE, expected {expect}")
    # Nothing was half-passed: one handle (two slots with the reply) still fits.
    out = m.run("call ping KEEP +ping")
    check(f"reply args[0] = {expect + 1}" in out, "a failed message left a handle behind", out)
    out = m.run("call ping FREE")
    check(f"reply args[0] = {expect + 1}" in out, "FREE", out)

    # Minting: the owner of glaze's endpoint makes a badged client handle.
    visitor = new_handle(m, "mint self visitor call")
    check(handle_rows(m)[visitor] == ("client", "'visitor'", "glaze", ["call"]), f"minted {handle_rows(m)[visitor]}")
    for cmd, err in (("mint 3 1 recv", "E_INVAL"), ("mint 1 x call", "E_BADHANDLE"),
                     (f"mint 3 {1 << 63} call", "E_INVAL"), (f"dup 3 call", "E_BADHANDLE")):
        out = m.run(cmd)
        check(f": {err}" in out, f"{cmd!r} should fail with {err}", out)

    for h in (nopower, nogrant, visitor):
        m.run(f"close {h}")
    test_handles(m, st)  # back to the boot handles
    rows = ps(m)
    check(rows["ping"][1] == "recv-blocked" and rows["console"][1] in st.console_states, f"a server is stuck: {rows}")


def test_ipc_after_restarts(m, st):
    # The new glaze instance can still talk to the console and ping servers.
    out = m.run("ping 100")
    check("100 round trips" in out, "ping failed after glaze restarts", out)
    rows = ps(m)
    check(rows["console"][3] == 0 and rows["ping"][3] == 0, f"a server restarted: {rows}")
    test_handles(m, st)  # a restarted glaze gets the same handles back


def test_ping_restart(m, st):
    """A server crash doesn't cut its clients off: the endpoint survives."""
    free = free_kib(m)
    check(raw(m, "call ping BEGIN") == ("ok", "session"), "BEGIN")
    # glaze was waiting for the reply when ping died: E_DEAD, and since ping
    # took the call, glaze can't know whether it acted on it.
    out = m.run("call ping CRASH")
    check(re.search(r"kiln: task \d+ 'ping' killed: page fault", out), "ping did not crash", out)
    f = re.search(r": (\w+) \(0x[0-9a-f]+\), state now (\S+)", out)
    check(f and (f[1], f[2]) == ("E_DEAD", "uncertain"), "a call to a crashing server", out)
    # The same handle reaches the new instance (a call made before the
    # restart finishes waits for it).
    check(raw(m, "call ping ECHO") == ("ok", "uncertain"), "ECHO after the restart")
    check(re.search(r"kiln: restarted task \d+ 'ping'", m.text()), "ping was not restarted")
    check(raw(m, "call ping END")[0] == "E_PROTOCOL", "END from the uncertain state")
    check(raw(m, "call ping RESET") == ("ok", "idle"), "RESET after the restart")
    out = m.run("ping 1000", timeout=60)
    check("1000 round trips" in out, "ping failed after the ping server restarted", out)
    rows = ps(m)
    check(rows["ping"][3] == 1 and rows["ping"][1] == "recv-blocked", f"ping: {rows['ping']}")
    check(rows["console"][3] == 0, f"the console restarted: {rows['console']}")
    test_handles(m, st)  # ping's endpoint is now at epoch 1
    after = free_kib(m)
    check(after == free, f"free memory {after} KiB after ping restarted, {free} KiB before")


def test_pipelines(m, st):
    """glaze chains filter servers like Unix pipes: a command's output goes
    through each stage by IPC and ends at the console. The pipe protocol and
    the WIRE right are enforced by the kernel, and errors come back up."""
    free = free_kib(m)
    out = m.run("echo hello kiln world | upper")
    check(out == "HELLO KILN WORLD\n", "echo | upper", out)
    out = m.run("echo hello kiln world | rev | upper | console")
    check(out == "DLROW NLIK OLLEH\n", "echo | rev | upper | console", out)

    # Any command is a source; grep takes an argument; wc counts at the end.
    # (The tasks without privileges: what ps shows of the console's state
    # may differ from one run to the next; see State.console_states.)
    plain = [l for l in m.run("ps").splitlines() if "----" in l]
    out = m.run("ps | grep ---- | wc")
    f = re.fullmatch(r"\s*(\d+)\s+(\d+)\s+(\d+)\n", out)
    check(f, "ps | grep | wc printed no counts", out)
    words = sum(len(l.split()) for l in plain)
    check(int(f[3]) > 0, f"wc counted {f.groups()}", out,
          got={"lines": int(f[1]), "words": int(f[2])}, want={"lines": len(plain), "words": words})
    out = m.run("help | grep pipe")
    check(out and all("pipe" in l for l in out.splitlines()), "help | grep pipe", out)

    # The keyboard as a source.
    m.type("cat | rev | upper\r")
    m.expect(r"\^C to end\)\n")
    m.type("hello there\r")
    m.expect(r"EREHT OLLEH\n")
    m.type("\x03")
    m.expect(re.escape(PROMPT))

    for cmd, msg in (("echo a | ping", "'ping' is not a filter"), ("echo a | upper | upper", "each filter can appear once"),
                     ("| upper", "usage")):
        out = m.run(cmd)
        check(msg in out, f"{cmd!r} should say {msg!r}", out)

    # The kernel enforces the stream's order, and only WIRE may connect.
    check(raw(m, "call upper DATA") == ("E_PROTOCOL", "idle"), "DATA before OPEN")
    # END let go of the downstream, so OPEN finds the filter unconnected.
    check(raw(m, "call upper OPEN") == ("E_INVAL", "idle"), "OPEN after the pipelines ended")
    nowire = new_handle(m, "dup rev call grant")
    check(raw(m, f"call {nowire} CONNECT +console") == ("E_PERM", "idle"), "CONNECT without WIRE")
    m.run(f"close {nowire}")

    # An error downstream comes back up: upper writes to an endpoint whose
    # protocol takes nothing, so its DATA call fails with that error.
    sink = new_handle(m, "mint self sink call grant")
    check(raw(m, f"call upper CONNECT +{sink}") == ("ok", "idle"), "CONNECT to a sink")
    check(raw(m, "call upper OPEN") == ("ok", "streaming"), "OPEN")
    check(raw(m, "call upper DATA hi") == ("E_PROTOCOL", "streaming"), "the downstream error did not come back")
    check(raw(m, "call upper END") == ("ok", "idle"), "END")
    m.run(f"close {sink}")

    # The trace shows the chain: wiring from the end, OPEN and END passed on,
    # DATA nested call within call down to the console.
    out = m.run("trace echo hi | upper | rev")
    check(out.startswith("IH\n"), "trace echo hi | upper | rev", out)
    evs = [(a, v, r.split("  ")[0]) for _, a, v, r in trace_events(out)]
    order = [("glaze", "call", "rev CONNECT"), ("glaze", "call", "upper CONNECT"), ("glaze", "call", "upper OPEN"),
             ("upper", "call", "rev OPEN"), ("upper", "call", "rev DATA"), ("rev", "call", "console WRITE"),
             ("glaze", "call", "upper END"), ("upper", "call", "rev END")]
    pos = [evs.index(e) if e in evs else -1 for e in order]
    check(-1 not in pos and pos == sorted(pos), f"pipeline trace order: {list(zip(order, pos))}", out)

    # Stages let go of their handles: many pipelines in a row still work.
    for i in range(40):
        out = m.run("echo x | rev | upper")
        check(out == "X\n", f"pipeline {i}", out)
    test_handles(m, st)
    after = free_kib(m)
    check(after == free, f"free memory {after} KiB after the pipelines, {free} KiB before")


EVENTS = r"events: in (\d+) ms: (\d+) timer messages \((\d+) ticks\), (\d+) notifications \(bits (0x[0-9a-f]+)\), (\d+) others\n"


def test_events(m, st):
    """One endpoint, one wait, several sources: its timer, notifications a
    child posts, and nothing else. Ticks a slow receiver missed arrive
    counted in one message; notifications never block the sender, and
    their bits add up."""
    before = free_kib(m)
    out = m.run("events new")
    f = re.fullmatch(r"events: endpoint in slot (\d+), a send-only client handle in slot (\d+)\n", out)
    check(f, "events new", out)
    client = int(f[2])
    # The timer alone: every 10 ms for 200 ms.
    out = m.run("events wait 200 10")
    f = re.fullmatch(EVENTS, out)
    check(f, "events wait", out)
    ms, timers, ticks = int(f[1]), int(f[2]), int(f[3])
    check(18 <= ticks <= 21 and 1 <= timers <= ticks, f"a 10 ms timer over {ms} ms", out)
    check(msg="nothing else came", got={"notifications": f[4], "bits": f[5], "others": f[6]},
          want={"notifications": "0", "bits": "0x0", "others": "0"})
    # A receiver that falls behind gets the ticks it missed in one message.
    out = m.run("events late 100 5")
    f = re.fullmatch(EVENTS, out)
    check(f and f[2] == "1" and 18 <= int(f[3]) <= 21, "100 ms of 5 ms ticks, received late", out)
    # A child notifies four times, 30 ms apart, while the timer ticks.
    out = m.run(f"start +{client} hello notify 4 30")
    job = re.search(r"start: job (\d+): task \d+ 'hello'\n$", out)
    check(job, "start the notifier", out)
    # (The child prints to the console too, in the middle of glaze's output.)
    out = m.run("events wait 300 10")
    f = re.search("^" + EVENTS, out, re.M)
    check(f, "events wait with a notifier", out)
    check(int(f[3]) >= 25 and 1 <= int(f[4]) <= 4, "ticks and notifications together", out)
    check(msg="the notifier's bits", got={"bits": f[5], "others": f[6]}, want={"bits": "0xf", "others": "0"})
    waited = m.run(f"wait {job[1]}")
    check("hello: notified 4 times\n" in out + waited and waited.endswith("exited with 0\n"), "the notifier", out + waited)
    # The timer is off once `events wait` is done: nothing comes after it.
    out = m.run("events wait 50")
    check(re.fullmatch(EVENTS, out) and " 0 timer messages (0 ticks), 0 notifications" in out, "a disarmed timer", out)
    # Notifying needs SEND.
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {client} grant"))[1])
    out = m.run(f"run +{ro} hello notify 1 0")
    check("hello: notify 0: E_PERM\n" in out, "a notification without SEND", out)
    m.run(f"close {ro}")
    check(m.run("events free") == "events: freed\n", "events free")
    check(free_kib(m) == before, "events leaked memory")
