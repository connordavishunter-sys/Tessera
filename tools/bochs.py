#!/usr/bin/env python3
"""Run kiln in Bochs: a second, slower emulator whose runs repeat exactly.

    bochs.py run     glaze on this terminal (Ctrl-] quits)
    bochs.py debug   the Bochs debugger on this terminal; serial to a log
    bochs.py test    a smoke suite, and a check that two boots match

Bochs (3.1 or later) boots kiln's ESP with its own OVMF build through its
fw_cfg device, from a disk image of the ESP made before each run. The machine is an
i440FX PC: no MCFG (PCI through ports 0xCF8/0xCFC), no virtio, NVMe or edu,
so those drivers report no device and carry on.

What makes a run repeat: Bochs keeps its own time from the instruction
count (`clock: sync=none`, a fixed `time0`, the VGA timer on that time
too), the disk image is the same byte for byte (fixed GUIDs and file
times, `mkfs.fat --invariant`), CPUID reports the TSC at that
rate (`cpuid_freq=ips`), Bochs runs without address-space randomization
(`setarch -R`: its own addresses otherwise leak into the run), and
RDRAND/RDSEED are hidden, since Bochs seeds
them from the host clock; kiln then draws its load addresses from the TSC.
Input over the serial socket arrives on host time, so a run with typing
repeats only up to the first key: `test` compares two boots to the prompt.

Bochs must be built with the debugger, x86-64 and the nogui display (see
the README); a distribution build may lack them or, built with -march
flags, crash in its CPUID emulation.
"""

import argparse
import os
import select
import shutil
import socket
import subprocess
import sys
import termios
import threading
import time
import tty

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

# The emulated instruction rate: Bochs time (and so kiln's) runs at this
# many instructions per second, whatever the host's speed.
IPS = 100_000_000
# Sat Jan  1 00:00:00 2000 UTC, so the RTC reads the same every run.
TIME0 = 946684800
CPU_MODEL = "tigerlake"


def find_bochs(path):
    exe = path or os.environ.get("BOCHS") or shutil.which("bochs")
    if not exe or not os.path.exists(exe):
        sys.exit("bochs.py: no Bochs found (give --bochs or set BOCHS)")
    return os.path.realpath(exe)


def find_ovmf(bochs, path):
    if path:
        return path
    for share in (os.path.join(os.path.dirname(bochs), "..", "share", "bochs"), "/usr/share/bochs"):
        f = os.path.join(share, "RELEASEX64_OVMF.fd")
        if os.path.exists(f):
            return os.path.realpath(f)
    sys.exit("bochs.py: no RELEASEX64_OVMF.fd beside Bochs (give --ovmf)")


# The boot disk: 130 cylinders of 16 heads and 63 sectors (Bochs finds the
# geometry of a flat image of whole cylinders itself), a GPT with one ESP.
DISK_SECTORS = 130 * 16 * 63
ESP_START = 2048
ESP_SECTORS = DISK_SECTORS - ESP_START - 34  # room for the backup GPT
# Fixed GUIDs and file times: the same ESP gives the same image, byte for byte.
DISK_GUID = "4B494C4E-0000-4000-8000-000000000001"
ESP_GUID = "4B494C4E-0000-4000-8000-000000000002"
ESP_TYPE = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
FILE_TIME = "2000-01-01 00:00:00 UTC"


