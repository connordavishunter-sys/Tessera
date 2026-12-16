"""The file system service on the ramdisk: files, redirection, confinement,
restarts, the cleaner and the trace."""

import calendar
import os
import re
import time

from ktest.check import check
from ktest.kiln import INITRD_DIRS, INITRD_ETC, INITRD_FONTS, INITRD_PROGRAMS, RAMDISK_MIB, RAMDISK_SEGMENTS
from ktest.shell import since


def fs_info(m, cmd="fs"):
    """`fs` (or `fs disk`), as {field: value}: segs, free, head, seq,
    checkpoint, since (chunks since it), live, files, bytes, dirs, nodes,
    next_ino, chunks, checkpoints, cleaned, adopted (ramdisk restarts), and
    the mount line."""
    out = m.run(cmd)
    f = {}
    for rx, keys in (
        (r"(\d+) segments, (\d+) free", ["segs", "free"]),
        (r"log:\s+head at block (\d+), chunk (\d+); checkpoint (\d+), (\d+) chunks since; (\d+) blocks live",
         ["head", "seq", "checkpoint", "since", "live"]),
        (r"contents: (\d+) files? \((\d+) bytes\), (\d+) director(?:y|ies); (\d+) of 4096 nodes; next inode (\d+)",
         ["files", "bytes", "dirs", "nodes", "next_ino"]),
        (r"since:\s+(\d+) chunks, (\d+) checkpoints, (\d+) segments cleaned", ["chunks", "checkpoints", "cleaned"]),
    ):
        g = re.search(rx, out)
        check(g, f"fs report has no match for {rx!r}", out)
        f.update(zip(keys, map(int, g.groups())))
    g = re.search(r"(\d+) ramdisk restarts", out)
    f["adopted"] = int(g[1]) if g else 0
    g = re.search(r"mount:\s+(.*)", out)
    f["mount"] = g[1] if g else ""
    return f


def fs_crash(m):
    """Crash the fs server; returns how many chunks the new one replayed,
    and its mount line's summary."""
    start = len(m.text())
    out = m.run("fs crash")
    check("fs crash: E_DEAD" in out, "fs crash", out)
    since(m, start, r"kiln: restarted task \d+ 'fs'")
    return since(m, start, r"fs: mounted: replayed (\d+) chunks in \d+ us: (.*)\n")


def test_fs(m, st):
    """Files and directories on the volume the initial ramdisk holds: make,
    write (redirects), append, read, list, stat, remove, and the errors."""
    i = fs_info(m)
    # The programs init starts and hello in /bin, /etc/init and /etc/apps,
    # and the fonts, as the build put them.
    files = [f"build/kx/{p}.kx" for p in INITRD_PROGRAMS] + list(INITRD_ETC) + list(INITRD_FONTS)
    sizes = sum(os.path.getsize(f) for f in files)
    check(i["mount"].startswith("replayed 0 chunks"), f"not the initial ramdisk's volume (which ends with a checkpoint): {i['mount']}",
          got={k: i[k] for k in ("files", "dirs", "bytes", "next_ino")},
          want={"files": len(files), "dirs": INITRD_DIRS, "bytes": sizes, "next_ino": len(files) + INITRD_DIRS + 2})
    m.run("mkdir docs")
    m.run("echo hello world > docs/a.txt")
    m.run("echo second line >> docs/a.txt")
    out = m.run("cat docs/a.txt")
    check(out == "hello world\nsecond line\n", "cat shows the wrong contents", out)
    m.run("mkdir docs/sub")
    out = m.run("ls docs")
    check(re.search(r"^\s+24  a\.txt\n\s+dir  sub/\n$", out), "ls lists the wrong entries", out)
    out = m.run("ls")
    check(re.fullmatch(r"\s+dir  bin/\n\s+dir  etc/\n\s+dir  fonts/\n\s+dir  docs/\n", out), "ls / lists the wrong entries", out)
    out = m.run("stat docs/a.txt")
    check(re.fullmatch(r"docs/a\.txt: file, 24 bytes, inode (\d+), changed [-\d :]+\n", out), "stat", out)
    out = m.run("stat docs")
    check(re.fullmatch(rf"docs: directory, 2 entries, inode {len(files) + INITRD_DIRS + 2}, changed [-\d :]+\n", out), "stat of a directory", out)
    # Every open mints a handle in the fs server's table to pass back; it
    # must let go of its copy (it has 32 slots).
    for _ in range(40):
        check(m.run("stat docs/a.txt").startswith("docs/a.txt: file"), "stat failed after many opens")
    # A file holding no newline still leaves the prompt on its own line.
    m.run("echo -n > docs/empty")
    for cmd, want in (
        ("cat docs/missing", "cat: docs/missing: E_NOENT"),
        ("cat docs", "cat: docs: E_INVAL"),
        ("mkdir docs/a.txt", "mkdir: docs/a.txt: E_EXIST"),
        ("rm docs", "rm: docs: E_NOTEMPTY"),
        ("rm docs/nothing", "rm: docs/nothing: E_NOENT"),
        ("ls docs/a.txt/x", "ls: docs/a.txt/x: E_NOENT"),
        ("echo x > docs/a.txt/x", ">: docs/a.txt/x: E_NOENT"),
    ):
        out = m.run(cmd)
        check(out == want + "\n", f"{cmd!r} printed {out!r}, expected {want!r}")
    m.run("rm docs/empty")
    m.run("rm docs/sub")
    out = m.run("ls docs")
    check(re.fullmatch(r"\s+24  a\.txt\n", out), "rm left entries behind", out)
    i = fs_info(m)
    check(msg="volume contents", got={k: i[k] for k in ("files", "dirs", "bytes")},
          want={"files": len(files) + 1, "dirs": INITRD_DIRS + 1, "bytes": 24 + sizes})
    check(i["chunks"] > 0 and i["since"] > 0, f"nothing logged: {i}")


