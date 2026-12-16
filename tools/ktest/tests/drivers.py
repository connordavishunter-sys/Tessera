"""PCI and the device drivers: edu, rng, USB and the console's input."""

import re
import time

from ktest.check import check
from ktest.qemu import hmp, qmp
from ktest.session import PROMPT
from ktest.shell import free_kib, raw, since


def sendkeys(st, keys, gap=0.05, hold=None):
    """Type on QEMU's USB keyboard (QEMU key names, space separated), each
    key held for `hold` ms (QEMU's default: 100)."""
    for k in keys.split():
        hmp(st.monitor, "sendkey " + k + (f" {hold}" if hold else ""))
        time.sleep(gap)


def spell(text):
    names = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret"}
    return " ".join(names.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text)


def test_usb(m, st):
    """`usb` lists the controller (MSI-X, entry 0 aimed at an MSI vector,
    64-79, at the local APIC) and the keyboard on its port."""
    out = m.run("usb")
    f = re.search(r"^usb: 00:0\d\.0 1b36:000d xHCI, 8 ports, MSI-X \(vector (\d+)\), 3 devices$", out, re.M)
    check(f, "no controller line", out)
    check(64 <= int(f[1]) < 80, f"MSI-X entry 0 has vector {f[1]}", out)
    check(re.search(r"^usb: 00:0\d\.0 port \d: 0627:0001 \w+ speed, keyboard, typing into the console \(\d+ reports\)$",
                    out, re.M), "no keyboard line", out)
    check(re.search(r"^usb: 00:0\d\.0 port \d: 0627:0001 \w+ speed, HID device, a pointer \(absolute\) for the input "
                    r"server \(\d+ reports\)$", out, re.M), "no tablet line", out)
    check(re.search(r"^usb: 00:0\d\.0 port \d: 0627:0001 \w+ speed, mouse, a pointer \(relative\) for the input "
                    r"server \(\d+ reports\)$", out, re.M), "no mouse line", out)


def test_usb_poke(m, st):
    """The kernel maps the xHCI controller's MSI-X table read-only into the
    driver: writing it is a page fault. The kernel releases the controller
    (MSI-X off), restarts the driver, which binds MSI-X again, and typing
    on the USB keyboard still works."""
    start = m.pos
    out = m.run("usb poke", timeout=15)
    check("usb poke: E_DEAD" in out, "the driver's write to its MSI-X table didn't kill it", out)
    m.pos = start  # the kernel's lines may come before or after the prompt
    m.expect(r"kiln: PCI 00:0\d\.0 released: its driver died \(bus mastering off, MSI off\)", 10)
    m.expect(r"kiln: restarted task \d+ 'xhci'", 10)
    m.expect(r"usb: ready, 1 controller, 1 keyboard", 15)
    check("protection violation on write" in m.text(), "the kernel's log doesn't show a write fault", m.tail())
    test_usb(m, st)
    sendkeys(st, spell("echo after-poke\n"))
    m.expect(r"\nafter-poke\n", 10)


def test_usb_keyboard(m, st):
    """Typing on a USB keyboard: QEMU's key events go to its usb-kbd, the
    xhci driver gets the reports by MSI and types into the console, and
    glaze sees an ordinary line. Shift, Ctrl-C and keys held down (repeat)."""
    start = m.pos
    sendkeys(st, spell("echo Typed-on-USB\n"))
    m.expect(r"\nTyped-on-USB\n", 10)
    m.expect(re.escape(PROMPT), 10)
    # Ctrl-C drops the line.
    sendkeys(st, spell("echo never") + " ctrl-c")
    m.expect(r"\^C\n", 10)
    m.expect(re.escape(PROMPT), 10)
    # A key held for a second repeats (after 500 ms, every 33 ms).
    sendkeys(st, spell("echo "))
    hmp(st.monitor, "sendkey x 1000")
    time.sleep(1.3)
    sendkeys(st, "ret")
    f = m.expect(r"\n(x+)\n", 10)
    check(10 <= len(f[1]) <= 40, f"holding x for 1 s typed {len(f[1])} of them, expected about 16")
    m.expect(re.escape(PROMPT), 10)
    check("never" not in m.text()[start:].replace("echo never", ""), "the ^C'd line ran", m.text()[start:])


