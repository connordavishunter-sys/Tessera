"""The framebuffer, read back: QEMU's screendump turned into text with the
console's own font, and a model terminal to compare it with."""

import os
import re
import time

from ktest.check import check
from ktest.kiln import ROOT
from ktest.qemu import screendump


FONT_RS = os.path.join(ROOT, "user", "drivers", "console", "src", "font.rs")
CW, CH = 8, 16
SCREEN_BG = (0x10, 0x18, 0x20)


def load_font():
    """The console's glyphs, parsed from user/drivers/console/src/font.rs: {char code: 16 rows}."""
    rows = re.findall(r"\[((?:0x[0-9a-f]{2}, ){15}0x[0-9a-f]{2})\]", open(FONT_RS).read())
    return {0x20 + i: [int(b, 16) for b in r.split(", ")] for i, r in enumerate(rows)}


def model_terminal(stream, cols, rows):
    """What the console's terminal shows after `stream`: (cells, cursor).
    Mirrors Term::put in user/drivers/console/src/main.rs, minus colours."""
    cells = [[" "] * cols for _ in range(rows)]
    cx = cy = 0
    esc = None

    def newline():
        nonlocal cx, cy
        cx, cy = 0, cy + 1
        if cy == rows:
            cells.pop(0)
            cells.append([" "] * cols)
            cy = rows - 1

    def put(c):
        nonlocal cx, cy, esc
        if esc == "esc":
            esc = "csi" if c == "[" else None
            return
        if esc == "csi":
            if c.isdigit() or c == ";":
                return
            if c == "J":
                for row in cells:
                    row[:] = [" "] * cols
                cx = cy = 0
            elif c == "H":
                cx = cy = 0
            esc = None
            return
        if c == "\x1b":
            esc = "esc"
        elif c == "\n":
            newline()
        elif c == "\r":
            cx = 0
        elif c == "\x08":
            cx = max(cx - 1, 0)
        elif c == "\t":
            for _ in range(4 - cx % 4):
                put(" ")
        else:
            cells[cy][cx] = c
            cx += 1
            if cx == cols:
                newline()

    for c in stream:
        put(c)
    return cells, (min(cx, cols - 1), cy)


def read_screen(w, h, rgb):
    """Read the text off a screenshot: each 8x16 cell is matched against the
    console font (ink is any pixel that isn't the background). Returns the
    rows as strings ('?' for a cell that matches no glyph, such as the
    cursor) and, per row, each cell's ink colour (None for a blank cell)."""
    font = {tuple(rows): chr(c) for c, rows in load_font().items()}
    bg = bytes(SCREEN_BG)
    lines, colors = [], []
    for y in range(h // CH):
        line, cols = [], []
        for x in range(w // CW):
            bits, ink = [], None
            for r in range(CH):
                off = ((y * CH + r) * w + x * CW) * 3
                b = 0
                for i in range(CW):
                    px = rgb[off + 3 * i : off + 3 * i + 3]
                    if px != bg:
                        b |= 0x80 >> i
                        ink = ink or px
                bits.append(b)
            line.append(font.get(tuple(bits), "?"))
            cols.append(ink)
        lines.append("".join(line))
        colors.append(cols)
    return lines, colors


def check_screen(m, st, what):
    """Compare every pixel of the text area with the model of the terminal:
    ink (anything but the background) where a glyph or the cursor has a set
    bit, background elsewhere."""
    time.sleep(0.5)  # the console writes to serial before it draws
    w, h, rgb = screendump(st.monitor, "build/test-screen.ppm")
    cols, rows = w // CW, h // CH
    stream = m.raw[m.raw.rindex("\x1b[2J\x1b[H"):]
    # The kernel's log lines (a task killed and restarted) go to serial
    # only once the console has the screen. One can land after glaze's
    # prompt: a restart a crash loop put off comes after the prompt.
    stream = re.sub(r"(?m)(^|(?<=> ))kiln: [^\n]*\n", "", stream)
    cells, (curx, cury) = model_terminal(stream, cols, rows)
    font = load_font()
    bg = bytes(SCREEN_BG)
    bad = []
    for y in range(rows):
        for x in range(cols):
            glyph = font.get(ord(cells[y][x]), [0] * 16)
            for r in range(CH):
                bits = 0xFF if (x, y) == (curx, cury) and r >= CH - 2 else glyph[r]
                off = ((y * CH + r) * w + x * CW) * 3
                for i in range(CW):
                    ink = rgb[off + 3 * i : off + 3 * i + 3] != bg
                    if ink != bool(bits & (0x80 >> i)):
                        bad.append((x, y, cells[y][x]))
                        break
                else:
                    continue
                break
    check(not bad, f"{what}: {len(bad)} cells differ from the model, e.g. "
          + ", ".join(f"({x},{y}) {c!r}" for x, y, c in bad[:8]))
    return cells