def test_fs_redirect_pipelines(m, st):
    """A file takes any output: a pipeline's last stage writes to it, and
    cat feeds a pipeline from one."""
    m.run("echo quiet words | upper | rev > docs/loud")
    out = m.run("cat docs/loud")
    check(out == "SDROW TEIUQ\n", "the pipeline didn't end in the file", out)
    out = m.run("cat docs/a.txt | grep second | upper")
    check(out == "SECOND LINE\n", "cat didn't feed the pipeline", out)
    out = m.run("cat docs/a.txt | wc > docs/count")
    out = m.run("cat docs/count")
    check(re.fullmatch(r"\s+2\s+4\s+24\n", out), "wc's counts (lines, words, bytes) didn't reach the file", out)
    # The wasm server writes a module's output through the copy of glaze's
    # output it is passed: here a file, so the copy needs the fs WRITE right.
    m.run("wasm run hello > docs/w")
    m.run("wasm run hello | upper >> docs/w")
    out = m.run("cat docs/w")
    check(out == "Hello from WebAssembly, sandboxed in kiln's wasm server!\n"
          "HELLO FROM WEBASSEMBLY, SANDBOXED IN KILN'S WASM SERVER!\n", "wasm output into a file", out)
    m.run("rm docs/w")
    m.run("cat docs/loud > docs/copy")
    check(m.run("cat docs/copy") == "SDROW TEIUQ\n", "cat > copy")
    m.run("rm docs/copy")
    m.run("rm docs/count")


def test_fs_confinement(m, st):
    """A directory handle reaches only what is below it, and a copy without
    WRITE (made with dup) is read-only, and so is everything opened through
    it: the kernel refuses the writes."""
    for cmd in ("cat ../a.txt", "cat docs/../docs/a.txt", "ls docs/.", "cat docs//a.txt"):
        out = m.run(cmd)
        check(out.endswith(": E_INVAL\n"), f"{cmd!r} wasn't refused", out)
    m.run("cd docs")
    check(m.run("pwd").startswith("/docs (handle "), "pwd")
    check(m.run("cat a.txt") == "hello world\nsecond line\n", "cat relative to cd")
    out = m.run("cat ../a.txt")
    check(out == "cat: ../a.txt: E_INVAL\n", "no way up from a directory handle", out)
    m.run("cd /")
    out = m.run("dup fs call grant")
    f = re.fullmatch(r"dup: new handle in slot (\d+)\n", out)
    check(f, "dup", out)
    ro = int(f[1])
    m.run(f"cd +{ro}")
    check(m.run("cat docs/a.txt") == "hello world\nsecond line\n", "a read-only handle reads")
    for cmd, err in (("echo x > docs/b", ">: docs/b"), ("mkdir new", "mkdir: new"), ("rm docs/a.txt", "rm: docs/a.txt"),
                     ("mv docs/a.txt docs/b", "mv: docs/a.txt")):
        out = m.run(cmd)
        check(out == err + ": E_PERM\n", f"{cmd!r} through a read-only handle wasn't refused", out)
    m.run("cd docs")  # opened through the read-only handle: read-only too
    out = m.run("echo y >> a.txt")
    check(out == ">: a.txt: E_PERM\n", "a handle opened through a read-only one could write", out)
    out = m.run("call fs APPEND")
    check("E_INVAL" in out, "APPEND to a directory", out)
    m.run("cd /")
    m.run(f"close {ro}")
    check(m.run("cat docs/a.txt") == "hello world\nsecond line\n", "nothing was written")