def test_usb_long_line(m, st):
    """Hundreds of reports: the keyboard's transfer ring (255 TRBs) and the
    event ring (256) both wrap around, which needs the cycle bits right."""
    # Three lines of 65 keys (glaze's lines hold 128 bytes): about 400
    # reports. Keys are held briefly, so they don't overlap.
    for i in range(3):
        text = "ab" * 30
        sendkeys(st, spell(f"echo {i}{text}\n"), gap=0.03, hold=10)
        m.expect(rf"\n{i}{text}\n", 20)
        m.expect(re.escape(PROMPT), 10)
    out = m.run("usb")
    f = re.search(r"typing into the console \((\d+) reports\)", out)
    check(f and int(f[1]) > 300, "fewer than 300 reports: the rings didn't wrap", out)


def test_console_input_right(m, st):
    """Only the USB driver may type into the console: glaze's console handle
    lacks the INPUT right, so the kernel refuses its CON_INPUT."""
    out = m.run("call console INPUT injected")
    check("E_PERM" in out, "glaze could type into the console", out)


def test_pci(m, st):
    """`pci` lists the devices with their memory BARs (the xHCI's 64-bit BAR
    is above 4 GiB) and who claimed them; glaze, not a PCI task, can't
    claim one."""
    out = m.run("pci")
    check(re.search(r"^ *\d+ 00:02\.0 1234:11e8 QEMU unclassified device  bar0 0x[0-9a-f]+ 1M  MSI  \[edu\]$", out, re.M),
          "edu not listed as claimed by the edu driver", out)
    f = re.search(r"^ *\d+ 00:03\.0 1b36:000d Red Hat USB xHCI controller  bar0 (0x[0-9a-f]+) 16K  MSI-X  \[xhci\]$", out, re.M)
    check(f, "xHCI not listed with its BAR", out)
    check(int(f[1], 16) >= 1 << 32, f"xHCI BAR at {f[1]}, expected above 4 GiB (OVMF puts 64-bit BARs there)")
    check(re.search(r"^ *\d+ 00:04\.0 1b36:0010 Red Hat NVMe controller  bar0 0x[0-9a-f]+ 16K  MSI-X  \[nvme\]$", out, re.M),
          "NVMe not listed as claimed by the nvme driver", out)
    # The virtio entropy device: modern only (1af4:1044), its registers in
    # a 64-bit BAR, MSI-X.
    check(re.search(r"^ *\d+ 00:08\.0 1af4:1044 Red Hat unclassified device .* bar4 0x[0-9a-f]+ 16K  MSI-X  \[rng\]$", out, re.M),
          "the virtio entropy device not listed as claimed by the rng driver", out)
    # The virtio disk, the same way (1af4:1042).
    check(re.search(r"^ *\d+ 00:09\.0 1af4:1042 Red Hat storage controller .* bar4 0x[0-9a-f]+ 16K  MSI-X  \[vblk\]$", out, re.M),
          "the virtio disk not listed as claimed by the vblk driver", out)
    # The virtio network card (1af4:1041).
    check(re.search(r"^ *\d+ 00:0a\.0 1af4:1041 Red Hat Ethernet controller .* bar4 0x[0-9a-f]+ 16K  MSI-X  \[net\]$", out, re.M),
          "the virtio network card not listed as claimed by the net server", out)
    check("11 devices" in out, "not 11 devices", out)
    # Refused because glaze isn't a PCI task, whether or not someone else
    # has the device.
    for n in (0, 2):
        out = m.run(f"pci claim {n}")
        check(f"pci claim {n}: E_PERM" in out, f"glaze could claim device {n}", out)
    out = m.run("pci")
    check(not re.search(r"^ *0 .*\[", out, re.M), "the host bridge got an owner", out)


def test_edu(m, st):
    """The edu driver, a user task: its device's registers through a mapped
    BAR, a factorial finished by an MSI delivered as a message, DMA from and
    back into memory it got from the kernel, and the config writes the
    kernel refuses."""
    out = m.run("edu", timeout=15)
    check(re.search(r"edu: ok: id 1\.0; registers ok; 10! = 3628800 by MSI \(irq 16\); "
                    r"DMA 4096 bytes there and back at 0x[0-9a-f]+; BAR write E_PERM, MSI write E_PERM", out),
          "edu self-test failed", out)


def dma_in_use(m):
    out = m.run("stats")
    f = re.search(r"dma pool +(\d+) of 1024 pages in use", out)
    check(f, "no DMA line in stats", out)
    return int(f[1])


