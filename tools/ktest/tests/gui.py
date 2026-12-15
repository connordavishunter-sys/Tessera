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
from ktest.shell import since
from ktest.tests.drivers import sendkeys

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


def reference(theme, focused):
    """The `fonts` window (frame, shadow and all) drawn on the host by
    tools/gfxref, over the desktop: (w, h, px)."""
    path = f"build/test-sample-{theme}.ppm"
    subprocess.run([os.path.join(ROOT, "target", "release", "gfxref"), path, theme] + (["focused"] if focused else []), check=True)
    data = open(path, "rb").read()
    f = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h, rgb = int(f[1]), int(f[2]), data[f.end():]
    return w, h, lambda x, y: tuple(rgb[(y * w + x) * 3:(y * w + x) * 3 + 3])


# The `fonts` window's content (gfx::sample::W, H) and the margin its
# shadow is in (gfx::theme's).
FONTS_W, FONTS_H, MARGIN = 520, 240, 24


def compare(st, x, y, theme, focused, what):
    """The `fonts` window with its frame at (x, y) against the host's."""
    sw, sh, ref = reference(theme, focused)
    time.sleep(0.2)
    _, _, px = shot(st)
    x, y = x - MARGIN, y - MARGIN
    bad = [(i, j, px(x + i, y + j), ref(i, j)) for j in range(sh) for i in range(sw) if px(x + i, y + j) != ref(i, j)]
    check(not bad, f"{what}: {len(bad)} of {sw * sh} pixels unlike the host's, e.g. (x, y, kiln, host) {bad[:3]}")
    check(len(set(ref(i, j) for j in range(0, sh, 3) for i in range(0, sw, 3))) > 50, f"{theme}: anti-aliased text, many shades")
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