WHEN = r"(\d{4})-(\d\d)-(\d\d) (\d\d):(\d\d):(\d\d)"


def when(f, at=1):
    """Seconds since 1970 of the `WHEN` groups starting at group `at`."""
    return calendar.timegm(tuple(int(f[at + i]) for i in range(6)))


def test_fs_rename_and_times(m, st):
    """`mv`: a file renamed, moved into a directory and back out (one path
    from the current directory, one from the root), and over another file,
    which it replaces; a directory moved with what is in it; and what it
    refuses. `stat` and `ls -l` say when each node last changed, the
    CMOS clock's time: a file's when it was written, not when it moved, a
    directory's when an entry came or went. The times survive an fs
    server restart."""
    out = m.run("stat docs/a.txt")
    f = re.fullmatch(rf"docs/a\.txt: file, 24 bytes, inode \d+, changed {WHEN}\n", out)
    check(f and abs(when(f) - time.time()) < 600, "stat: when the file changed, by the CMOS clock", out)
    start = m.run("ls docs")
    out = m.run("ls -l docs")
    check(re.search(rf"(?m)^\s+24  {WHEN}  a\.txt$", out), "ls -l", out)
    m.run("echo moving > docs/n1")
    m.run("mkdir docs/d")
    written = m.run("stat docs/n1").split("changed ")[1]
    time.sleep(1.1)  # so a time stamped by a move differs
    m.run("mv docs/n1 docs/n2")
    out = m.run("ls docs")
    check(re.search(r"(?m)^\s+7  n2$", out) and " n1\n" not in out, "mv renamed it", out)
    check(m.run("cat docs/n2") == "moving\n", "the renamed file's contents")
    m.run("mv docs/n2 docs/d/n3")
    check(m.run("ls docs/d").endswith(" n3\n") and "n2" not in m.run("ls docs"), "mv moved it into a directory")
    # One path from the current directory, one from the root.
    m.run("cd docs")
    out = m.run("mv d/n3 /docs/n4")
    m.run("cd /")
    check(out == "" and m.run("cat docs/n4") == "moving\n", "mv from the current directory to the root's path", out)
    check(m.run("stat docs/n4").split("changed ")[1] == written, "a move doesn't change the file's time")
    d = re.search(WHEN, m.run("stat docs"))
    check(d and when(d) > when(re.search(WHEN, written)), "the directory's time is the move's")
    # Over another file, which goes.
    m.run("echo old > docs/x")
    check(m.run("mv docs/n4 docs/x") == "" and m.run("cat docs/x") == "moving\n", "mv over a file replaces it")
    for cmd, want in (
        ("mv docs docs/d/in", "mv: docs: E_INVAL"),
        ("mv docs/x docs/d", "mv: docs/x: E_EXIST"),
        ("mv docs/d docs/x", "mv: docs/d: E_EXIST"),
        ("mv docs/none docs/y", "mv: docs/none: E_NOENT"),
        ("mv docs/x docs/a.txt/y", "mv: docs/x: E_NOENT"),
        ("mv docs/x", "usage: mv <path> <new path>"),
    ):
        out = m.run(cmd)
        check(out == want + "\n", f"{cmd!r} printed {out!r}, expected {want!r}")
    # A directory, with what is in it.
    m.run("mv docs/x docs/d/x")
    m.run("mv docs/d e")
    check(m.run("cat e/x") == "moving\n" and "d/" not in m.run("ls docs"), "a directory moved with its file")
    before = m.run("ls -l docs") + m.run("ls -l e") + m.run("stat e")
    fs_crash(m)
    check(m.run("ls -l docs") + m.run("ls -l e") + m.run("stat e") == before, "the times after an fs restart", before)
    m.run("rm e/x")
    m.run("rm e")
    check(m.run("ls docs") == start, "left as it was")


