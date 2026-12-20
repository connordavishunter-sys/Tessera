"""The display server: taking the screen from the console, the pointer, and
giving the screen back."""

import os
import re
import subprocess
import time

from ktest.check import check
from ktest.kiln import ROOT
from ktest.qemu import hmp, qmp, screendump
from ktest.screen import check_screen, read_screen
from ktest.session import PROMPT
from ktest.shell import since
from ktest.tests.drivers import sendkeys
from ktest.tests.tpkg import add_netapp, tpkg

INFO = (r"display: (?P<on>on|off), (?P<w>\d+)x(?P<h>\d+), pointer at (?P<x>\d+),(?P<y>\d+); (?P<surfaces>\d+) surfaces, focus (?P<focus>\d+); "
        r"(?P<frames>\d+) frames drawn \((?P<composed>\d+) with clients' damage\), "
        r"(?P<events>\d+) input events, (?P<ticks>\d+) ticks \((?P<idle>\d+) idle\)\n")
DESKTOP = (0xE9, 0xE4, 0xDE)  # Clay's


def info(m):
    out = m.run("display")
    f = re.fullmatch(INFO, out)
    check(f, "display", out)
    return {k: (v if k == "on" else int(v)) for k, v in f.groupdict().items()}


def wait_info(m, what, cond, timeout=3):
    end = time.monotonic() + timeout
    while True:
        i = info(m)
        if cond(i):
            return i
        check(time.monotonic() < end, f"the display: {what}", i)
        time.sleep(0.05)


def background(y, h):
    """The desktop's colour on row `y` (one colour: Clay's)."""
    return DESKTOP


def shot(st):
    w, h, rgb = screendump(st.monitor, "build/test-screen.ppm")
    return w, h, lambda x, y: tuple(rgb[(y * w + x) * 3:(y * w + x) * 3 + 3])


def check_pointer(st, x, y, what):
    """The arrow at (x, y): its black tip, white inside; and the
    background just left of it."""
    w, h, px = shot(st)
    got = {"tip": px(x, y), "inside": px(x + 1, y + 3), "left of it": px(x - 1, y + 3) if x else None}
    want = {"tip": (0, 0, 0), "inside": (255, 255, 255), "left of it": background(y + 3, h) if x else None}
    check(msg=f"the pointer at {x},{y} ({what})", got=got, want=want)