def make_disk(esp, d):
    """The ESP as a disk image that repeats exactly. (Bochs's vvfat, which
    serves a folder as a disk, stamps it with the time of the run, and the
    firmware's FAT driver then takes a different number of instructions
    from one run to the next.)"""
    img = os.path.join(d, "disk.img")
    part = os.path.join(d, "esp.part")
    stage = os.path.join(d, "esp.stage")
    shutil.rmtree(stage, ignore_errors=True)
    shutil.copytree(esp, stage)
    for top, dirs, files in os.walk(stage):
        for n in dirs + files:
            subprocess.run(["touch", "-h", "-d", FILE_TIME, os.path.join(top, n)], check=True)
    # A killed Bochs leaves its lock on the image behind.
    for f in (img, img + ".lock", part):
        if os.path.exists(f):
            os.remove(f)
    quiet = dict(check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["mkfs.fat", "-F", "32", "--invariant", "-i", "4b494c4e", "-n", "KILN",
                    "-C", part, str(ESP_SECTORS // 2)], **quiet)
    for n in sorted(os.listdir(stage)):
        subprocess.run(["mcopy", "-s", "-m", "-i", part, os.path.join(stage, n), "::/"], **quiet)
    with open(img, "wb") as f:
        f.truncate(DISK_SECTORS * 512)
    table = (f"label: gpt\nlabel-id: {DISK_GUID}\n"
             f"start={ESP_START}, size={ESP_SECTORS}, type={ESP_TYPE}, uuid={ESP_GUID}\n")
    subprocess.run(["sfdisk", "-q", img], input=table.encode(), **quiet)
    with open(img, "r+b") as f, open(part, "rb") as p:
        f.seek(ESP_START * 512)
        shutil.copyfileobj(p, f)
    os.remove(part)
    shutil.rmtree(stage)
    return img


def bochsrc(path, args, ovmf, serial, log, disk):
    """Write a bochsrc; `serial` is the COM1 line's mode and device."""
    with open(path, "w") as f:
        f.write(f"""\
# Written by tools/bochs.py.
megs: {args.memory}
cpu: model={CPU_MODEL}, count=1, ips={IPS}, reset_on_triple_fault=0, cpuid_freq=ips, exclude_features="rdrand rdseed"
romimage: file={ovmf}, address=0xffc00000
fw_cfg: enabled=1
pci: enabled=1, chipset=i440fx, slot1=pcivga
vga: extension=vbe, update_freq=10, realtime=0
clock: sync=none, time0={TIME0}
display_library: nogui
ata0-master: type=disk, mode=flat, path={disk}
boot: disk
com1: enabled=1, {serial}
log: {log}
panic: action=fatal
error: action=report
info: action=report
debug: action=ignore
""")


def prepare(args):
    """build/bochs, with a fresh disk image of the ESP."""
    d = os.path.join(ROOT, "build", "bochs")
    os.makedirs(d, exist_ok=True)
    return d, make_disk(args.esp, d)


def continue_file(d):
    """A debugger command file that just starts the machine."""
    f = os.path.join(d, "continue")
    with open(f, "w") as out:
        out.write("c\n")
    return f


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def start(args, name, serial_port=None, serial_file=None, debug=False):
    """Start Bochs; COM1 on a TCP socket (Bochs waits for us to connect)
    or into a file. Returns (process, connected socket or None)."""
    bochs = find_bochs(args.bochs)
    d, disk = prepare(args)
    rc = os.path.join(d, f"{name}.bochsrc")
    if serial_port:
        serial = f"mode=socket-server, dev=127.0.0.1:{serial_port}"
    else:
        serial = f"mode=file, dev={serial_file}"
    bochsrc(rc, args, find_ovmf(bochs, args.ovmf), serial, os.path.join(d, f"{name}.log"), disk)
    # Without address-space randomization: Bochs lets something of its own
    # addresses reach the guest, and runs then differ (the firmware even
    # faults now and then).
    cmd = ([shutil.which("setarch"), "-R"] if shutil.which("setarch") else []) + [bochs, "-q", "-f", rc]
    # Bochs reads time0 in the host's time zone: the same in every run (and
    # on every host) only in a fixed one.
    env = dict(os.environ, TZ="UTC")
    if debug:
        return subprocess.Popen(cmd, env=env), None
    proc = subprocess.Popen(cmd + ["-rc", continue_file(d)], stdin=subprocess.DEVNULL, env=env,
                            stdout=open(os.path.join(d, f"{name}.out"), "wb"), stderr=subprocess.STDOUT)
    if not serial_port:
        return proc, None
    deadline = time.monotonic() + 30
    while True:
        try:
            return proc, socket.create_connection(("127.0.0.1", serial_port))
        except OSError:
            if proc.poll() is not None:
                why = "  (a crash: see bochs.py's docs on distribution builds)" if proc.returncode == -11 else ""
                sys.exit(f"bochs.py: Bochs exited with status {proc.returncode}{why}; "
                         f"see build/bochs/{name}.out and {name}.log")
            if time.monotonic() > deadline:
                proc.kill()
                sys.exit("bochs.py: Bochs never opened its serial socket")
            time.sleep(0.1)


# ---------------------------------------------------------------------------
# run and debug
# ---------------------------------------------------------------------------


def run(args):
    proc, sock = start(args, "run", serial_port=free_port())
    print("kiln in Bochs; Ctrl-] quits\r")
    fd = sys.stdin.fileno()
    saved = termios.tcgetattr(fd) if os.isatty(fd) else None
    try:
        if saved:
            tty.setraw(fd)
        while proc.poll() is None:
            r, _, _ = select.select([sock, fd], [], [], 0.2)
            if sock in r:
                data = sock.recv(4096)
                if not data:
                    break
                os.write(sys.stdout.fileno(), data)
            if fd in r:
                data = os.read(fd, 1024)
                if not data or b"\x1d" in data:
                    break
                sock.sendall(data)
    finally:
        if saved:
            termios.tcsetattr(fd, termios.TCSADRAIN, saved)
        if proc.poll() is None:
            proc.kill()
        proc.wait()
    print()


def debug(args):
    log = os.path.join(ROOT, "build", "bochs", "serial.log")
    os.makedirs(os.path.dirname(log), exist_ok=True)
    open(log, "w").close()
    print(f"The Bochs debugger: 'c' to run, Ctrl-C to stop, 'help' for commands.\n"
          f"Serial output goes to {os.path.relpath(log)} (tail -f it in another terminal).")
    proc, _ = start(args, "debug", serial_file=log, debug=True)
    proc.wait()


# ---------------------------------------------------------------------------
# test
# ---------------------------------------------------------------------------


def machine_class():
    import qemu_test

    class BochsMachine(qemu_test.Machine):
        """qemu_test's Machine over Bochs's serial socket. Bochs is far
        slower than QEMU, so every wait is longer by `slow`."""

        def __init__(self, proc, sock, log_path, slow):
            self.proc, self.sock, self.slow = proc, sock, slow
            self.log = open(log_path, "wb")
            self.raw, self.pos = "", 0
            self.cond = threading.Condition()
            self.reader = threading.Thread(target=self._read, daemon=True)
            self.reader.start()

        def _read(self):
            while True:
                try:
                    chunk = self.sock.recv(4096)
                except OSError:
                    chunk = b""
                if not chunk:
                    break
                self.log.write(chunk)
                self.log.flush()
                with self.cond:
                    self.raw += chunk.decode("utf-8", "replace")
                    self.cond.notify_all()
            with self.cond:
                self.cond.notify_all()

        def expect(self, pattern, timeout=15.0):
            return super().expect(pattern, timeout * self.slow)

        def type(self, s):
            self.sock.sendall(s.encode())

        def close(self):
            try:
                self.sock.close()
            except OSError:
                pass
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait()
            self.reader.join(2)
            self.log.close()

    return qemu_test, BochsMachine


def boot_to_prompt(qt, m, st):
    """What an i440FX PC under Bochs's OVMF looks like to kiln."""
    m.expect(r"kiln-boot: framebuffer \d+x\d+ at 0x[0-9a-f]+", timeout=st.boot_timeout)
    m.expect(r"kiln: microkernel booting")
    m.expect(r"kiln: ACPI 2\.0\+ \(BOCHS\), XSDT with \d+ tables\n")
    m.expect(r"kiln: NX on, SMEP on, SMAP on, kernel write protection on")
    m.expect(r"kiln: user tasks have the FPU: x87, SSE and AVX, saved with XSAVE\n")
    m.expect(r"kiln: task load addresses are random, from the TSC \(no RDRAND on this CPU\)")
    m.expect(r"kiln: tickless: TSC 100 MHz \(from CPUID 0x15\)")
    m.expect(r"kiln: PCI: no MCFG, configuration space through ports 0xCF8/0xCFC\n")
    m.expect(r"kiln: PCI 00:00\.0 8086:1237 Intel host bridge\n")
    f = m.expect(r"kiln: started tasks [\d, -]+ 'console' at 0x([0-9a-f]+)\s")
    st.boot_bases = {"console": int(f[1], 16)}
    m.expect(r"kiln: starting scheduler")
    for task in ("ping", "time", "glaze"):
        f = m.expect(rf"kiln: task \d+ 'init' spawned task \d+ '{task}' \(\d+ pages\) at 0x([0-9a-f]+)\s")
        st.boot_bases[task] = int(f[1], 16)
    m.expect(r"Type 'help' for a list of commands\.")
    m.expect(qt.re.escape(qt.PROMPT))
    # Bochs's UART sends at 115200 baud: the console found it slow, early
    # (while reprinting the kernel's log), and took the port over.
    qt.check("console: COM1 sends at line rate: output through interrupts, a 16-byte FIFO, the kernel's log relayed\n"
             in m.text(), "the console didn't switch to interrupts", m.tail())
    # ... without cutting short the byte its last probe sent (a FIFO reset
    # mid-byte comes out as a NUL).
    qt.check("\0" not in m.raw, "a byte was lost at the switch", m.tail())
    # The drivers whose devices this PC lacks say so; the rest come up.
    for line in (r"nvme: no NVMe controller\n", r"vblk: no virtio block device\n",
                 r"diskfs: no disk: nothing to mount\n",
                 r"acpi: ready: DSDT and 0 SSDTs in \d+ ms, \d+ KiB, SCI on IRQ 9, \d+ warnings?\n",
                 r"fs: mounted: replayed 0 chunks in \d+ us: 7 files, 2 directories, \d+ bytes\n",
                 r"init: started 'shout' \(filter upper\) as task \d+, pipe registered\n"):
        qt.wait_for(m, line, 20 * m.slow)


def test_clock(qt, m, st):
    """The CMOS clock starts at time0, not the host's time (qemu_test's
    `time` compares it with the host clock): within the minute OVMF takes."""
    f = qt.re.search(r"^cmos clock    (-?\d+) s since 1970 at (\d+) us uptime$", m.run("stats"), qt.re.M)
    qt.check(f and TIME0 <= int(f[1]) < TIME0 + 60, "stats: the CMOS clock at boot", f[0] if f else "")
    # Guest time, which runs far ahead of the host's while Bochs skips idle
    # stretches: some minutes on by now, but still 1 January 2000.
    secs, src = qt.time_now(m)
    qt.check(src == "from the CMOS clock" and int(f[1]) <= secs < TIME0 + 86400,
             f"the time service says {secs} ({src}), the CMOS clock was {f[1]}")


def test_poweroff(qt, m, st):
    """ACPI soft power-off ends Bochs."""
    m.type("poweroff\r")
    try:
        m.proc.wait(60 * m.slow)
    except subprocess.TimeoutExpired:
        raise qt.TestFailure("Bochs still running after poweroff\n" + m.tail())


# qemu_test's tests that hold on this machine, in their order there (later
# ones rely on earlier ones). The rest need QEMU: its monitor (screen, key
# presses, hot-plugged CPUs), or the q35 devices the harness adds. Left out
# too: `tickless`, which counts timer interrupts against QEMU's instant
# UART (here the console's transmit interrupts, arriving while glaze runs,
# set time-slice alarms) and times key presses in host time, which Bochs,
# skipping idle time, runs through many times faster; and `time`, which
# compares the CMOS clock with the host's (test_clock checks it here).
SUITE = [
    "echo", "unknown_command", "help", "ps", "load_bases", "handles", "stats", "ping_ipc",
    "syscall_preserves_registers", "fpu", "heap", "ipc_timeouts", "protocols",
    "handle_passing", "sleep", "crash_restarts_glaze",
    "exit_restarts_glaze", "nx_stack", "wx_text", "nx_rodata", "nx_data",
    "int80_is_gone", "ipc_after_restarts", "ping_restart", "trace",
    "pipelines", "wasm", "fs", "fs_redirect_pipelines", "fs_confinement",
    "fs_restart", "fs_cleaning", "fs_ramdisk", "spawn", "spawn_confined",
    "handle_names", "shm", "jobs",
]


def boot_serial(args, name):
    """Boot with COM1 into a file until glaze's prompt; return the output."""
    log = os.path.join(ROOT, "build", "bochs", f"{name}.serial")
    if os.path.exists(log):
        os.remove(log)
    proc, _ = start(args, name, serial_file=log)
    deadline = time.monotonic() + args.boot_timeout
    try:
        while time.monotonic() < deadline and proc.poll() is None:
            if os.path.exists(log) and b"kiln\x1b[0m> " in open(log, "rb").read():
                time.sleep(0.5)  # let the services finish starting
                break
            time.sleep(0.2)
        else:
            sys.exit(f"bochs.py: {name}: no prompt within {args.boot_timeout} s")
    finally:
        proc.kill()
        proc.wait()
    return open(log, "rb").read()


def test(args):
    t0 = time.monotonic()
    # Two boots from the same image print the same bytes, to the prompt:
    # the same load addresses, timings and order of the services' messages.
    a = boot_serial(args, "repeat1")
    b = boot_serial(args, "repeat2")
    n = min(len(a), len(b))
    prompt = b"kiln\x1b[0m> "
    cut = a.find(prompt) + len(prompt)
    same = a[:cut] == b[:cut]
    if not same:
        at = next(i for i in range(n) if a[i] != b[i])
        line = a[:at].count(b"\n") + 1
        print(f"FAIL  repeat\n  two boots differ at byte {at} (line {line}): build/bochs/repeat1.serial, repeat2.serial")
        sys.exit(1)
    print(f"ok    repeat ({time.monotonic() - t0:.1f} s): two boots print the same {cut} bytes")

    qt, BochsMachine = machine_class()
    qt.CONSOLE_STATES = ("recv-blocked", "ready")
    tests = [("boot", boot_to_prompt)] + [(n, getattr(qt, "test_" + n)) for n in SUITE] + [("clock", test_clock), ("poweroff", test_poweroff)]
    if args.k:
        last = max((i for i, (n, _) in enumerate(tests) if args.k in n), default=None)
        if last is None:
            sys.exit(f"no test matches {args.k!r}")
        tests = tests[: last + 1]
    proc, sock = start(args, "test", serial_port=free_port())
    m = BochsMachine(proc, sock, os.path.join(ROOT, "build", "bochs", "test.serial"), args.slow)
    st = qt.State(args.boot_timeout, args.esp)
    st.monitor = None
    passed = 0
    try:
        for name, fn in tests:
            start_t = time.monotonic()
            try:
                fn(qt, m, st) if fn in (boot_to_prompt, test_clock, test_poweroff) else fn(m, st)
            except qt.TestFailure as e:
                print(f"FAIL  {name}\n  {e}")
                break
            passed += 1
            print(f"ok    {name} ({time.monotonic() - start_t:.1f} s)")
    finally:
        m.close()
    for line in st.info:
        print(f"      {line}")
    print(f"\n{passed + 1}/{len(tests) + 1} passed in {time.monotonic() - t0:.1f} s (serial log: build/bochs/test.serial)")
    sys.exit(0 if passed == len(tests) else 1)


def mib(s):
    """'256', '256M' or '1G' in MiB."""
    s = s.strip().upper().removesuffix("B")
    scale = {"M": 1, "G": 1024}.get(s[-1:], None)
    return int(s[:-1]) * scale if scale else int(s)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("mode", choices=("run", "debug", "test"))
    ap.add_argument("--bochs", help="the Bochs binary (default: $BOCHS, then bochs on PATH)")
    ap.add_argument("--ovmf", help="Bochs's OVMF build (default: RELEASEX64_OVMF.fd beside Bochs)")
    ap.add_argument("--esp", default=os.path.join(ROOT, "build", "esp"))
    ap.add_argument("--memory", type=mib, default=256, help="MiB, or as QEMU takes it (256M, 1G)")
    ap.add_argument("--boot-timeout", type=float, default=600, help="seconds of host time")
    ap.add_argument("--slow", type=float, default=20, help="how much longer than QEMU each test waits")
    ap.add_argument("-k", metavar="SUBSTR", help="test: stop after the last test whose name contains SUBSTR")
    args = ap.parse_args()
    {"run": run, "debug": debug, "test": test}[args.mode](args)


if __name__ == "__main__":
    main()