def test_fs_restart(m, st):
    """The fs server dies; the restarted one mounts the volume on the
    ramdisk again, rolling forward the chunks since the checkpoint, and
    handles from before (glaze's current directory, opened by the old
    instance) still work: their badges are inode numbers."""
    before = fs_info(m)
    m.run("cd docs")
    f = fs_crash(m)
    check(int(f[1]) == before["since"], f"replayed {f[1]} chunks, {before['since']} were written since the checkpoint")
    want = f"{before['files']} files, {before['dirs']} directories, {before['bytes']} bytes"
    check(f[2] == want, f"after the restart: {f[2]}, expected {want}")
    check(m.run("cat a.txt") == "hello world\nsecond line\n", "the old cwd handle stopped working")
    m.run("echo after restart >> a.txt")
    m.run("cd /")
    check(m.run("cat docs/a.txt").endswith("after restart\n"), "writing after the restart")
    after = fs_info(m)
    check(after["mount"].startswith(f"replayed {before['since']} chunks"), f"mount line {after['mount']!r}")
    check(after["next_ino"] == before["next_ino"], f"next inode {after['next_ino']} != {before['next_ino']}")


def test_fs_cleaning(m, st):
    """Overwriting a file thousands of times goes round the ramdisk
    many times: checkpoints free the segments it leaves dead, the file stays
    right, and a restart rolls forward only what came after the last
    checkpoint. Files far past the old limits (64 KiB a file, 1 MiB in all)
    go in 256 KiB calls. Deleting every other small file leaves segments
    half live, which `fs compact` cleans."""
    before = fs_info(m)
    out = m.run("fs churn docs/churn 9000", 60)
    f = re.fullmatch(r"fs churn: 9000 writes in (\d+) ms\n", out)
    check(f, "churn", out)
    st.info.append(f"fs: 9000 overwrites (with the log on the ramdisk) in {f[1]} ms")
    out = m.run("cat docs/churn")
    check(out.startswith("pass     9000 of     9000....") and len(out) == 193, "the last write isn't what's there", out)
    i = fs_info(m)
    check(i["checkpoints"] >= before["checkpoints"] + 5 and i["since"] < 9000, f"no checkpoints: {i}")
    f = fs_crash(m)
    check(int(f[1]) == i["since"], f"replayed {f[1]}, {i['since']} were written since the checkpoint")
    check(m.run("cat docs/churn").startswith("pass     9000 of     9000"), "after the restart")
    m.run("rm docs/churn")
    out = m.run("fs fill docs/big 1000", 60)
    f = re.fullmatch(r"fs fill: 1000 KiB written in (\d+) ms, read back in (\d+) ms: ok\n", out)
    check(f, "a 1 MB file on the ramdisk", out)
    st.info.append(f"fs: a 1000 KiB file written in {f[1]} ms, read back in {f[2]} ms")
    out = m.run("cp docs/big docs/big2")
    check(out == "cp: 1024000 bytes\n", "cp of a big file", out)
    i = fs_info(m)
    check(i["bytes"] > 2_000_000, f"over 2 MB in files: {i}")
    f = fs_crash(m)
    check(m.run("stat docs/big2").startswith("docs/big2: file, 1024000 bytes"), "the copy after a restart")
    m.run("rm docs/big2")
    m.run("rm docs/big")
    # Output into a volume that fills up: the write that doesn't fit is
    # reported, through cat's own writes and through print!. A file of
    # half the room the live blocks leave fits (the volume keeps back a few
    # segments, for a checkpoint and the cleaner, and some of the rest is
    # dead blocks the cleaner has to gather first); its copy doesn't.
    i = fs_info(m)
    big = (i["segs"] * 128 - i["live"] * 4) // 2
    out = m.run(f"fs fill docs/big {big}", 60)
    check(out.startswith(f"fs fill: {big} KiB written"), f"a {big} KiB file", out)
    out = m.run("cat docs/big > docs/big2", 60)
    check(out == ">: docs/big2: E_FULL\n", "cat into a full volume", out)
    f = re.match(r"docs/big2: file, (\d+) bytes", m.run("stat docs/big2"))
    check(f and 0 < int(f[1]) < big << 10, "the copy was made, then filled the volume")
    # A small append rewrites one block, and the cleaner can often make
    # room for that even after cat's large writes were refused; refill
    # whatever room it found with cat until ls's write is refused too.
    for _ in range(10):
        out = m.run("cat docs/big >> docs/big2", 60)
        check(out == ">: docs/big2: E_FULL\n", "cat refilling a full volume", out)
        out = m.run("ls docs >> docs/big2")
        if out:
            break
    check(out == ">: docs/big2: E_FULL\n", "ls into a full volume", out)
    m.run("rm docs/big2")
    m.run("rm docs/big")
    for n in range(48):
        m.run(f"echo small file {n} > docs/s{n}")
    for n in range(0, 48, 2):
        m.run(f"rm docs/s{n}")
    out = m.run("fs compact")
    f = re.fullmatch(rf"fs compact: cleaned (\d+) segments; (\d+) of {RAMDISK_SEGMENTS} free\n", out)
    check(f and int(f[1]) >= 1, "fs compact cleaned nothing", out)
    after = fs_info(m)
    check(after["cleaned"] >= int(f[1]), f"cleaned count {after}")
    check(m.run("cat docs/a.txt").endswith("after restart\n"), "cleaning lost data")
    check(m.run("cat docs/s47") == "small file 47\n", "cleaning lost a small file")
    f = fs_crash(m)
    check(m.run("cat docs/s45") == "small file 45\n", "after cleaning and a restart")
    for n in range(1, 48, 2):
        m.run(f"rm docs/s{n}")
    # The memory a big read or write goes through: it must be there, be
    # writable to be read into, and hold what is asked. Through a handle to
    # a file longer than the memory, so only the range check can refuse.
    m.run("fs fill docs/r 20")
    out = m.run("call fs OPEN =0 docs/r")
    f = re.search(r"reply handle in slot (\d+)\n", out)
    check(f, "OPEN gave no handle", out)
    fh = int(f[1])
    rw = int(re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", m.run("shm new 4"))[1])
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    for args, want in (("", "E_BADHANDLE"), (f" +{ro}", "E_PERM"), (f" +{rw}", "E_INVAL")):
        out = m.run(f"call {fh} READ_MEM =0 =16385 =0{args}")
        check(f"READ_MEM (13): {want}" in out, f"READ_MEM{args}: expected {want}", out)
    # The fs server closes what it is passed: more calls than it has slots.
    for i in range(50):
        out = m.run(f"call {fh} READ_MEM ={i * 64} =16384 =0 +{rw}")
        check("READ_MEM (13): ok" in out and "reply args[0] = 16384" in out, f"READ_MEM {i} of 50", out)
    m.run(f"close {ro}")
    m.run(f"close {fh}")
    m.run("shm free")
    m.run("rm docs/r")


def test_fs_ramdisk(m, st):
    """glaze may read the ramdisk but not write it or take its storage (the
    kernel checks the right). When the ramdisk dies, the fs server, which
    holds its storage, gives it to the new one: nothing is lost, and a
    later fs restart finds it all."""
    out = m.run("call block WRITE =0")
    check("E_PERM" in out, "glaze wrote the ramdisk", out)
    for label in ("STORAGE", "ADOPT"):
        out = m.run(f"call block {label}")
        check("E_PERM" in out, f"glaze could {label} the ramdisk's storage", out)
    out = m.run("call block READ =0")
    check("call block READ (2): ok" in out, "glaze can't read the ramdisk", out)
    start = len(m.text())
    m.run("call block CRASH")
    since(m, start, r"kiln: restarted task \d+ 'ramdisk'")
    out = m.run("ls docs")
    since(m, start, rf"fs: the ramdisk restarted; gave it back its storage \({RAMDISK_MIB << 10} KiB, nothing lost\)")
    check("a.txt" in out and "loud" in out, "ls after the ramdisk restart", out)
    i = fs_info(m)
    check(i["adopted"] == 1, f"ramdisk restarts {i}")
    f = fs_crash(m)
    want = f"{i['files']} files, {i['dirs']} directories, {i['bytes']} bytes"
    check(f[2] == want, f"after both restarts: {f[2]}, expected {want}")
    check(m.run("cat docs/loud") == "SDROW TEIUQ\n", "the volume didn't survive both restarts")


def test_fs_trace(m, st):
    """Tracing shows a file write: glaze's calls to the fs server, and none
    from it to the ramdisk, whose storage it writes as memory."""
    out = m.run("trace echo hi > docs/t")
    check(re.search(r"glaze\s+call\s+fs OPEN_RW", out) and re.search(r"glaze\s+call\s+fs APPEND", out)
          and not re.search(r"fs\s+call\s+ramdisk", out), "trace of a file write", out)
    m.run("rm docs/t")