def test_display(m, st):
    """`display on`: the display server takes the screen from the console
    and draws its background (every row the desktop's colour, no text)
    and the pointer, in the middle. The tablet puts the pointer where it
    points, the mouse moves it; it is redrawn on the frame tick, and the
    background is put back where it was. F12 gives the screen back: the
    console redraws all of its text, what glaze printed meanwhile
    included, exactly as it would have drawn it. A display server that
    crashes without the screen leaves it to the console; one that crashes
    with it takes it straight back when it restarts, and draws."""
    i = info(m)
    w, h, _ = shot(st)
    check(msg="the display before", got=i | {"frames": 0}, want=i | {"on": "off", "w": w, "h": h, "x": w // 2, "y": h // 2, "frames": 0})
    check(m.run("display on") == "display: on (F12 or `display off` gives the screen back)\n", "display on")
    time.sleep(0.2)
    w, h, px = shot(st)
    rows = [y for y in range(0, h, 7) if px(3, y) != background(y, h) or px(w - 3, y) != background(y, h)]
    check(not rows, f"the background is wrong on rows {rows[:5]}", [(px(3, y), background(y, h)) for y in rows[:3]])
    check_pointer(st, w // 2, h // 2, "at first")
    # The tablet: an absolute position, scaled to the screen.
    hmp(st.monitor, "mouse_set " + re.search(r"Mouse #(\d+): QEMU HID Tablet", hmp(st.monitor, "info mice"))[1])
    qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": 8192}},
                                            {"type": "abs", "data": {"axis": "y", "value": 24576}}])
    x, y = 8192 * (w - 1) // 32767, 24576 * (h - 1) // 32767
    wait_info(m, f"pointer to {x},{y}", lambda i: (i["x"], i["y"]) == (x, y))
    time.sleep(0.1)  # the next frame tick
    check_pointer(st, x, y, "the tablet")
    _, _, px = shot(st)
    check(px(w // 2 + 1, h // 2 + 3) == background(h // 2 + 3, h), "the background back where the pointer was")
    # The mouse: relative motion.
    hmp(st.monitor, "mouse_set " + re.search(r"Mouse #(\d+): QEMU HID Mouse", hmp(st.monitor, "info mice"))[1])
    hmp(st.monitor, "mouse_move 20 -10")
    wait_info(m, f"pointer to {x + 20},{y - 10}", lambda i: (i["x"], i["y"]) == (x + 20, y - 10))
    time.sleep(0.1)
    check_pointer(st, x + 20, y - 10, "the mouse")
    i = info(m)
    check(i["frames"] >= 3 and i["idle"] > 0 and i["ticks"] > i["idle"], "frames drawn only when something moved", i)
    _, _, px = shot(st)
    check(px(x + 1, y + 3) == background(y + 3, h), "the background back where the pointer was")
    # F12: the screen is the console's again, all of its text redrawn.
    sendkeys(st, "f12")
    wait_info(m, "off after F12", lambda i: i["on"] == "off")
    check_screen(m, st, "after F12")
    # A display server that dies without the screen, then one with it.
    for was in ("off", "on"):
        m.run(f"display {was}")
        start = len(m.text())
        out = m.run("display crash")
        check("display: E_DEAD\n" in out, "the crash call", out)
        since(m, start, r"kiln: restarted task \d+ 'display'")
        since(m, start, rf"display: ready, {w}x{h}, {was} \(")
        wait_info(m, f"{was} after the restart", lambda i: i["on"] == was)
    time.sleep(0.2)
    _, _, px = shot(st)
    rows = [y for y in range(0, h, 7) if px(3, y) != background(y, h)]
    check(not rows, f"the restarted server's background is wrong on rows {rows[:5]}")
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the display server's restart")


TITLE = 16


def pattern(x, y, w, h, focused=False):
    """The demo client's picture at (x, y) of a w x h surface (RGB): its
    title bar, blue while it has the keyboard, then the gradient."""
    if y < TITLE:
        return (0x3A, 0x6E, 0xA5) if focused else (0x5A, 0x5A, 0x5A)
    return (x * 255 // (w - 1), y * 255 // (h - 1), 0x80)


def start_demo(m, w, h, x, y):
    """A still demo client: its job and its surface's id."""
    out = m.run(f"start +display demo {w} {h} {x} {y}")
    f = re.search(r"start: job (\d+): task \d+ 'demo'\n", out)
    check(f, "start demo", out)
    s = m.expect(rf"demo: surface (\d+), {w}x{h} at {x},{y}\n", 5)
    # A new surface has the keyboard: wait for it to say so, so the line
    # doesn't land in the middle of the next command's echo.
    m.expect(rf"demo {s[1]}: focus in\n", 5)
    return f[1], s[1]


def check_surface(px, sx, sy, w, h, what, region=None, focused=False):
    """Sample a grid of the surface at (sx, sy) (or of `region` of it:
    x0, y0, x1, y1) against the demo's picture."""
    x0, y0, x1, y1 = region or (0, 0, w, h)
    want = lambda x, y: pattern(x, y, w, h, focused)
    bad = [(x, y, px(sx + x, sy + y), want(x, y))
           for y in range(y0, y1, 7) for x in range(x0, x1, 9) if px(sx + x, sy + y) != want(x, y)]
    check(not bad, f"{what}: {len(bad)} pixels wrong, e.g. (x, y, got, want) {bad[:3]}")


def test_surfaces(m, st):
    """Clients' surfaces: the demo client draws a picture in a memory object
    of its own and the display server composes it where it asked, a second
    one on top of the first where they overlap. An animated client redraws
    a sweeping bar each frame and damages only the columns that changed;
    it waits for each frame to be on screen before drawing the next, so 60
    frames take a second at 60 Hz. When the client is killed, its surface
    goes (found within a second), and what was under it comes back."""
    check(m.run("display on").startswith("display: on"), "display on")
    a, _ = start_demo(m, 200, 120, 100, 80)
    b, _ = start_demo(m, 160, 100, 250, 150)
    time.sleep(0.2)
    w, h, px = shot(st)
    check_surface(px, 100, 80, 200, 120, "the first surface", region=(0, 0, 150, 120))
    check_surface(px, 250, 150, 160, 100, "the second surface, on top where they overlap", focused=True)
    check(px(99, 80) == background(80, h) and px(100, 79) == background(79, h), "the background around the first")
    i = info(m)
    check(i["surfaces"] == 2, "two surfaces", i)
    # An animated client, paced by the display server's frames.
    out = m.run("run +display demo 300 60 400 500 60", timeout=20)
    f = re.search(r"^demo: 60 frames in (\d+) ms$", out, re.M)
    check(f and 850 <= int(f[1]) <= 1500, "60 frames, each waiting for the last to be on screen", out)
    st.info.append(f"display: 60 frames of the demo in {f[1]} ms")
    time.sleep(0.1)
    _, _, px = shot(st)
    check(px(400, 500) == background(500, h) and px(699, 559) == background(559, h), "the animated surface gone")
    # The first client killed: its surface goes, the second stays.
    check("was killed" in m.run(f"kill {a}"), "kill the first")
    wait_info(m, "one surface left", lambda i: i["surfaces"] == 1)
    time.sleep(0.1)
    _, _, px = shot(st)
    check(px(110, 90) == background(90, h), "the background where the first was", px(110, 90))
    check_surface(px, 250, 150, 160, 100, "the second, still there", focused=True)
    check("was killed" in m.run(f"kill {b}"), "kill the second")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the surfaces")


def use_tablet(st):
    hmp(st.monitor, "mouse_set " + re.search(r"Mouse #(\d+): QEMU HID Tablet", hmp(st.monitor, "info mice"))[1])


def btn(button, down):
    return {"type": "btn", "data": {"button": button, "down": down}}


def key(qcode, down):
    return {"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": qcode}}}


def test_windows(m, st):
    """Input routed to windows: a press raises the surface under the
    pointer and gives it the keyboard (its client redraws its title bar
    blue, the one that lost it grey); the client hears the press, and the
    wheel, where in it they were. Keys go to the focused client, and not
    to the console while the display server has the screen. A press on a
    title bar has the client ask to be dragged (GRAB): the surface follows
    the pointer until the button comes up. With Alt held, a press drags
    any surface, and its client hears nothing of it. When the focused
    client dies, the surface left on top gets the keyboard."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    at(w - 20, h - 20)  # out of the way
    start = len(m.text())
    a, ia = start_demo(m, 200, 120, 100, 80)
    since(m, start, rf"demo {ia}: focus in\n", 5)
    b, ib = start_demo(m, 160, 100, 250, 150)
    since(m, start, rf"demo {ia}: focus out\n", 5)
    since(m, start, rf"demo {ib}: focus in\n", 5)
    check(info(m)["focus"] == int(ib), "the newest surface has the keyboard", info(m))
    # A press on the first, where the second doesn't cover it.
    start = len(m.text())
    at(150, 140, btn("left", True))
    at(150, 140, btn("left", False))
    at(150, 140, btn("wheel-up", True))
    at(150, 140, btn("wheel-up", False))
    for want in (rf"demo {ia}: button 1 down at 50,60\n", rf"demo {ia}: button 1 up at 50,60\n",
                 rf"demo {ia}: wheel \+1 at 50,60\n", rf"demo {ia}: focus in\n", rf"demo {ib}: focus out\n"):
        since(m, start, want, 5)
    check(info(m)["focus"] == int(ia), "the first has the keyboard", info(m))
    at(w - 20, h - 20)  # the pointer out of the picture
    time.sleep(0.2)
    _, _, px = shot(st)
    check_surface(px, 100, 80, 200, 120, "the first, raised over the second", focused=True)
    check_surface(px, 250, 150, 160, 100, "the second, under it", region=(50, 0, 160, 100))
    # Keys: to the first, not the second, not glaze.
    start = len(m.text())
    sendkeys(st, "f1 a")
    for want in ("key 0x3a down", "key 0x3a up", "key 0x04 down", "key 0x04 up"):
        since(m, start, rf"demo {ia}: {want}\n", 5)
    # (an "a" typed into glaze would break this command)
    check(info(m)["on"] == "on", "glaze typed nothing")
    check(f"demo {ib}: key" not in m.text()[start:], "the second heard no keys", m.text()[start:])
    # Dragged by its title bar, by 100,100.
    start = len(m.text())
    at(200, 85, btn("left", True))
    since(m, start, rf"demo {ia}: button 1 down at 100,5\n", 5)
    since(m, start, rf"demo {ia}: dragged\n", 5)
    for i in range(1, 6):
        at(200 + 20 * i, 85 + 20 * i)
    at(300, 185, btn("left", False))
    at(w - 20, h - 20)  # the pointer out of the picture
    time.sleep(0.2)
    check(f"demo {ia}: button 1 up" not in m.text()[start:], "the drag's release not the client's", m.text()[start:])
    _, _, px = shot(st)
    check_surface(px, 200, 180, 200, 120, "the first, dragged to 200,180", focused=True)
    check_surface(px, 250, 150, 160, 100, "the second, uncovered above it", region=(0, 0, 160, 30))
    check(px(110, 90) == background(90, h), "the background where the first was", px(110, 90))
    # Alt-dragged: the second, by -150,+250.
    start = len(m.text())
    qmp(st.qmp, "input-send-event", events=[key("alt", True)])
    at(330, 160, btn("left", True))
    for i in range(1, 6):
        at(330 - 30 * i, 160 + 50 * i)
    at(180, 410, btn("left", False))
    qmp(st.qmp, "input-send-event", events=[key("alt", False)])
    since(m, start, rf"demo {ib}: focus in\n", 5)
    since(m, start, rf"demo {ia}: focus out\n", 5)
    at(w - 20, h - 20)  # the pointer out of the picture
    time.sleep(0.2)
    check(f"demo {ib}: button" not in m.text()[start:], "the client heard nothing of an Alt press", m.text()[start:])
    _, _, px = shot(st)
    check_surface(px, 100, 400, 160, 100, "the second, Alt-dragged to 100,400", focused=True)
    check_surface(px, 200, 180, 200, 120, "the first, no longer focused")
    check(px(330, 160) == background(160, h), "the background where the second was", px(330, 160))
    # The focused client dies: the keyboard goes to the other.
    start = len(m.text())
    check("was killed" in m.run(f"kill {b}"), "kill the second")
    since(m, start, rf"demo {ia}: focus in\n", 5)
    wait_info(m, "the first left, with the keyboard", lambda i: i["surfaces"] == 1 and i["focus"] == int(ia))
    check("was killed" in m.run(f"kill {a}"), "kill the first")
    wait_info(m, "no surfaces, no focus", lambda i: i["surfaces"] == 0 and i["focus"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the windows")


def test_restart(m, st):
    """A restarted display server: its clients show their surfaces again,
    where they were (one dragged elsewhere included), within a second; an
    animated client runs on through it, its frames paced by the new
    server; there are no more surfaces than before; and input reaches the
    surfaces shown again."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    at(w - 20, h - 20)
    start = len(m.text())
    a, ia = start_demo(m, 200, 120, 100, 80)
    b, ib = start_demo(m, 160, 100, 400, 300)
    # The first dragged by its title bar to 150,500: only it knows.
    at(200, 85, btn("left", True))
    since(m, start, rf"demo {ia}: dragged\n", 5)
    for i in range(1, 6):
        at(200 + 10 * i, 85 + 84 * i)
    at(250, 505, btn("left", False))
    since(m, start, rf"demo {ia}: placed at 150,500\n", 5)
    out = m.run("start +display demo 300 60 500 100 240")
    check(re.search(r"start: job \d+: task \d+ 'demo'\n", out), "start the animated demo", out)
    ic = m.expect(r"demo: surface (\d+), 300x60 at 500,100\n", 5)[1]
    time.sleep(0.5)
    start = len(m.text())
    out = m.run("display crash")
    check("display: E_DEAD\n" in out, "the crash call", out)
    since(m, start, r"kiln: restarted task \d+ 'display'")
    since(m, start, rf"display: ready, {w}x{h}, on \(the screen was still ours\)")
    na = since(m, start, rf"demo {ia}: shown again as (\d+), at 150,500\n", 3)[1]
    nb = since(m, start, rf"demo {ib}: shown again as (\d+), at 400,300\n", 3)[1]
    since(m, start, rf"demo {ic}: shown again as \d+, at 500,100\n", 3)
    f = since(m, start, r"demo: 240 frames in (\d+) ms\n", 10)
    st.info.append(f"display: 240 frames of the demo, through a restart, in {f[1]} ms")
    wait_info(m, "the two still clients' surfaces", lambda i: i["surfaces"] == 2 and i["on"] == "on")
    time.sleep(1.5)  # long enough for each client to check again
    i = info(m)
    check(i["surfaces"] == 2, "no surface shown twice", i)
    at(w - 20, h - 20)
    time.sleep(0.2)
    _, _, px = shot(st)
    check_surface(px, 150, 500, 200, 120, "the first, where it was dragged", region=(0, TITLE, 200, 120))
    check_surface(px, 400, 300, 160, 100, "the second", region=(0, TITLE, 160, 100))
    check(px(110, 90) == background(90, h), "nothing where the first started", px(110, 90))
    # Input reaches the new surfaces.
    start = len(m.text())
    at(160, 530, btn("left", True))
    at(160, 530, btn("left", False))
    since(m, start, rf"demo {na}: button 1 down at 10,30\n", 5)
    wait_info(m, "the first focused", lambda i: i["focus"] == int(na))
    at(w - 20, h - 20)
    time.sleep(0.2)
    _, _, px = shot(st)
    check_surface(px, 150, 500, 200, 120, "the first, focused", focused=True)
    for j in (a, b):
        check("was killed" in m.run(f"kill {j}"), "kill a client")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the restart")


def reference(theme, focused, size=None, maximized=False):
    """The `fonts` window (frame, shadow and all) drawn on the host by
    tools/gfxref, over the desktop: (w, h, px). `size`: its content's, if
    not the sample's."""
    path = f"build/test-sample-{theme}.ppm"
    args = [theme, "focused" if focused else "-"]
    if size:
        args += [str(size[0]), str(size[1])] + (["max"] if maximized else [])
    subprocess.run([os.path.join(ROOT, "target", "release", "gfxref"), path] + args, check=True)
    data = open(path, "rb").read()
    f = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h, rgb = int(f[1]), int(f[2]), data[f.end():]
    return w, h, lambda x, y: tuple(rgb[(y * w + x) * 3:(y * w + x) * 3 + 3])


# The `fonts` window's content (gfx::sample::W, H), the margin its shadow
# is in and its title bar's height (gfx::theme's).
FONTS_W, FONTS_H, MARGIN, TITLE_H = 520, 240, 24, 36


def compare(st, x, y, theme, focused, what, size=None, maximized=False, above=None):
    """The `fonts` window with its frame at (x, y) against the host's (what
    of it is on screen above row `above`, but for the bottom right pixel:
    the pointer waits there)."""
    sw, sh, ref = reference(theme, focused, size, maximized)
    time.sleep(0.2)
    w, h, px = shot(st)
    x, y = x - MARGIN, y - MARGIN
    seen = [(i, j) for j in range(max(0, -y), min(sh, (above or h) - y)) for i in range(max(0, -x), min(sw, w - x)) if (x + i, y + j) != (w - 1, h - 1)]
    bad = [(i, j, px(x + i, y + j), ref(i, j)) for i, j in seen if px(x + i, y + j) != ref(i, j)]
    check(not bad, f"{what}: {len(bad)} of {len(seen)} pixels unlike the host's, e.g. (x, y, kiln, host) {bad[:3]}")
    check(len(set(ref(i, j) for j in range(0, sh, 3) for i in range(0, sw, 3))) > 50, f"{theme}: anti-aliased text, many shades")
    if not maximized:
        shadow = ref(sw // 2, sh - MARGIN // 2)
        check(shadow != DESKTOP and all(a < b for a, b in zip(shadow, DESKTOP)), f"{what}: a shadow below it", shadow)


def test_text(m, st):
    """The toolkit's first program, `fonts`: it reads Inter and JetBrains
    Mono from the ramdisk and draws gfx's sample scene (text at several
    sizes with fontdue, a button and a field with tiny-skia) in a window
    with a frame: rounded corners, a border, a title bar and a soft
    shadow, in a transparent surface the display server blends over the
    desktop. Every pixel of it, shadow included, is what the same code
    draws and blends on the host: in both themes, with and without the
    keyboard, after a key switches the focused one's theme (its damage,
    not a new surface), and after it is dragged by its title bar. A press
    in the shadow goes through to the desktop."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    at(w - 1, h - 1)
    jobs, ids = [], []
    for theme, (x, y) in (("clay", (60, 40)), ("ember", (640, 420))):
        out = m.run(f"start +display +fs fonts {x} {y} {theme}")
        f = re.search(r"start: job (\d+): task \d+ 'fonts'\n", out)
        check(f, "start fonts", out)
        jobs.append(f[1])
        f = m.expect(rf"fonts: surface (\d+), (\d+)x(\d+) at {x},{y} \({theme}; fonts read in (\d+) ms, drawn in (\d+) ms\)\n", 10)
        ids.append(int(f[1]))
        check((int(f[2]), int(f[3])) == (FONTS_W, FONTS_H), "the content's size", f[0])
        if theme == "clay":
            st.info.append(f"toolkit: fonts read in {f[4]} ms, the sample drawn in {f[5]} ms")
    wait_info(m, "the second focused", lambda i: i["focus"] == ids[1])
    compare(st, 60, 40, "clay", False, "clay, without the keyboard")
    compare(st, 640, 420, "ember", True, "ember, with it")
    # The second has the keyboard: a key switches it to Clay.
    start = len(m.text())
    sendkeys(st, "f1")
    since(m, start, r"fonts: theme clay\n", 5)
    compare(st, 640, 420, "clay", True, "ember switched to clay")
    check(info(m)["surfaces"] == 2, "the same two surfaces", info(m))
    # A press in the first's shadow: the desktop's, nothing changes.
    at(60 - MARGIN // 2, 140, btn("left", True))
    at(60 - MARGIN // 2, 140, btn("left", False))
    time.sleep(0.1)
    check(info(m)["focus"] == ids[1], "a press in a shadow focuses nothing", info(m))
    # Dragged by its title bar, by -20,+340.
    at(260, 50, btn("left", True))
    wait_info(m, "the first focused", lambda i: i["focus"] == ids[0])
    time.sleep(0.1)
    for i in range(1, 6):
        at(260 - 4 * i, 50 + 68 * i)
    at(240, 390, btn("left", False))
    at(w - 1, h - 1)
    compare(st, 40, 380, "clay", True, "the first, dragged, with the keyboard")
    compare(st, 640, 420, "clay", False, "the second, without it")
    _, _, px = shot(st)
    check(px(100, 100) == DESKTOP, "the desktop where the first was", px(100, 100))
    for j in jobs:
        check("was killed" in m.run(f"kill {j}"), "kill fonts")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the text")


def control(x, w, n):
    """The middle of a window's control n (1 close, 2 maximize, 3 minimize),
    the window's left edge at x and its width w (gfx::frame's layout)."""
    pad, size, gap = (TITLE_H - 28) // 2, 28, 4
    return x + w - pad - n * size - (n - 1) * gap + size // 2, pad + size // 2


def test_controls(m, st):
    """A window's controls and its edges. Dragged by the band just outside
    its edges (where the pointer turns to arrows), the window is resized:
    the display server asks the program for the new size, which draws it
    in a new buffer, and places it so the edges not dragged stay put, no
    smaller than the least size; every pixel of it is what the host draws
    at that size (what the content draws kept inside the window, its border
    and its rounded corners). Its maximize button makes it fill the screen (square
    corners, no shadow), and a double click on its title bar puts it back;
    minimize hides it (the desktop shows, nothing has the keyboard) until
    `display activate`. Close ends the program."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def drag(x0, y0, x1, y1, expect):
        start = len(m.text())
        at(x0, y0, btn("left", True))
        for k in range(1, 5):
            at(x0 + (x1 - x0) * k // 4, y0 + (y1 - y0) * k // 4)
        time.sleep(0.2)
        at(x1, y1, btn("left", False))
        f = since(m, start, expect, 5)
        at(w - 1, h - 1)
        return f

    def click(x, y):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))

    at(w - 1, h - 1)
    out = m.run("start +display +fs fonts 60 40 clay")
    job = re.search(r"start: job (\d+): task \d+ 'fonts'\n", out)
    check(job, "start fonts", out)
    sid = int(m.expect(r"fonts: surface (\d+), 520x240 at 60,40 \(clay; [^)]*\)\n", 10)[1])
    wait_info(m, "it focused", lambda i: i["focus"] == sid)
    # The pointer: an arrow on the window, a resize arrow in the band
    # (white at its hot spot) and an arrow in the shadow beyond it.
    for (x, y), want, what in (((300, 200), (0, 0, 0), "the window"), ((583, 319), (255, 255, 255), "the band"), ((594, 330), (0, 0, 0), "the shadow")):
        at(x, y)
        time.sleep(0.1)
        check(shot(st)[2](x, y) == want, f"the pointer over {what}: its hot spot", shot(st)[2](x, y))
    # The close button lights under the pointer.
    cx, cy = control(60, 520, 1)
    at(cx, 40 + cy)
    time.sleep(0.15)
    check(shot(st)[2](cx - 11, 40 + cy) == (0xC4, 0x57, 0x2B), "close, under the pointer: the accent", shot(st)[2](cx - 11, 40 + cy))
    # The bottom right corner, by +100,+60.
    win_h = TITLE_H + 240
    drag(583, 40 + win_h + 3, 683, 40 + win_h + 63, r"fonts: 620x300 at 60,40\n")
    compare(st, 60, 40, "clay", True, "resized by its corner", (620, 300))
    # The left edge, by -40: the right edge stays.
    drag(56, 200, 16, 200, r"fonts: 660x300 at 20,40\n")
    compare(st, 20, 40, "clay", True, "resized by its left edge", (660, 300))
    # The right edge, too far: no narrower than the least (160), then back.
    drag(683, 200, 60, 200, r"fonts: 160x300 at 20,40\n")
    compare(st, 20, 40, "clay", True, "at its narrowest, the content clipped to the window", (160, 300))
    drag(183, 200, 543, 200, r"fonts: 520x300 at 20,40\n")
    # Maximized: all of the screen.
    start = len(m.text())
    x, y = control(20, 520, 2)
    click(x, 40 + y)
    since(m, start, rf"fonts: {w}x{h - TITLE_H} at 0,0, maximized\n", 5)
    at(w - 1, h - 1)
    compare(st, 0, 0, "clay", True, "maximized", (w, h - TITLE_H), True)
    # A double click on its title bar puts it back.
    start = len(m.text())
    for _ in range(2):
        click(300, 18)
    since(m, start, r"fonts: 520x300 at 20,40\n", 5)
    at(w - 1, h - 1)
    compare(st, 20, 40, "clay", True, "put back", (520, 300))
    # Minimized: gone, and nothing has the keyboard.
    x, y = control(20, 520, 3)
    click(x, 40 + y)
    at(w - 1, h - 1)
    wait_info(m, "nothing focused", lambda i: i["focus"] == 0 and i["surfaces"] == 1)
    time.sleep(0.2)
    _, _, px = shot(st)
    check(all(px(x, y) == DESKTOP for x, y in ((40, 60), (300, 200), (530, 330))), "the desktop where it was")
    check(m.run(f"display activate {sid}") == f"display: surface {sid} activated\n", "display activate")
    wait_info(m, "it focused again", lambda i: i["focus"] == sid)
    compare(st, 20, 40, "clay", True, "activated", (520, 300))
    # Close: the program ends.
    start = len(m.text())
    x, y = control(20, 520, 1)
    click(x, 40 + y)
    since(m, start, r"fonts: closed\n", 5)
    at(w - 1, h - 1)
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    out = m.run(f"wait {job[1]}")
    check(re.fullmatch(r"wait: task \d+ 'fonts' exited with 0\n", out), "fonts ended by itself", out)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the controls")


# The shell's taskbar (gfx::taskbar): its height, the clock's room, a
# button's widest, its padding, the gap between buttons, and the room the
# start button takes (its middle 28 from the left).
BAR_H, CLOCK_W, BUTTON_W, BAR_PAD, BAR_GAP, START_ROOM = 48, 80, 200, 8, 4, 48
START_X = BAR_PAD + 20
# The start menu (gfx::menu): its width, a line's height, its padding and
# the separator's; the desktop's icons (gfx::desktop): a cell, the room
# around the columns.
MENU_W, ITEM_H, MENU_PAD, MENU_SEP = 240, 36, 8, 9
CELL_W, CELL_H, DESK_PAD = 96, 100, 16
# initrd/etc/apps's, then the installed packages' (tests.tpkg), by name.
APPS = ("Terminal", "Editor", "Files", "Demo", "Fonts", "Widgets")
FONTS = APPS.index("Fonts")


def bar_button(w, h, n, i):
    """The middle of button i of n on the taskbar."""
    bw = min(BUTTON_W, (w - 2 * BAR_PAD - START_ROOM - CLOCK_W - (n - 1) * BAR_GAP) // n)
    return BAR_PAD + START_ROOM + i * (bw + BAR_GAP) + bw // 2, h - BAR_H // 2


def gfxref(*args):
    """What gfxref draws with these arguments: (w, h, px)."""
    path = "build/test-sample-shell.ppm"
    subprocess.run([os.path.join(ROOT, "target", "release", "gfxref"), path, *map(str, args)], check=True)
    data = open(path, "rb").read()
    f = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h, rgb = int(f[1]), int(f[2]), data[f.end():]
    return w, h, lambda x, y: tuple(rgb[(y * w + x) * 3:(y * w + x) * 3 + 3])


def compare_at(st, x0, y0, rw, rh, ref, what, skip=lambda x, y: False):
    """The screen at (x0, y0) against `ref`, rw x rh (but where `skip`)."""
    _, _, px = shot(st)
    seen = [(x, y) for y in range(rh) for x in range(rw) if not skip(x, y)]
    bad = [(x, y, px(x0 + x, y0 + y), ref(x, y)) for x, y in seen if px(x0 + x, y0 + y) != ref(x, y)]
    check(not bad, f"{what}: {len(bad)} of {len(seen)} pixels unlike the host's, e.g. (x, y, kiln, host) {bad[:3]}")


def compare_bar(st, what, *buttons, lit=False):
    """The taskbar against the host's, with these buttons ("<title>:f"
    focused, ":m" minimized, ":-"), the start button lit or not, but for
    the clock."""
    w, h, _ = shot(st)
    rw, _, ref = gfxref("taskbar", *(["start"] if lit else []), w, *buttons)
    check(rw == w, "the reference as wide as the screen", rw)
    compare_at(st, 0, h - BAR_H, w - CLOCK_W, BAR_H, ref, f"the taskbar, {what}")


def test_taskbar(m, st):
    """The shell (`shell`): a taskbar along the bottom of the screen, a
    panel the display server keeps above the windows and never gives the
    keyboard. It has a button for each window, with the window's title, in
    the order they came, every pixel as the host draws it, and a clock.
    A click on a window's button shows it and gives it the keyboard, or
    minimizes it if it had it. A maximized window leaves the taskbar's band
    free: killed, the taskbar goes and the window grows over its band;
    started again, it finds the windows and the window shrinks back. A
    restarted display server gets the panel, and the windows' titles,
    again."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def click(x, y):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        at(w - 1, h - 1)  # on the clock, out of the way

    def start_shell():
        start = len(m.text())
        out = m.run("start -s +display +fs +time shell")
        job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
        check(job, "start shell", out)
        since(m, start, rf"shell: taskbar {w}x{BAR_H} at 0,{h - BAR_H}\n", 10)
        return job[1], start

    def start_fonts(x, y):
        start = len(m.text())
        out = m.run(f"start +display +fs fonts {x} {y} clay")
        job = re.search(r"start: job (\d+): task \d+ 'fonts'\n", out)
        check(job, "start fonts", out)
        sid = int(m.expect(rf"fonts: surface (\d+), 520x240 at {x},{y} \(clay; [^)]*\)\n", 10)[1])
        return job[1], sid, start

    at(w - 1, h - 1)
    shell, start = start_shell()
    since(m, start, r"shell: no windows\n")
    wait_info(m, "the desktop and the taskbar, not focused", lambda i: i["surfaces"] == 2 and i["focus"] == 0)
    time.sleep(0.2)
    compare_bar(st, "no windows")
    _, _, px = shot(st)
    check(any(px(x, y)[0] < 0x80 for x in range(w - CLOCK_W, w - 1) for y in range(h - BAR_H, h)), "the clock drawn")
    # A window: its button, focused.
    fonts1, sid1, start = start_fonts(200, 40)
    since(m, start, r"shell: 'Fonts' focused\n", 5)
    time.sleep(0.2)
    compare_bar(st, "a window", "Fonts:f")
    check(m.run("display list") == f"display: surface {sid1} 'Fonts' focused\n", "display list")
    # Its button minimizes it, then shows it again.
    start = len(m.text())
    click(*bar_button(w, h, 1, 0))
    since(m, start, r"shell: 'Fonts' minimized\n", 5)
    wait_info(m, "nothing focused", lambda i: i["focus"] == 0)
    time.sleep(0.2)
    compare_bar(st, "minimized", "Fonts:m")
    start = len(m.text())
    click(*bar_button(w, h, 1, 0))
    since(m, start, r"shell: 'Fonts' focused\n", 5)
    wait_info(m, "it focused again", lambda i: i["focus"] == sid1)
    compare(st, 200, 40, "clay", True, "shown again by the taskbar")
    # A second window, reaching down behind the taskbar; the first's
    # button raises the first.
    fonts2, sid2, start = start_fonts(400, h - 150)
    since(m, start, r"shell: 'Fonts', 'Fonts' focused\n", 5)
    time.sleep(0.2)
    compare_bar(st, "a new window behind it", "Fonts:-", "Fonts:f")
    start = len(m.text())
    click(*bar_button(w, h, 2, 0))
    since(m, start, r"shell: 'Fonts' focused, 'Fonts'\n", 5)
    wait_info(m, "the first focused", lambda i: i["focus"] == sid1)
    time.sleep(0.2)
    compare_bar(st, "two windows", "Fonts:f", "Fonts:-")
    # Clicking the taskbar itself takes the keyboard from no one.
    click(w // 2, h - BAR_H // 2)
    time.sleep(0.1)
    check(info(m)["focus"] == sid1, "the first still focused")
    # Maximized: all but the taskbar's band, which stays on top.
    start = len(m.text())
    x, y = control(200, 520, 2)
    click(x, 40 + y)
    since(m, start, rf"fonts: {w}x{h - BAR_H - TITLE_H} at 0,0, maximized\n", 5)
    compare(st, 0, 0, "clay", True, "maximized above the taskbar", (w, h - BAR_H - TITLE_H), True, h - BAR_H)
    compare_bar(st, "over a maximized window", "Fonts:f", "Fonts:-")
    # The shell killed: the window grows over the band; back, it shrinks.
    start = len(m.text())
    check("was killed" in m.run(f"kill {shell}"), "kill the shell")
    since(m, start, rf"fonts: {w}x{h - TITLE_H} at 0,0, maximized\n", 5)
    shell, start = start_shell()
    since(m, start, r"shell: 'Fonts' focused, 'Fonts'\n", 5)
    since(m, start, rf"fonts: {w}x{h - BAR_H - TITLE_H} at 0,0, maximized\n", 5)
    compare(st, 0, 0, "clay", True, "maximized, the taskbar back", (w, h - BAR_H - TITLE_H), True, h - BAR_H)
    compare_bar(st, "started again", "Fonts:f", "Fonts:-")
    # A restarted display server: the panel and the titles shown again.
    check("was killed" in m.run(f"kill {fonts1}"), "kill the first fonts")
    start = len(m.text())
    m.run("display crash")
    since(m, start, r"kiln: restarted task \d+ 'display'")
    since(m, start, r"shell: shown again\n", 5)
    since(m, start, r"fonts: shown again as (\d+)", 5)
    out = wait_until(m, "display list", lambda o: re.fullmatch(r"display: surface \d+ 'Fonts'( focused)?\n", o))
    time.sleep(0.3)
    flag = "f" if "focused" in out else "-"
    compare_bar(st, "after the display server's restart", f"Fonts:{flag}")
    for j in (fonts2, shell):
        check("was killed" in m.run(f"kill {j}"), "kill a client")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the taskbar")


def wait_until(m, cmd, cond, timeout=3):
    """Run `cmd` until its output satisfies `cond`; the output."""
    end = time.monotonic() + timeout
    while True:
        out = m.run(cmd)
        if cond(out):
            return out
        check(time.monotonic() < end, f"`{cmd}`", out)
        time.sleep(0.1)


def test_desktop(m, st):
    """The shell's desktop and start menu. Behind the windows, an icon for
    each app `/etc/apps` lists, as the host draws them: a click selects
    one, a double click starts its app (the shell may spawn: `start -s`).
    The start button opens the menu above it (the apps, then "Power
    off"), and closes it again; so does a press on the desktop, or on
    another program's window (the display server tells the menu). A line
    of the menu starts its app; the shell says when it ends. "Power off"
    asks the ACPI server, here through a handle without the right to,
    which refuses."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def click(x, y, away=True):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        if away:
            at(w - 1, h - 1)  # on the clock, out of the way

    def expect_after(action, *patterns):
        start = len(m.text())
        action()
        return [since(m, start, p, 5) for p in patterns]

    def icon(i):
        return DESK_PAD + CELL_W // 2, DESK_PAD + i * CELL_H + 30

    menu_h = 2 * MENU_PAD + (len(APPS) + 1) * ITEM_H + MENU_SEP
    menu_y = h - BAR_H - menu_h - 4

    def item(i):
        """The middle of the menu's line i (len(APPS): "Power off")."""
        return BAR_PAD + MENU_W // 2, menu_y + MENU_PAD + i * ITEM_H + (MENU_SEP if i == len(APPS) else 0) + ITEM_H // 2

    def open_menu():
        expect_after(lambda: click(START_X, h - BAR_H // 2), r"shell: menu open\n")
        time.sleep(0.2)

    def check_icons(selected, what):
        time.sleep(0.2)
        rw, rh, ref = gfxref("desktop", w, h, selected, *APPS)
        compare_at(st, 0, 0, 2 * CELL_W, 2 * DESK_PAD + len(APPS) * CELL_H, ref, what)

    at(w - 1, h - 1)
    nopower = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run("dup acpi call grant"))[1])
    start = len(m.text())
    out = m.run(f"start -s +display +fs +time +{nopower} +diskfs shell")
    job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
    check(job, "start shell", out)
    since(m, start, rf"shell: desktop, {len(APPS)} apps\n", 10)
    check_icons("-", "the desktop's icons")
    # A click selects an icon; a double click starts its app.
    click(*icon(FONTS))
    check_icons(FONTS, "an icon selected")
    click(*icon(len(APPS) - 1))
    check_icons(len(APPS) - 1, "another icon selected")
    time.sleep(0.6)  # not a double click with the last
    _, f, _ = expect_after(lambda: (click(*icon(FONTS), away=False), click(*icon(FONTS))),
                           r"shell: started Fonts\n", r"fonts: surface (\d+), 520x240 at 200,80 ", r"shell: 'Fonts' focused\n")
    sid = int(f[1])
    wait_info(m, "fonts focused", lambda i: i["focus"] == sid)
    # The start menu: as the host draws it, above the start button, lit.
    open_menu()
    rw, rh, ref = gfxref("menu", "-", *APPS)
    compare_at(st, BAR_PAD, menu_y, rw, rh, ref, "the start menu")
    compare_bar(st, "the menu open", "Fonts:f", lit=True)
    check(info(m)["focus"] == sid, "the menu takes no keyboard")
    # Closed by a press on the desktop, on a window, on the start button.
    expect_after(lambda: click(w // 2, h // 2 + 100), r"shell: menu closed\n")
    compare_bar(st, "the menu closed", "Fonts:f")
    open_menu()
    expect_after(lambda: click(400, 250), r"shell: menu closed\n")
    open_menu()
    expect_after(lambda: click(START_X, h - BAR_H // 2), r"shell: menu closed\n")
    # The app's close button ends it, and the shell says so.
    x, y = control(200, 520, 1)
    expect_after(lambda: click(x, 80 + y), r"fonts: closed\n", r"shell: Fonts ended\n")
    # A line of the menu starts its app.
    open_menu()
    at(*item(FONTS))
    time.sleep(0.2)
    rw, rh, ref = gfxref("menu", FONTS, *APPS)
    compare_at(st, BAR_PAD, menu_y, rw, rh, ref, "the start menu, Fonts's line under the pointer",
               skip=lambda x, y: (BAR_PAD + x, menu_y + y) in ((xx, yy) for xx in range(item(FONTS)[0], item(FONTS)[0] + 11) for yy in range(item(FONTS)[1], item(FONTS)[1] + 17)))
    _, f, _ = expect_after(lambda: click(*item(FONTS)), r"shell: menu closed\n", r"fonts: surface (\d+), 520x240 at 200,80 ", r"shell: started Fonts\n")
    expect_after(lambda: click(x, 80 + y), r"shell: Fonts ended\n")
    # Power off: asked of the ACPI server, which refuses this handle.
    open_menu()
    expect_after(lambda: click(*item(len(APPS))), r"shell: menu closed\n", r"shell: power off\n", r"shell: power off: E_\w+\n")
    check("was killed" in m.run(f"kill {job[1]}"), "kill the shell")
    m.run(f"close {nopower}")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the desktop")


GLAZE_BANNER = (b"\x1b[1;36mkiln\x1b[0m - a tiny x86_64 microkernel (UEFI), shell: glaze\n"
                b"Type 'help' for a list of commands.\n\n")
GLAZE_PROMPT = b"\x1b[1;32mkiln\x1b[0m> "
TERM_X, TERM_Y, TERM_COLS, TERM_ROWS = 120, 60, 80, 24  # initrd/etc/apps
TERM_PAD = 8  # gfx::grid::PAD


def type_text(st, text):
    """Type `text` on the USB keyboard."""
    names = {" ": "spc", "-": "minus", ".": "dot", "/": "slash", "\n": "ret"}
    sendkeys(st, " ".join(names.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text))


def test_terminal(m, st):
    """The terminal, `term`, started from its desktop icon (it is in the
    image, so the shell trusts it: no prompt, and it may start programs). It runs a glaze of its own whose
    console is the terminal's window: the banner and prompt, then what is
    typed in the window (echoed by glaze, through the same keymap as the
    USB keyboard's) and what its commands print, here `cat etc/apps` from
    the root it was given, are drawn as the host draws the same bytes.
    `exit` ends that glaze and the kernel starts it again. Maximized, the
    grid has more columns and rows, and put back it has its old ones and
    the same lines. The close button ends the terminal and its glaze."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def click(x, y, away=True):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        if away:
            at(w - 1, h - 1)

    def expect_after(action, *patterns, timeout=5):
        start = len(m.text())
        action()
        return [since(m, start, p, timeout) for p in patterns]

    shown = bytearray(GLAZE_BANNER + GLAZE_PROMPT)
    skip_rows = []  # rows whose text the test can't know

    def check_grid(what, x=TERM_X, y=TERM_Y, focused=True):
        """The grid on the screen against the host's, after `shown`."""
        path = "build/test-sample-term.bin"
        open(path, "wb").write(bytes(shown))
        rw, rh, ref = gfxref("term", "clay", "focused" if focused else "-", TERM_COLS, TERM_ROWS, path)
        x0, y0 = x + TERM_PAD, y + TITLE_H + TERM_PAD
        ch = rh // TERM_ROWS
        skip = lambda x, y: y // ch in skip_rows
        for _ in range(30):  # until glaze has said it all
            _, _, px = shot(st)
            if all(px(x0 + x, y0 + y) == ref(x, y) for y in range(0, rh, 3) for x in range(0, rw, 2) if not skip(x, y)):
                break
            time.sleep(0.1)
        compare_at(st, x0, y0, rw, rh, ref, what, skip)
        return rw

    start = len(m.text())
    out = m.run("start -s +display +fs +time +diskfs shell")
    job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
    check(job, "start shell", out)
    since(m, start, rf"shell: desktop, {len(APPS)} apps\n", 10)
    tasks = m.run("ps").count(" glaze ")
    _, f = expect_after(lambda: (click(DESK_PAD + CELL_W // 2, DESK_PAD + 30, away=False), click(DESK_PAD + CELL_W // 2, DESK_PAD + 30)),
                        r"shell: started Terminal\n",
                        rf"term: surface (\d+), {TERM_COLS}x{TERM_ROWS} cells at {TERM_X},{TERM_Y} \(clay\), glaze started\n", timeout=10)
    sid = int(f[1])
    wait_info(m, "the terminal focused", lambda i: i["focus"] == sid)
    check(m.run("ps").count(" glaze ") == tasks + 1, "a second glaze", m.run("ps"))
    width = check_grid("glaze's banner and prompt") + 2 * TERM_PAD
    # Typed in the window: echoed by its glaze, which runs it.
    type_text(st, "cat etc/apps\n")
    shown += b"cat etc/apps\n" + open(os.path.join(ROOT, "initrd/etc/apps"), "rb").read() + GLAZE_PROMPT
    check_grid("cat etc/apps, typed in the terminal")
    # It may start programs (its task number is skipped).
    type_text(st, "run hello hi\n")
    shown += b"run hello hi\nhello: hi\n"
    skip_rows.append(shown.count(b"\n"))
    shown += b"run: task ?\n" + GLAZE_PROMPT
    check_grid("run hello, in the terminal")
    # exit: the kernel starts it again.
    type_text(st, "exit\n")
    shown += b"exit\nbye (the kernel will restart me)\n\n\x1b[1;33m[glaze restarted by the kernel, restart #1]\x1b[0m\n" + GLAZE_PROMPT
    check_grid("glaze restarted after exit")
    # Maximized: more cells; put back: the same ones, the same lines.
    title = (TERM_X + 200, TERM_Y + TITLE_H // 2)
    (f,) = expect_after(lambda: (click(*title, away=False), click(*title)), r"term: (\d+)x(\d+) cells\n")
    check(int(f[1]) > TERM_COLS and int(f[2]) > TERM_ROWS, "more cells, maximized", f[0])
    time.sleep(0.6)  # not a double click with the last
    expect_after(lambda: (click(w // 2, TITLE_H // 2, away=False), click(w // 2, TITLE_H // 2)), rf"term: {TERM_COLS}x{TERM_ROWS} cells\n")
    check_grid("put back: the same lines")
    # The close button: the terminal and its glaze end.
    x, y = control(TERM_X, width, 1)
    expect_after(lambda: click(x, TERM_Y + y), r"term: closed\n", r"shell: Terminal ended\n")
    check(m.run("ps").count(" glaze ") == tasks, "its glaze ended too", m.run("ps"))
    # The shell started it with its own `data` folder on /disk, made then.
    out = m.run("ls /disk/var/apps")
    check("image" in out, "the terminal's data folder", out)
    check("was killed" in m.run(f"kill {job[1]}"), "kill the shell")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the terminal")


EDIT_X, EDIT_Y, EDIT_COLS, EDIT_ROWS = 160, 80, 90, 28  # initrd/etc/apps


def test_editor(m, st):
    """The text editor, `edit`, started from its desktop icon (it is in the
    image, so the shell gives it the documents folder, /disk/home, without
    asking). Typed text is kept: Ctrl+S asks for a name in the status line,
    saves there (written beside, then renamed), and the file is what was
    typed, with a final newline. Ctrl+O opens it again, two lines. Changed
    text is not lost to Ctrl+Q without an answer: n keeps the window, y ends
    it."""
    check(m.run("display on").startswith("display: on"), "display on")
    shot(st)
    use_tablet(st)

    def at(x, y, *events):
        w, h, _ = shot(st)
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def click(x, y):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))

    def expect_after(action, *patterns, timeout=5):
        start = len(m.text())
        action()
        return [since(m, start, p, timeout) for p in patterns]

    start = len(m.text())
    out = m.run("start -s +display +fs +time +diskfs shell")
    job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
    check(job, "start shell", out)
    since(m, start, rf"shell: desktop, {len(APPS)} apps\n", 10)
    icon = (DESK_PAD + CELL_W // 2, DESK_PAD + 30 + APPS.index("Editor") * CELL_H)
    expect_after(lambda: (click(*icon), click(*icon)),
                 r"shell: started Editor\n", rf"edit: surface (\d+), {EDIT_COLS}x{EDIT_ROWS} cells at \d+,\d+ \(clay\)\n", timeout=10)
    time.sleep(0.5)
    # Typed, and saved under a name asked for in the status line.
    type_text(st, "Hello kiln\nsecond line")
    expect_after(lambda: (sendkeys(st, "ctrl-s"), time.sleep(0.3), type_text(st, "note.txt\n")),
                 r"edit: saved note.txt \(23 bytes\)\n")
    out = m.run("cat /disk/home/note.txt")
    check(out == "Hello kiln\nsecond line\n", "the saved file", out)
    check("note.txt.tmp~" not in m.run("ls /disk/home"), "the temporary file is gone", m.run("ls /disk/home"))
    # Opened again (the text is saved, so nothing is asked first).
    expect_after(lambda: (sendkeys(st, "ctrl-o"), time.sleep(0.3), type_text(st, "note.txt\n")),
                 r"edit: opened note.txt \(2 lines\)\n")
    # Save as, over the name it has: the picker asks before replacing it
    # (the first Enter), and saves on the second.
    type_text(st, "!")
    sendkeys(st, "ctrl-shift-s")
    time.sleep(0.4)
    start_ = len(m.text())
    sendkeys(st, "ret")
    time.sleep(0.6)
    check("edit: saved" not in m.text()[start_:], "the picker asks before replacing a file")
    expect_after(lambda: sendkeys(st, "ret"), r"edit: saved note.txt \(\d+ bytes\)\n")
    # A change and Ctrl+Q: asked; n keeps the window, y closes it.
    type_text(st, "x")
    sendkeys(st, "ctrl-q")
    time.sleep(0.3)
    type_text(st, "n")
    time.sleep(0.5)
    check("edit: closed" not in m.text()[start:], "n keeps the window")
    expect_after(lambda: (sendkeys(st, "ctrl-q"), time.sleep(0.3), type_text(st, "y")),
                 r"edit: closed\n", r"shell: Editor ended\n")
    check(m.run("cat /disk/home/note.txt") == "Hello kiln\nsecond line\n", "the file is as saved, not as discarded")
    check("was killed" in m.run(f"kill {job[1]}"), "kill the shell")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the editor")


def test_clipboard(m, st):
    """The clipboard the display server keeps, shared by every program.
    Text copied in the editor (select all, Ctrl+C) is what `display clip`
    says; text put there with `display clip` is pasted into the editor by
    Ctrl+V (and saved). In the terminal a triple click selects a line
    (drawn highlighted) and Ctrl+Shift+C copies it; Ctrl+Shift+V types the
    clipboard into the terminal's glaze, which runs it."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.02)

    def click(x, y, away=True):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        if away:
            at(w - 1, h - 1)

    def expect_after(action, *patterns, timeout=5):
        start = len(m.text())
        action()
        return [since(m, start, p, timeout) for p in patterns]

    check(m.run("display clip").startswith("display: clipboard: 0 bytes"), "starts empty", m.run("display clip"))
    start = len(m.text())
    out = m.run("start -s +display +fs +time +diskfs shell")
    job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
    check(job, "start shell", out)
    since(m, start, rf"shell: desktop, {len(APPS)} apps\n", 10)
    # The editor: copy out, paste in.
    icon = (DESK_PAD + CELL_W // 2, DESK_PAD + 30 + APPS.index("Editor") * CELL_H)
    expect_after(lambda: (click(*icon, away=False), click(*icon)), r"edit: surface \d+, ", timeout=10)
    time.sleep(0.5)
    type_text(st, "from editor")
    sendkeys(st, "ctrl-a ctrl-c")
    out = wait_until(m, "display clip", lambda o: "from editor" in o)
    check(out == "display: clipboard: 11 bytes\nfrom editor\n", "the editor's copy", out)
    check(m.run("display clip pasted text") == "display: clipboard set, 11 bytes\n", "set from glaze")
    sendkeys(st, "ctrl-a ctrl-v ctrl-s")
    time.sleep(0.3)
    expect_after(lambda: type_text(st, "p.txt\n"), r"edit: saved p.txt \(12 bytes\)\n")
    check(m.run("cat /disk/home/p.txt") == "pasted text\n", "the editor pasted", m.run("cat /disk/home/p.txt"))
    expect_after(lambda: sendkeys(st, "ctrl-q"), r"edit: closed\n")
    # The terminal: select a line, copy; paste a command, run it.
    icon = (DESK_PAD + CELL_W // 2, DESK_PAD + 30)
    expect_after(lambda: (click(*icon, away=False), click(*icon)), r"term: surface \d+, ", timeout=10)
    time.sleep(1)
    type_text(st, "echo selectme\n")
    time.sleep(0.5)
    open("build/test-sample-term.bin", "wb").write(b"x")
    rw, rh, _ = gfxref("term", "clay", "focused", TERM_COLS, TERM_ROWS, "build/test-sample-term.bin")
    ch = rh // TERM_ROWS
    gx, gy = TERM_X + TERM_PAD, TERM_Y + TITLE_H + TERM_PAD
    row = 4  # the banner's 3 lines, the prompt's, then what echo printed
    px_, py_ = gx + 10, gy + row * ch + ch // 2
    for _ in range(3):
        at(px_, py_, btn("left", True))
        at(px_, py_, btn("left", False))
    _, _, px = shot(st)
    far = gx + 600  # a cell past the text, in the selected row
    check(px(far, py_) != px(far, gy + (row + 3) * ch + ch // 2), "the selected line is drawn highlighted")
    sendkeys(st, "ctrl-shift-c")
    out = wait_until(m, "display clip", lambda o: "selectme" in o)
    check(out == "display: clipboard: 8 bytes\nselectme\n", "the terminal's copy", out)
    at(w - 1, h - 1)
    m.run("echo here > /disk/clipfile")
    check("clipfile" in m.run("ls /disk"), "a file to remove")
    check(m.run("display clip rm /disk/clipfile") == "display: clipboard set, 17 bytes\n", "set a command")
    click(TERM_X + 300, TERM_Y + TITLE_H + 100)
    sendkeys(st, "ctrl-shift-v")
    time.sleep(0.2)
    type_text(st, "\n")
    out = wait_until(m, "ls /disk", lambda o: "clipfile" not in o, timeout=5)
    check("clipfile" not in out, "the terminal pasted a command and ran it", out)
    x, y = control(TERM_X, rw + 2 * TERM_PAD, 1)
    expect_after(lambda: click(x, TERM_Y + y), r"term: closed\n", r"shell: Terminal ended\n")
    check("was killed" in m.run(f"kill {job[1]}"), "kill the shell")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the clipboard")


EXPLORER_X, EXPLORER_Y = 180, 100  # initrd/etc/apps


def test_explorer(m, st):
    """The file explorer, `explorer`, started from its desktop icon (it is
    in the image, so the shell gives it the documents folder and the disk,
    and may start programs). It lists the documents; Ctrl+Shift+N makes a
    folder named in its row; F2 renames a file; Ctrl+C, Ctrl+V copies it, and
    Ctrl+X, Ctrl+V moves the copy into another folder; Enter on a file starts the
    editor on it; Delete asks, and y removes it; the System place is
    read-only. Ctrl+Q ends it."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.03)

    def click(x, y, away=True):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        if away:
            at(w - 1, h - 1)

    def expect_after(action, *patterns, timeout=5):
        start = len(m.text())
        action()
        return [since(m, start, p, timeout) for p in patterns]

    m.run("echo hello > /disk/home/aa.txt")
    start = len(m.text())
    out = m.run("start -s +display +fs +time +diskfs shell")
    job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
    check(job, "start shell", out)
    since(m, start, rf"shell: desktop, {len(APPS)} apps\n", 10)
    icon = (DESK_PAD + CELL_W // 2, DESK_PAD + 30 + APPS.index("Files") * CELL_H)
    expect_after(lambda: (click(*icon, away=False), click(*icon)), r"explorer: surface \d+, 720x460 at \d+,\d+ \(clay\)\n", timeout=10)
    time.sleep(0.5)
    # A folder, named where it is.
    sendkeys(st, "ctrl-shift-n")
    time.sleep(0.3)
    for _ in range(len("New folder")):
        sendkeys(st, "backspace", gap=0.02)
    type_text(st, "photos")
    sendkeys(st, "ret")
    out = wait_until(m, "ls /disk/home", lambda o: "photos/" in o)
    check("New folder" not in out, "the folder was named", out)
    # Down to aa.txt (folders come first, then names), rename it.
    sendkeys(st, "down f2")
    time.sleep(0.3)
    for _ in range(len("aa.txt")):
        sendkeys(st, "backspace", gap=0.02)
    type_text(st, "todo.txt")
    sendkeys(st, "ret")
    out = wait_until(m, "ls /disk/home", lambda o: "todo.txt" in o)
    check("aa.txt" not in out, "the file was renamed", out)
    # Copy it where it is (a new name), then move the copy into photos.
    expect_after(lambda: sendkeys(st, "ctrl-c ctrl-v"), r"explorer: copied todo copy.txt\n")
    check("todo copy.txt" in m.run("ls /disk/home"), "the copy", m.run("ls /disk/home"))
    sendkeys(st, "ctrl-x home ret")  # the copy is selected; photos is first
    time.sleep(0.3)
    expect_after(lambda: sendkeys(st, "ctrl-v"), r"explorer: moved todo copy.txt\n")
    check("todo copy.txt" in m.run("ls /disk/home/photos"), "moved into photos", m.run("ls /disk/home/photos"))
    check("todo copy.txt" not in m.run("ls /disk/home"), "and gone from where it was", m.run("ls /disk/home"))
    sendkeys(st, "backspace end")  # up a folder; the last file is todo.txt
    time.sleep(0.3)
    # Enter opens it in the editor.
    expect_after(lambda: sendkeys(st, "ret"), r"explorer: opened todo.txt in the editor\n", r"edit: opened todo.txt \(1 lines\)\n", timeout=10)
    time.sleep(0.5)
    expect_after(lambda: sendkeys(st, "ctrl-q"), r"edit: closed\n")
    # Delete asks first: n keeps it, y removes it.
    sendkeys(st, "delete")
    time.sleep(0.2)
    type_text(st, "n")
    time.sleep(0.3)
    check("todo.txt" in m.run("ls /disk/home"), "n keeps the file")
    sendkeys(st, "delete")
    time.sleep(0.2)
    type_text(st, "y")
    wait_until(m, "ls /disk/home", lambda o: "todo.txt" not in o)
    expect_after(lambda: sendkeys(st, "ctrl-q"), r"explorer: closed\n", r"shell: Files ended\n")
    check("was killed" in m.run(f"kill {job[1]}"), "kill the shell")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the explorer")


WIDGETS_X, WIDGETS_Y = 240, 140  # initrd/etc/apps


def widgets_ref(script):
    """The `widgets` window after `script` (gfxref's steps), drawn on the
    host: (w, h, px, where each widget is in the content area)."""
    path = "build/test-sample-widgets.txt"
    open(path, "w").write("\n".join(script) + "\n")
    out = subprocess.run([os.path.join(ROOT, "target", "release", "gfxref"), "build/test-sample-widgets.ppm", "widgets", "clay", path],
                         check=True, capture_output=True, text=True).stdout
    rects = {f[0]: tuple(map(int, f[1:])) for f in (l.split() for l in out.splitlines()) if len(f) == 5}
    data = open("build/test-sample-widgets.ppm", "rb").read()
    f = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h, rgb = int(f[1]), int(f[2]), data[f.end():]
    return w, h, lambda x, y: tuple(rgb[(y * w + x) * 3:(y * w + x) * 3 + 3]), rects


def test_widgets(m, st):
    """The toolkit's widgets (gfx::widget), in `widgets`, gfx's guest book
    started from its desktop icon: labels, two text fields and two
    buttons, laid out in rows. The name field has the focus, a caret in
    it; typing fills it (the USB keyboard's keys through the keymap), Tab
    moves on, a click on Sign signs, Enter in the message field too, and
    without a name it asks for one; Clear empties the fields. After each
    step every pixel of the window is what the same code draws on the
    host after the same input. The close button ends it."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def click(x, y, away=True):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        if away:
            at(w - 1, h - 1)

    def expect_after(action, *patterns, timeout=5):
        start = len(m.text())
        action()
        return [since(m, start, p, timeout) for p in patterns]

    script = ["focus"]
    rects = {}

    def check_window(what):
        """The window on the screen against the host's, after `script`."""
        rw, rh, ref, found = widgets_ref(script)
        rects.update(found)
        x0, y0 = WIDGETS_X - MARGIN, WIDGETS_Y - MARGIN
        for _ in range(30):  # until it has drawn it all
            _, _, px = shot(st)
            if all(px(x0 + x, y0 + y) == ref(x, y) for y in range(0, rh, 3) for x in range(0, rw, 2)):
                break
            time.sleep(0.1)
        compare_at(st, x0, y0, rw, rh, ref, what)
        return rw - 2 * MARGIN

    def press(widget):
        """Click the middle of `widget` (as gfxref's `click`)."""
        x0, y0, x1, y1 = rects[widget]
        click(WIDGETS_X + (x0 + x1) // 2, WIDGETS_Y + TITLE_H + (y0 + y1) // 2)
        script.append(f"click {widget}")

    at(w - 1, h - 1)
    start = len(m.text())
    out = m.run("start -s +display +fs +time +diskfs shell")
    job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
    check(job, "start shell", out)
    since(m, start, rf"shell: desktop, {len(APPS)} apps\n", 10)
    icon = (DESK_PAD + CELL_W // 2, DESK_PAD + 30 + APPS.index("Widgets") * CELL_H)
    _, f = expect_after(lambda: (click(*icon, away=False), click(*icon)), r"shell: started Widgets\n",
                        rf"widgets: surface (\d+), (\d+)x(\d+) at {WIDGETS_X},{WIDGETS_Y} \(clay\)\n", timeout=10)
    sid = int(f[1])
    wait_info(m, "the window focused", lambda i: i["focus"] == sid)
    width = check_window("the guest book, the name field focused")
    # Typed: into the name field; Tab: on to the message.
    type_text(st, "kiln")
    sendkeys(st, "tab")
    type_text(st, "Hello there")
    script += ["type kiln", "key tab", "type Hello there"]
    check_window("a name and a message typed")
    # Back to the name with Shift+Tab, the caret moved and a letter out.
    sendkeys(st, "shift-tab end left backspace")
    script += ["key backtab", "key end", "key left", "key backspace"]
    check_window("edited")
    (f,) = expect_after(lambda: press("sign"), r"widgets: signed by '(\w+)' \(1 so far\)\n")
    check(f[1] == "kin", "signed by the edited name", f[0])
    check_window("signed")
    expect_after(lambda: press("sign"), r"widgets: no name\n")
    check_window("asked for a name")
    # Enter in the message field signs too.
    type_text(st, "Ada")
    sendkeys(st, "ret")
    type_text(st, "Hi")
    expect_after(lambda: sendkeys(st, "ret"), r"widgets: signed by 'Ada' \(2 so far\)\n")
    script += ["type Ada", "key enter", "type Hi", "key enter"]
    check_window("signed again, with Enter")
    type_text(st, "x")
    script.append("type x")
    expect_after(lambda: press("clear"), r"widgets: cleared\n")
    check_window("cleared")
    # The close button.
    x, y = control(WIDGETS_X, width, 1)
    expect_after(lambda: click(x, WIDGETS_Y + y), r"widgets: closed\n", r"shell: Widgets ended\n")
    check("was killed" in m.run(f"kill {job[1]}"), "kill the shell")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the widgets")


def test_permissions(m, st):
    """The permission prompt: `netapp`, an installed package's app whose
    manifest asks for the network, is started from the start menu. The
    shell asks first: a popup as the host draws it (what it asks for, its
    reason, "random" in small type, Allow and Don't start). Don't start
    leaves it not started and saves nothing, so the prompt comes back;
    Allow saves the grant (`/disk/var/grants/netapp`), starts it, and the
    next start is without a prompt."""
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def click(x, y):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        at(w - 1, h - 1)

    def expect_after(action, *patterns, timeout=5):
        start = len(m.text())
        action()
        return [since(m, start, p, timeout) for p in patterns]

    add_netapp(st)
    out = tpkg(m, st, "install netapp")
    check("tpkg: netapp asks for: network\n" in out, "tpkg says what it asks for", out)
    apps = ("Terminal", "Editor", "Files", "Demo", "Fonts", "Netapp", "Widgets")  # the packages by name
    at(w - 1, h - 1)
    start = len(m.text())
    out = m.run("start -s +display +fs +time +diskfs +net +rng shell")
    job = re.search(r"start: job (\d+): task \d+ 'shell'\n", out)
    check(job, "start shell", out)
    since(m, start, rf"shell: desktop, {len(apps)} apps\n", 10)
    time.sleep(0.5)
    menu_h = 2 * MENU_PAD + (len(apps) + 1) * ITEM_H + MENU_SEP
    menu_y = h - BAR_H - menu_h - 4
    netapp = (BAR_PAD + MENU_W // 2, menu_y + MENU_PAD + apps.index("Netapp") * ITEM_H + ITEM_H // 2)

    def start_netapp():
        """Open the menu, click Netapp's line; the prompt's geometry."""
        expect_after(lambda: click(START_X, h - BAR_H // 2), r"shell: menu open\n")
        time.sleep(0.2)
        return expect_after(lambda: click(*netapp), r"shell: menu closed\n", r"shell: Netapp asks for: network\n",
                            r"shell: prompt at (\d+),(\d+) (\d+)x(\d+): allow (\d+),(\d+),(\d+),(\d+) deny (\d+),(\d+),(\d+),(\d+)\n")[2]

    f = start_netapp()
    x, y, pw, ph = (int(f[i]) for i in range(1, 5))
    allow, deny = [tuple(int(f[i]) for i in range(a, a + 4)) for a in (5, 9)]
    time.sleep(0.3)
    rw, rh, ref = gfxref("prompt", "-", "Netapp", "Also uses: random", "Use the network=to get the pages you ask for")
    check((rw, rh) == (pw, ph), "the reference as large as the popup", (rw, rh, pw, ph))
    compare_at(st, x, y, rw, rh, ref, "the permission prompt")
    mid = lambda r: ((r[0] + r[2]) // 2, (r[1] + r[3]) // 2)
    # Don't start: nothing is started or saved.
    expect_after(lambda: click(*mid(deny)), r"shell: Netapp not started\n")
    check("no such" in m.run("ls /disk/var/grants/netapp").lower() or "E_" in m.run("ls /disk/var/grants/netapp"), "nothing saved", m.run("ls /disk/var/grants"))
    # The prompt comes back; Allow saves and starts.
    start_netapp()
    time.sleep(0.3)
    expect_after(lambda: click(*mid(allow)), r"shell: Netapp allowed: network\n", r"shell: started Netapp\n")
    check(m.run("cat /disk/var/grants/netapp") == "netapp network\n", "the grant", m.run("cat /disk/var/grants/netapp"))
    time.sleep(0.5)
    # Allowed: the next start has no prompt.
    expect_after(lambda: click(START_X, h - BAR_H // 2), r"shell: menu open\n")
    time.sleep(0.2)
    start = len(m.text())
    click(*netapp)
    since(m, start, r"shell: started Netapp\n", 5)
    check("asks for" not in m.text()[start:], "no prompt the second time", m.text()[start:])
    check("was killed" in m.run(f"kill {job[1]}"), "kill the shell")
    m.run("rm /disk/var/grants/netapp")
    out = tpkg(m, st, "remove netapp")
    check("removed netapp" in out, "remove netapp", out)
    check(m.run("display off") == "display: off\n", "display off")


def test_glaze_permission_popup(m, st):
    """glaze's permission popup: with the screen on, `run netapp` (an
    installed program that asks for the network) shows `permask`: the
    popup as the host draws it, over the screen. Don't start leaves the
    program not started; Allow starts it, with the network. With the
    screen off, glaze only says what it asks for and starts it."""
    add_netapp(st)
    out = tpkg(m, st, "install netapp")
    check("netapp asks for: network" in out, "install netapp", out)
    out = m.run("run netapp")
    check("run: netapp asks for network (not given)\n" in out and "popup" not in out, "screen off: only said", out)
    check(m.run("display on").startswith("display: on"), "display on")
    w, h, _ = shot(st)
    use_tablet(st)

    def at(x, y, *events):
        qmp(st.qmp, "input-send-event", events=[{"type": "abs", "data": {"axis": "x", "value": -(-x * 32767 // (w - 1))}},
                                                {"type": "abs", "data": {"axis": "y", "value": -(-y * 32767 // (h - 1))}},
                                                *events])
        time.sleep(0.05)

    def click(x, y):
        at(x, y, btn("left", True))
        at(x, y, btn("left", False))
        at(w - 1, h - 1)

    def ask():
        """Start `run netapp`; the popup's geometry."""
        start = len(m.text())
        m.type("run netapp\r")
        f = since(m, start, r"permask: netapp asks at (\d+),(\d+) (\d+)x(\d+): allow (\d+),(\d+),(\d+),(\d+) deny (\d+),(\d+),(\d+),(\d+)\n", 10)
        return start, [int(f[i]) for i in range(1, 13)]

    mid = lambda r: ((r[0] + r[2]) // 2, (r[1] + r[3]) // 2)
    at(w - 1, h - 1)
    start, g = ask()
    x, y, pw, ph = g[:4]
    allow, deny = tuple(g[4:8]), tuple(g[8:12])
    time.sleep(0.3)
    rw, rh, ref = gfxref("prompt", "-", "netapp", "Also uses: random", "Use the network=to get the pages you ask for")
    check((rw, rh) == (pw, ph), "the reference as large as the popup", (rw, rh, pw, ph))
    compare_at(st, x, y, rw, rh, ref, "glaze's permission popup")
    click(*mid(deny))
    m.expect(re.escape(PROMPT), 10)
    out = m.text()[start:]
    check("netapp not started" in out and "exited" not in out, "Don't start", out)
    start, g = ask()
    time.sleep(0.3)
    click(*mid(tuple(g[4:8])))
    m.expect(re.escape(PROMPT), 15)
    out = m.text()[start:]
    check(re.search(r"permask: allowed\n", out) and re.search(r"task \d+ 'netapp' exited", out), "Allow starts it", out)
    check(m.run("display off") == "display: off\n", "display off")
    out = tpkg(m, st, "remove netapp")
    check("removed netapp" in out, "remove netapp", out)