def test_edu_restart(m, st):
    """A driver that dies loses its device: the kernel turns bus mastering
    and MSI off, frees its MSI slot and DMA pages, and the restarted driver
    claims the device again and passes its self-test, with the same MSI
    slot and no DMA pages lost."""
    before = dma_in_use(m)
    start = m.pos
    out = m.run("edu crash", timeout=15)
    check("edu crash: E_DEAD" in out, "the crash call didn't fail with E_DEAD", out)
    m.pos = start  # the kernel's lines may come before or after the prompt
    m.expect(r"kiln: PCI 00:02\.0 released: its driver died \(bus mastering off, MSI off\)", 10)
    m.expect(r"kiln: restarted task \d+ 'edu'", 10)
    m.expect(r"kiln: PCI 00:02\.0 claimed by 'edu'", 10)
    test_edu(m, st)
    after = dma_in_use(m)
    check(after == before, f"DMA pages in use went from {before} to {after} across the restart")


def test_rng(m, st):
    """The virtio entropy driver, on the virtio library: it found the
    device, negotiated VERSION_1 and nothing else, and its self-test filled
    the whole queue in one notify, three rounds over (the ring's indexes
    wrap), each buffer exactly; READ gives as many bytes as asked, different
    each time, and refuses a bad count."""
    out = m.run("rng test", timeout=15)
    f = re.search(r"rng: ok: virtio rng 00:08\.0, features 0x100000000/0x[0-9a-f]+; "
                  r"queue 0: (\d+) entries, irq (\d+); 3 rounds of (\d+) reads \((\d+) bytes\), 1 notify each, (\d+) interrupts; "
                  r"peak (\d+) in flight\n", out)
    check(f, "rng self-test failed", out)
    n = int(f[1])
    check(n in (8, 16) and int(f[3]) == n, f"queue of {n} entries", out)
    check(int(f[4]) == 3 * sum(192 - s for s in range(n)), f"{f[4]} bytes", out)
    check(int(f[5]) >= 3, f"only {f[5]} interrupts for 3 rounds", out)
    seen = set()
    for want in (1, 32, 192):
        out = m.run(f"rng {want}")
        f = re.fullmatch(rf"rng: {want} bytes:((?: [0-9a-f]{{2}}){{{want}}})\n", out)
        check(f, f"rng {want}", out)
        check(want < 8 or set(f[1].split()) != {"00"}, f"rng {want} came back all zero", out)
        seen.add(f[1])
    check(len(seen) == 3, "two reads gave the same bytes")
    check(m.run("rng 32") != m.run("rng 32"), "two reads of 32 bytes were the same")
    for bad in (0, 193):
        check(m.run(f"rng {bad}") == f"rng {bad}: E_INVAL: asked for {bad} bytes, not 1 to 192\n",
              f"rng {bad} not refused, with the reason")
    check(raw(m, "call rng READ =4")[0] == "ok", "READ through call")


def test_rng_clients(m, st):
    """Four tasks reading at the same time, through copies of glaze's rng
    handle: their reads are in flight together (the driver's peak says
    so), each answered from its own buffer: 800 reads, none zero, no two
    alike."""
    before = free_kib(m)
    start = len(m.text())
    jobs = []
    up = re.search(r"^uptime\s+(\d+)\.(\d{3}) s", m.run("stats"), re.M)
    at = int(up[1]) * 1000 + int(up[2]) + 1000  # a second from now: all four started by then
    for i in range(4):
        out = m.run(f"start +rng hello rng 4 200 {at} {300 + 400 * i}")
        f = re.search(r"start: job (\d+): task \d+ 'hello'\n", out)
        check(f, "start hello rng", out)
        jobs.append(f[1])
    words = []
    since(m, start, r"hello: rng:(?: [0-9a-f]{8}){200}\n(?:.|\n)*hello: rng:(?: [0-9a-f]{8}){200}\n(?:.|\n)*"
                    r"hello: rng:(?: [0-9a-f]{8}){200}\n(?:.|\n)*hello: rng:(?: [0-9a-f]{8}){200}\n", timeout=20)
    for j in jobs:
        out = m.run(f"wait {j} 20000", timeout=30)
        check("exited with 0" in out, f"job {j}", out)
    lines = re.findall(r"hello: rng:((?: [0-9a-f]{8}){200})\n", m.text()[start:])
    check(len(lines) == 4, f"{len(lines)} of 4 readers reported", m.tail())
    for l in lines:
        words += l.split()
    check("00000000" not in words, "a read came back zero")
    check(len(set(words)) == len(words), f"{len(words) - len(set(words))} reads came back the same as another")
    out = m.run("rng test", timeout=15)
    f = re.search(r"peak (\d+) in flight", out)
    check(f and int(f[1]) >= 2, "reads from different clients were never in flight together", out)
    check(free_kib(m) == before, "leaked memory")


