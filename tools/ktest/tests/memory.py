"""Memory and protection: load addresses, the heap, NX and W^X, and no
leaks across restarts."""

import re

from ktest.check import check
from ktest.kiln import IMAGE_LIMIT, USER_BASE
from ktest.session import PROMPT
from ktest.shell import expect_new_glaze_base, free_kib, glaze_base, in_glaze, ps


def test_load_bases(m, st):
    """Every task's image is at its own random page-aligned base, and the
    program really runs there."""
    rows = ps(m)
    bases = {name: row[4] for name, row in rows.items() if name != "idle"}
    for name, base in bases.items():
        check(base % 4096 == 0, f"'{name}' base {base:#x} is not page-aligned")
        check(USER_BASE <= base and base + rows[name][2] * 4096 <= IMAGE_LIMIT + 256 * 4096,
              f"'{name}' base {base:#x} is outside the image area")
    for name, base in st.boot_bases.items():
        check(bases[name] == base, f"ps shows '{name}' at {bases[name]:#x}, the kernel log {base:#x}")
    # Eight tasks (four running the same program) in ~500,000 slots: a
    # repeat would mean the bases aren't random.
    check(len(set(bases.values())) == len(bases), f"two tasks share a base: {bases}")
    check(USER_BASE not in bases.values(), f"a task is at the link address: {bases}")
    check(glaze_base(m) == bases["glaze"], f"glaze sees itself at {glaze_base(m):#x}, ps at {bases['glaze']:#x}")
    st.glaze_base = bases["glaze"]


def test_heap(m, st):
    """Programs have a heap (`alloc`): a vector of 100000, strings, a map
    and thousands of boxes of random sizes, all checked and dropped; the
    second pass reuses the first's memory; the kernel gets it all back when
    the task ends. Asking for more than a task may have: `try_reserve`
    refuses, a plain allocation panics, and the task ends with status 101."""
    m.run("run hello")  # glaze's buffer for loading programs: made the first time
    before = free_kib(m)
    out = m.run("run hello heap", timeout=60)
    passes = re.findall(r"hello: heap: pass (\d): (.+?); (\d+) bytes in use, (\d+) KiB from the kernel, "
                        r"peak (\d+) KiB, (\d+) allocations, (\d+) frees\n", out)
    check(len(passes) == 2, "two passes", out)
    for p in passes:
        check(p[1] == "all there", f"pass {p[0]}: what was stored came back wrong", out)
        check(p[2] == "0", f"pass {p[0]}: bytes left in use", out)
        check(p[5] == p[6], f"pass {p[0]}: allocations and frees differ", out)
    check(int(passes[0][3]) >= int(passes[0][4]) > 1000, "the peak", out)
    check(passes[1][3] == passes[0][3], "the second pass took more memory from the kernel", out)
    check(re.search(r"run: task \d+ 'hello' exited with 0\n$", out), "exit status", out)
    check(free_kib(m) == before, "the heap's memory wasn't freed with the task")
    out = m.run("run hello heap oom", timeout=30)
    check("hello: heap: try_reserve of 128 MiB: refused\n" in out, "try_reserve", out)
    check(re.search(r"panic: panicked at .+\nmemory allocation of 134217728 bytes failed\n", out), "the panic", out)
    check("got" not in out and re.search(r"run: task \d+ 'hello' exited with 101\n$", out), "a panic's exit status", out)
    check(free_kib(m) == before, "leaked memory")


def test_nx_stack(m, st):
    m.type("crash nx\r")
    m.expect(r"jumping to code on the stack at 0x7fff")
    m.expect(r"kiln: task \d+ 'glaze' killed: page fault at rip=0x7fff[0-9a-f]+ \(instruction fetch from non-executable page")
    expect_new_glaze_base(m, st, "after an NX fault", 3)
    check("NX is not enforced" not in m.text(), "user code ran from the stack")


def test_wx_text(m, st):
    m.type("crash wx\r")
    f = m.expect(r"writing to my own code at 0x([0-9a-f]+)\.\.\.")
    check(in_glaze(st, int(f[1], 16)), f"glaze's code at {f[1]} is outside its image at {st.glaze_base:#x}")
    m.expect(rf"kiln: task \d+ 'glaze' killed: page fault .*\(protection violation on write at 0x{f[1]}\)")
    expect_new_glaze_base(m, st, "after a W^X fault", 4)
    check("text is writable" not in m.text(), "user code wrote to its own text")


def nx_image_data(m, st, kind, what, restart):
    """Data in the image (read-only or writable) is mapped without execute
    permission."""
    m.type(f"crash {kind}\r")
    f = m.expect(rf"jumping to {what} data at 0x([0-9a-f]+)\.\.\.")
    check(in_glaze(st, int(f[1], 16)), f"glaze's {what} data at {f[1]} is outside its image at {st.glaze_base:#x}")
    m.expect(rf"kiln: task \d+ 'glaze' killed: page fault at rip=0x{f[1]} \(instruction fetch from non-executable page")
    expect_new_glaze_base(m, st, f"after an NX fault in {what} data", restart)
    check("it is executable" not in m.text(), f"user code ran from {what} data")


def test_nx_rodata(m, st):
    nx_image_data(m, st, "rodata", "read-only", 5)


def test_nx_data(m, st):
    nx_image_data(m, st, "data", "writable", 6)


def test_int80_is_gone(m, st):
    # Every system call so far went through `syscall`; the old `int 0x80`
    # gate must no longer be reachable from user mode (#GP, error = vector*8+2).
    m.type("crash int80\r")
    f = m.expect(r"kiln: task \d+ 'glaze' killed: general protection fault at rip=0x([0-9a-f]+) \(error code 0x402\)")
    check(in_glaze(st, int(f[1], 16)), f"the fault at rip={f[1]} is outside glaze's image at {st.glaze_base:#x}")
    expect_new_glaze_base(m, st, "after int 0x80", 7)
    check("int 0x80 still works" not in m.text(), "int 0x80 still enters the kernel")


def test_no_leak_across_restarts(m, st):
    for _ in range(3):
        m.type("crash\r")
        m.expect(r"\[glaze restarted by the kernel, restart #\d+\]")
        m.expect(re.escape(PROMPT))
    free = free_kib(m)
    check(free == st.free_at_boot, f"free memory {free} KiB after 8 restarts, {st.free_at_boot} KiB at boot")
