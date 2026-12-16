"""Packages: tpkg (install, remove, list) against tpkg-server on the host,
over HTTPS checked against the CA the build put in the image.

The server serves a copy of the repository `make packages` built (demo,
fonts, widgets and fetch), with two packages of the test's own: `greet`,
which needs demo, and `broken`, whose bytes aren't what the index says."""

import os
import re
import shutil
import subprocess
import tempfile
import threading

from ktest.check import check
from ktest.kiln import ROOT

SERVER = os.path.join(ROOT, "server", "target", "release", "tpkg-server")
STATE = os.path.join(ROOT, "server", "state")
REPO = os.path.join(ROOT, "build", "repo")
# What the GUI tests and fetch's need, installed by test_tpkg_install_all.
PACKAGES = ("demo", "fonts", "widgets", "fetch")

GREET = """name = "greet"
version = "0.3.1"
description = "Says hello (a test package)"
depends = ["demo (>= 1.0)"]
apps = ["Greet | greet | 7"]

[files]
"bin/greet.kx" = "{root}/build/kx/hello.kx"
"share/greet/notes/readme" = "{dir}/readme"
"""
BROKEN = """name = "broken"
version = "1.0"
description = "Not what the index says (a test package)"

[files]
"share/broken/data" = "{dir}/readme"
"""


