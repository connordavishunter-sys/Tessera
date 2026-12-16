"""The shell itself: line editing, help, the screen, `ps` and `stats`."""

import re

from ktest.check import check
from ktest.kiln import BOOT_PRIVILEGES, BOOT_TASKS, INIT_SERVICES, INIT_SPAWNERS
from ktest.screen import check_screen
from ktest.session import PROMPT
from ktest.shell import free_kib, ps


def test_echo(m, st):
    out = m.run("echo hello   kiln world")
    check(out == "hello kiln world\n", "echo output wrong", out)


def test_unknown_command(m, st):
    out = m.run("frobnicate")
    check("frobnicate: command not found" in out, "no 'command not found'", out)


def test_ctrl_c_cancels_line(m, st):
    m.type("echo never\x03")
    m.expect(r"\^C\n")
    m.expect(re.escape(PROMPT))
    out = m.run("echo after")
    check(out == "after\n", "line after ^C wrong", out)


def test_help(m, st):
    out = m.run("help")
    for cmd in ("echo", "cat", "ps", "stats", "ping", "handles", "trace", "wasm", "crash", "exit", "poweroff"):
        check(re.search(rf"^\s+{cmd}\b", out, re.M), f"help does not list '{cmd}'", out)


def tids_in(ranges):
    """The task numbers in a boot log list like "1-4, 11"."""
    tids = set()
    for part in ranges.split(", "):
        a, _, b = part.partition("-")
        tids.update(range(int(a), int(b or a) + 1))
    return tids


def check_task_layout(m, rows):
    """The boot tasks are tasks 1, 2, ... in the boot manifest's order, and
    init's services follow in /etc/init's order; the boot log's "started
    tasks" lines name every boot task's number once, and each task they
    list is one of its line's."""
    check(sorted(BOOT_PRIVILEGES) == sorted(BOOT_TASKS), "the manifest's privileges", BOOT_PRIVILEGES)
    for i, name in enumerate(BOOT_TASKS):
        if name in rows:
            check(rows[name][0] == i + 1, f"boot task '{name}' is task {rows[name][0]}, expected {i + 1}")
            check(rows[name][5] == BOOT_PRIVILEGES[name], f"boot task '{name}' has privileges {rows[name][5]}, the manifest {BOOT_PRIVILEGES[name]}")
    for i, name in enumerate(INIT_SERVICES):
        check(name in rows and rows[name][0] == len(BOOT_TASKS) + 1 + i,
              f"'{name}' is not task {len(BOOT_TASKS) + 1 + i}: {rows.get(name)}")
        want = "---s" if name in INIT_SPAWNERS else "----"
        check(rows[name][5] == want, f"'{name}' has privileges {rows[name][5]}, expected {want}")
    check(rows["idle"][5] == "----", f"idle has privileges {rows['idle'][5]}")
    lines = re.findall(r"kiln: started tasks ([\d, -]+?)((?: '\w+' at 0x[0-9a-f]+)*)\n", m.text())
    check(len(lines) == 2, "two lines of boot tasks", lines)
    listed = []
    for ranges, names in lines:
        tids = tids_in(ranges)
        listed += sorted(tids)
        for name in re.findall(r"'(\w+)'", names):
            check(rows[name][0] in tids, f"'{name}' (task {rows[name][0]}) is on the line for tasks {ranges}")
    check(sorted(listed) == list(range(1, len(BOOT_TASKS) + 1)), f"the boot log lists tasks {listed}")


def test_ps(m, st):
    rows = ps(m)
    check_task_layout(m, rows)
    expect = {
        "idle": (0, "ready"),
        # The boot tasks: drivers and servers, and init.
        "console": "recv-blocked",
        "names": "recv-blocked",
        "init": "reply-blocked",  # in its WATCH of the name server
        "diskfs": "recv-blocked",
        "rng": "recv-blocked",
        "vblk": "recv-blocked",
        # Spawned by init, from the initial ramdisk, as /etc/init lists them.
        "ping": "recv-blocked",
        "upper": "recv-blocked",
        "wc": "recv-blocked",
        "wasm": "recv-blocked",
        "shout": "recv-blocked",
        "time": "recv-blocked",
        "glaze": "running",
    }
    check(rows["idle"][:2] == (0, "ready"), f"idle is {rows['idle'][:2]}")
    del expect["idle"]
    for name, state in expect.items():
        check(name in rows, f"ps has no '{name}' row: {rows}")
        ok = rows[name][1] in st.console_states if name == "console" else rows[name][1] == state
        check(ok, f"ps '{name}' is {rows[name][1]}, expected {state}")
        check(rows[name][3] == 0, f"'{name}' already restarted {rows[name][3]} times")
    st.glaze_pages = rows["glaze"][2]


def test_stats(m, st):
    st.free_at_boot = free_kib(m)
    out = m.run("stats")
    for key in ("uptime", "ctx switches", "ipc messages", "syscalls"):
        check(re.search(rf"^{key}\s+\d", out, re.M), f"stats has no '{key}'", out)
    check(st.free_at_boot > 0, "no free memory reported")


def test_screen(m, st):
    """The framebuffer shows what the terminal model says, after a clear,
    after scrolling (only changed cells are redrawn), and with the cursor."""
    m.run("clear")
    cells = check_screen(m, st, "after clear")
    check("".join(cells[0]).startswith("kiln> "), "the prompt is not on the first row after clear")
    for i in range(60):  # 3 lines each: more than a 50-row screen
        m.run(f"echo screen-line-{i:02} the quick brown fox jumps over the lazy dog")
    cells = check_screen(m, st, "after scrolling")
    text = ["".join(r).rstrip() for r in cells]
    check(any("screen-line-59" in t for t in text), "the last line is not on screen")
    check(not any("screen-line-00 " in t for t in text), "the screen did not scroll")