def test_rng_restart(m, st):
    """Crashing the rng driver: the kernel shuts the device off and releases
    it, and the restarted driver resets it, sets its queue up again, and
    works."""
    start = len(m.text())
    out = m.run("rng crash", timeout=15)
    check("rng crash: E_DEAD" in out, "the crash call didn't fail with E_DEAD", out)
    since(m, start, r"kiln: PCI 00:08\.0 released: its driver died \(bus mastering off, MSI off\)")
    since(m, start, r"kiln: restarted task \d+ 'rng'")
    since(m, start, r"kiln: PCI 00:08\.0 claimed by 'rng'")
    test_rng(m, st)


def watch(m, st, ms, act):
    """Run `input watch` for `ms` while `act()` works QEMU's devices; the
    event lines and the summary's (events, wakeups, dropped)."""
    m.type(f"input watch {ms}\r")
    m.expect(rf"input: watching for {ms} ms\n")
    start = m.pos
    act()
    end = m.expect(re.escape(PROMPT), 10)
    out = m.text()[start:end.start()]
    f = re.search(r"^input: (\d+) events in (\d+) wakeups, (\d+) dropped$", out, re.M)
    check(f, "no summary", out)
    return [l for l in out.splitlines() if l.startswith("input: ") and l != f[0]], tuple(map(int, f.groups())), out


def test_input(m, st):
    """The input server: the USB driver feeds it every key (modifiers too),
    the mouse's motion and buttons and the tablet's positions (scaled to
    0..32767) and buttons; a subscriber (glaze's `input watch`) is woken by
    a notification and reads them in order. (Shift alone: a key that types
    nothing, and F1, which the driver doesn't type, so the console's line
    stays empty. QEMU's mouse_move is
    relative, so it reaches the mouse whichever is active; the tablet's
    position comes by QMP.)"""
    out = m.run("input")
    f = re.fullmatch(r"input: (\d+) events fed in (\d+) messages, 0 subscribers, 0 dropped\n", out)
    check(f and int(f[1]) > 0, "the keys typed so far reached the input server", out)
    mice = hmp(st.monitor, "info mice")
    tablet = re.search(r"Mouse #(\d+): QEMU HID Tablet", mice)
    mouse = re.search(r"Mouse #(\d+): QEMU HID Mouse", mice)
    check(tablet and mouse, "QEMU's tablet and mouse", mice)

    def keys_and_mouse():
        sendkeys(st, "shift f1")
        hmp(st.monitor, f"mouse_set {mouse[1]}")
        hmp(st.monitor, "mouse_move 5 -3")
        time.sleep(0.1)
        hmp(st.monitor, "mouse_button 1")
        time.sleep(0.1)
        hmp(st.monitor, "mouse_button 0")
    lines, (n, wakeups, dropped), out = watch(m, st, 1000, keys_and_mouse)
    want = ["input: key 0xe1 down", "input: key 0xe1 up", "input: key 0x3a down", "input: key 0x3a up", "input: motion +5 -3", "input: button 1 down",
            "input: button 1 up"]
    rest = iter(lines)
    check(all(w in rest for w in want), "the keyboard's and mouse's events, in order", out)
    check(n == len(lines) and 1 <= wakeups <= n and dropped == 0, "the summary", out)

    def tablet_moves():
        hmp(st.monitor, f"mouse_set {tablet[1]}")
        for x, y, right in ((16384, 8192, None), (32767, 0, True), (32767, 0, False)):
            events = [{"type": "abs", "data": {"axis": "x", "value": x}},
                      {"type": "abs", "data": {"axis": "y", "value": y}}]
            if right is not None:
                events.append({"type": "btn", "data": {"button": "right", "down": right}})
            qmp(st.qmp, "input-send-event", events=events)
            time.sleep(0.1)
    lines, (n, wakeups, dropped), out = watch(m, st, 1000, tablet_moves)
    check("input: absolute 16384 8192" in lines, "the tablet's position, scaled", out)
    want = ["input: absolute 32767 0", "input: button 2 down", "input: button 2 up"]
    rest = iter(lines)
    check(all(w in rest for w in want), "the tablet's corner, then its right button down and up", out)
    check(not any(l.startswith("input: motion") for l in lines), "a tablet doesn't move relatively", out)
    out = m.run("input")
    check(re.fullmatch(r"input: \d+ events fed in \d+ messages, 0 subscribers, 0 dropped\n", out), "unsubscribed", out)
