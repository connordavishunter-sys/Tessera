"""A running machine whose serial output the tests wait on and type into:
QEMU, kiln in user mode (a Linux process), or Bochs (tools/bochs.py)."""

import re
import subprocess
import threading
import time

from ktest.check import TestFailure


PROMPT = "kiln> "
ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
PANIC_EXIT = (0x10 << 1) | 1  # kernel: arch::qemu_exit(0x10)


class Machine:
    """A running QEMU whose serial output we can wait on and type into."""

    def __init__(self, cmd, log_path):
        self.log = open(log_path, "wb")
        self.proc = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
        )
        self.raw = ""  # everything received, decoded
        self.pos = 0  # how far into the cleaned text expect() has consumed
        self.cond = threading.Condition()
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        while True:
            chunk = self.proc.stdout.read1(4096)
            if not chunk:
                break
            self.log.write(chunk)
            self.log.flush()
            with self.cond:
                self.raw += chunk.decode("utf-8", "replace")
                self.cond.notify_all()
        with self.cond:
            self.cond.notify_all()

    def text(self):
        """All output so far, without colour codes or carriage returns."""
        return ANSI.sub("", self.raw).replace("\r", "")

    def expect(self, pattern, timeout=15.0):
        """Wait for `pattern` (a regex) after the last match; consume up to it."""
        rx = re.compile(pattern)
        deadline = time.monotonic() + timeout
        with self.cond:
            while True:
                text = self.text()
                m = rx.search(text, self.pos)
                panic = text.find("KERNEL PANIC", self.pos)
                if m and (panic < 0 or m.end() <= panic):
                    # What was expected came before any panic (both can
                    # arrive in one read).
                    self.pos = m.end()
                    return m
                if panic >= 0:
                    # The kernel exits QEMU right after printing; wait for
                    # that so the whole message is in the report.
                    self.cond.wait_for(lambda: not self.reader.is_alive(), timeout=3)
                    raise TestFailure("kernel panic:\n" + self.tail())
                if self.proc.poll() is not None and not self.reader.is_alive():
                    raise TestFailure(
                        f"QEMU exited (status {self.proc.returncode}) while waiting for "
                        f"{pattern!r}\n" + self.tail()
                    )
                left = deadline - time.monotonic()
                if left <= 0:
                    raise TestFailure(f"timed out waiting for {pattern!r}\n" + self.tail())
                self.cond.wait(min(left, 0.5))

    def type(self, s):
        """Type `s` on COM1 (the console driver turns \\r into \\n)."""
        self.proc.stdin.write(s.encode())
        self.proc.stdin.flush()

    def run(self, cmd, timeout=15.0):
        """Run a glaze command and return what it printed before the next prompt."""
        self.type(cmd + "\r")
        self.expect(re.escape(cmd) + "\n", timeout)  # glaze's echo of the line
        start = self.pos
        m = self.expect(re.escape(PROMPT), timeout)
        return self.text()[start : m.start()]

    def wait_exit(self, timeout):
        try:
            return self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            raise TestFailure(f"QEMU still running after {timeout} s\n" + self.tail())

    def tail(self, lines=25):
        t = self.text().rstrip("\n").split("\n")
        return "\n".join("    | " + l for l in t[-lines:])

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()
        self.reader.join(2)
        self.log.close()