def server(st):
    """The server, started once: (its URL from the guest, its log)."""
    if getattr(st, "tpkg_url", None):
        return st.tpkg_url
    d = tempfile.mkdtemp(prefix="kiln-tpkg-")
    repo = os.path.join(d, "repo")
    shutil.copytree(REPO, repo)
    with open(os.path.join(d, "readme"), "w") as f:
        f.write("greet's notes\n")
    for name, text in (("greet", GREET), ("broken", BROKEN)):
        with open(os.path.join(d, f"{name}.toml"), "w") as f:
            f.write(text.format(root=ROOT, dir=d))
        subprocess.run([SERVER, "build", "--repo", repo, os.path.join(d, f"{name}.toml")], check=True, capture_output=True)
    subprocess.run([SERVER, "index", "--repo", repo], check=True, capture_output=True)
    # After indexing: a byte of broken's data changed.
    path = os.path.join(repo, "packages", "broken-1.0.tpk")
    b = bytearray(open(path, "rb").read())
    b[-2] ^= 1
    open(path, "wb").write(bytes(b))
    p = subprocess.Popen([SERVER, "serve", "--repo", repo, "--state", STATE, "--port", "0"],
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    line = p.stdout.readline()
    f = re.search(r"https://10\.0\.2\.2:(\d+)", line)
    check(f, "tpkg-server serve said no port", line)
    st.tpkg_log = []
    threading.Thread(target=lambda: st.tpkg_log.extend(p.stdout), daemon=True).start()
    st.tpkg_server = p
    st.tpkg_url = f"https://10.0.2.2:{f[1]}"
    return st.tpkg_url


def tpkg(m, st, args, timeout=60):
    """tpkg's output (glaze's `tpkg` command), without the task lines."""
    out = m.run(f"tpkg --server {server(st)} {args}", timeout=timeout)
    lines = out.splitlines(keepends=True)
    check(any(re.fullmatch(r"run: task \d+ 'tpkg' exited with 0\n", l) for l in lines), "tpkg didn't exit with 0", out)
    return "".join(l for l in lines if not re.match(r"(kiln: task \d+ 'glaze' spawned|run: task \d+ 'tpkg' exited)", l))


def test_tpkg_list(m, st):
    """`tpkg list` with nothing installed: the server's packages, newest
    version of each, from its index over HTTPS (the image's CA)."""
    out = tpkg(m, st, "list")
    want = ("installed:\n  (nothing)\navailable:\n"
            "  broken 1.0           Not what the index says (a test package)\n"
            "  demo 1.0             A display client: a picture in a window, still or animated\n"
            "  fetch 1.0            Get a web page over HTTP or HTTPS\n"
            "  fonts 1.0            The toolkit's sample scene: text at several sizes, a button, a field\n"
            "  greet 0.3.1          Says hello (a test package)\n"
            "  widgets 1.0          The toolkit's widgets in a guest book: fields, buttons, labels\n")
    check(out == want, "tpkg list", out)


def test_tpkg_install(m, st):
    """`tpkg install greet`: demo first (greet needs it), then greet, each
    with a record in /disk/var/tpkg; greet's program runs from /disk/bin
    by name, its data is in /disk/share/greet. Installing it again, or a
    package the server hasn't, or one whose bytes aren't what the index
    says, is refused, and the last writes nothing."""
    out = tpkg(m, st, "install greet")
    check(re.fullmatch(r"tpkg: installed demo 1\.0 \(a dependency\) \(1 file, \d+ bytes\)\n"
                       r"tpkg: installed greet 0\.3\.1 \(2 files, \d+ bytes\)\n", out), "tpkg install greet", out)
    out = m.run("ls /disk/var/tpkg")
    check(re.fullmatch(r" +\d+  demo\n +\d+  greet\n", out), "ls /disk/var/tpkg", out)
    out = m.run("cat /disk/var/tpkg/greet")
    check(out.startswith("name: greet\nversion: 0.3.1\n") and "depends: demo (>= 1.0)\n" in out and "app: Greet | greet | 7\n" in out
          and "installed: explicit\n" in out and re.search(r"^file: bin/greet\.kx [0-9a-f]{64}$", out, re.M), "greet's record", out)
    check("installed: dependency\n" in m.run("cat /disk/var/tpkg/demo"), "demo's record")
    check(m.run("cat /disk/share/greet/notes/readme") == "greet's notes\n", "greet's data")
    out = m.run("run greet exit 7")
    check(re.search(r"run: task \d+ 'greet' exited with 7\n", out), "greet from /disk/bin", out)
    check(tpkg(m, st, "install greet") == "tpkg: greet is installed already\n", "installed again")
    check(tpkg(m, st, "install nothing") == "tpkg: the server has no package 'nothing'\n", "a package the server hasn't")
    out = tpkg(m, st, "install broken")
    check(out == "tpkg: packages/broken-1.0.tpk: not what the index says (size or SHA-256)\n", "a package unlike the index", out)
    check("broken" not in m.run("ls /disk/share") and "broken" not in m.run("ls /disk/var/tpkg"), "broken left files")
    out = tpkg(m, st, "list")
    check(out.startswith("installed:\n  demo 1.0             A display client: a picture in a window, still or animated (a dependency)\n"
                         "  greet 0.3.1          Says hello (a test package)\navailable:\n  broken 1.0 "), "tpkg list after", out)
    check("  demo " not in out.split("available:")[1] and "  greet " not in out.split("available:")[1], "installed ones not offered", out)


def test_tpkg_remove(m, st):
    """`tpkg remove`: demo is refused while greet needs it; greet goes, its
    files, directories and record with it; then demo can. A stop partway
    through an install is put right on the next run: a package whose
    files are all there (some still as .tpkg-new) is finished, one with a
    file missing is undone."""
    check(tpkg(m, st, "remove demo") == "tpkg: demo is needed by greet\n", "remove a dependency")
    check(tpkg(m, st, "remove greet") == "tpkg: removed greet 0.3.1 (2 files)\n", "remove greet")
    check("greet" not in m.run("ls /disk/bin") + m.run("ls /disk/share") + m.run("ls /disk/var/tpkg"), "greet left something")
    check(tpkg(m, st, "remove greet") == "tpkg: greet isn't installed\n", "remove it again")
    # A file left as .tpkg-new: finished.
    m.run("mv /disk/bin/demo.kx /disk/bin/demo.kx.tpkg-new")
    tpkg(m, st, "list")
    check("demo.kx.tpkg-new" not in m.run("ls /disk/bin") and "demo.kx" in m.run("ls /disk/bin"), "an install finished")
    # A file missing: undone.
    m.run("rm /disk/bin/demo.kx")
    out = tpkg(m, st, "list")
    check(out.startswith("tpkg: demo 1.0 was installed only in part: undoing it\ninstalled:\n  (nothing)\n"), "an install undone", out)
    check(tpkg(m, st, "remove demo") == "tpkg: demo isn't installed\n", "demo undone")


def test_tpkg_install_all(m, st):
    """The packages the GUI tests and fetch's need: demo, fonts, widgets and
    fetch. glaze runs a program from /disk/bin when it's there."""
    for name in PACKAGES:
        out = tpkg(m, st, f"install {name}", timeout=120)
        check(re.fullmatch(rf"tpkg: installed {name} 1\.0 \(1 file, \d+ bytes\)\n", out), f"tpkg install {name}", out)
    out = m.run("ls /disk/bin")
    check(all(f"{p}.kx" in out for p in PACKAGES), "ls /disk/bin", out)
