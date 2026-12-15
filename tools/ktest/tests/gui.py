"""The display server: taking the screen from the console, the pointer, and
giving the screen back."""

import re
import time

from ktest.check import check
from ktest.qemu import hmp, qmp, screendump
from ktest.screen import check_screen, read_screen
from ktest.shell import since
from ktest.tests.drivers import sendkeys

INFO = (r"display: (?P<on>on|off), (?P<w>\d+)x(?P<h>\d+), pointer at (?P<x>\d+),(?P<y>\d+); (?P<surfaces>\d+) surfaces; "
        r"(?P<frames>\d+) frames drawn \((?P<composed>\d+) with clients' damage\), "
        r"(?P<events>\d+) input events, (?P<ticks>\d+) ticks \((?P<idle>\d+) idle\)\n")
TOP, BOTTOM = 0x1F3A5C, 0x0B1422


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
    """The background's colour on row `y` (as the server mixes it)."""
    def mix(s):
        a, b = TOP >> s & 0xFF, BOTTOM >> s & 0xFF
        n = (b - a) * y
        return a + (abs(n) // (h - 1)) * (1 if n >= 0 else -1)  # Rust's division: toward zero
    return (mix(16), mix(8), mix(0))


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
    and draws its background (every row the gradient's colour, no text)
    and the pointer, in the middle. The tablet puts the pointer where it
    points, the mouse moves it; it is redrawn on the frame tick, and the
    background is put back where it was. F12 gives the screen back: the
    console redraws all of its text, what glaze printed meanwhile
    included, exactly as it would have drawn it. A display server that
    crashes with the screen gives it back when it restarts."""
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
    # A display server that dies with the screen.
    m.run("display on")
    start = len(m.text())
    out = m.run("display crash")
    check("display: E_DEAD\n" in out, "the crash call", out)
    since(m, start, r"kiln: restarted task \d+ 'display'")
    wait_info(m, "off after the restart", lambda i: i["on"] == "off")
    check_screen(m, st, "after the display server's restart")


def pattern(x, y, w, h):
    """The demo client's picture at (x, y) of a w x h surface (RGB)."""
    return (x * 255 // (w - 1), y * 255 // (h - 1), 0x80)


def start_demo(m, w, h, x, y):
    out = m.run(f"start +display demo {w} {h} {x} {y}")
    f = re.search(r"start: job (\d+): task \d+ 'demo'\n", out)
    check(f, "start demo", out)
    m.expect(rf"demo: surface \d+, {w}x{h} at {x},{y}\n", 5)
    return f[1]


def check_surface(px, sx, sy, w, h, what, region=None):
    """Sample a grid of the surface at (sx, sy) (or of `region` of it:
    x0, y0, x1, y1) against the demo's picture."""
    x0, y0, x1, y1 = region or (0, 0, w, h)
    bad = [(x, y, px(sx + x, sy + y), pattern(x, y, w, h))
           for y in range(y0, y1, 7) for x in range(x0, x1, 9) if px(sx + x, sy + y) != pattern(x, y, w, h)]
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
    a = start_demo(m, 200, 120, 100, 80)
    b = start_demo(m, 160, 100, 250, 150)
    time.sleep(0.2)
    w, h, px = shot(st)
    check_surface(px, 100, 80, 200, 120, "the first surface", region=(0, 0, 150, 120))
    check_surface(px, 250, 150, 160, 100, "the second surface, on top where they overlap")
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
    check_surface(px, 250, 150, 160, 100, "the second, still there")
    check("was killed" in m.run(f"kill {b}"), "kill the second")
    wait_info(m, "no surfaces", lambda i: i["surfaces"] == 0)
    check(m.run("display off") == "display: off\n", "display off")
    check_screen(m, st, "after the surfaces")
