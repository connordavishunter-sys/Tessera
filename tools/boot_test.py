#!/usr/bin/env python3
"""Boot kiln from altered ESPs and check how the loader and kernel cope.

Each scenario copies build/esp to build/boot-test/<name>/esp, changes it
(removes a file, corrupts the kernel, adds extra files...), boots it in QEMU
and waits for the expected outcome: a loader error, a kernel panic naming
the problem, or a normal boot to the glaze prompt. A scenario's boot stops as
soon as its outcome is known.

Run it through `make boot-test` (part of `make test`).

Exit status: 0 if every scenario passed, 1 otherwise.
"""

import argparse
import os
import re
import shutil
import struct
import sys
import time

from qemu_test import PROMPT, Machine, TestFailure, qemu_command

KILN = "kiln"


def expect_halt(m, pattern, timeout):
    """The loader halts after an error: wait for its message, then stop QEMU."""
    m.expect(pattern, timeout)
    m.expect(r"kiln-boot: cannot boot; halting", 5)
    if "kiln: microkernel booting" in m.text():
        raise TestFailure("the kernel ran anyway\n" + m.tail())


def expect_panic(m, pattern, timeout):
    """The kernel panics (and exits QEMU): its message must match `pattern`."""
    try:
        m.expect(r"\*\*\* KERNEL PANIC", timeout)
    except TestFailure as e:
        if "kernel panic" not in str(e):
            raise
    m.wait_exit(5)
    text = m.text()
    panic = text[text.index("*** KERNEL PANIC"):]
    if not re.search(pattern, panic):
        raise TestFailure(f"panic message does not match {pattern!r}\n" + m.tail())


def expect_prompt(m, timeout):
    m.expect(re.escape(PROMPT), timeout)


# ---------------------------------------------------------------------------
# Scenarios: each changes the ESP copy at `esp`, then checks the boot `m`.
# ---------------------------------------------------------------------------


def kernel_missing(esp):
    os.remove(os.path.join(esp, KILN, "kernel.elf"))
    return lambda m, t: expect_halt(m, r"kiln-boot: error: cannot read \\kiln\\kernel\.elf: not found", t)


def kernel_truncated(esp):
    path = os.path.join(esp, KILN, "kernel.elf")
    with open(path, "r+b") as f:
        f.truncate(4096)
    return lambda m, t: expect_halt(m, r"kiln-boot: error: \\kiln\\kernel\.elf: (segment outside the file|truncated)", t)


def kernel_not_elf(esp):
    shutil.copy(os.path.join(esp, KILN, "ping.kx"), os.path.join(esp, KILN, "kernel.elf"))
    return lambda m, t: expect_halt(m, r"kiln-boot: error: \\kiln\\kernel\.elf: not an ELF file", t)


def kernel_entry_in_data(esp):
    """An entry point outside the executable segments is refused."""
    path = os.path.join(esp, KILN, "kernel.elf")
    data = bytearray(open(path, "rb").read())
    phoff, = struct.unpack_from("<Q", data, 32)
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    for i in range(phnum):
        ptype, flags = struct.unpack_from("<II", data, phoff + i * phentsize)
        if ptype == 1 and not flags & 1:  # a PT_LOAD without execute
            vaddr, = struct.unpack_from("<Q", data, phoff + i * phentsize + 16)
            struct.pack_into("<Q", data, 24, vaddr)
            break
    else:
        raise TestFailure("kernel.elf has no data segment to point the entry at")
    open(path, "wb").write(data)
    return lambda m, t: expect_halt(m, r"kiln-boot: error: \\kiln\\kernel\.elf: entry point not in executable code", t)


def module_missing(esp):
    os.remove(os.path.join(esp, KILN, "ping.kx"))
    return lambda m, t: expect_panic(m, r"boot program 'ping' is missing: no \\kiln\\ping\.kx", t)


def module_corrupt(esp):
    path = os.path.join(esp, KILN, "glaze.kx")
    data = bytearray(open(path, "rb").read())
    data[len(data) // 2] ^= 0xFF  # inside a segment: the hash no longer matches
    open(path, "wb").write(data)
    def check(m, t):
        m.expect(r"kiln: could not load 'glaze': SHA-256 mismatch", t)
        expect_panic(m, r"failed to start task 'glaze'", t)
    return check


def extra_files(esp):
    """Files that are not KX images are ignored; any extra .kx is a module."""
    d = os.path.join(esp, KILN)
    open(os.path.join(d, "notes.txt"), "w").write("not a module\n")
    os.mkdir(os.path.join(d, "sub.kx"))  # a directory, not a file
    shutil.copy(os.path.join(d, "ping.kx"), os.path.join(d, "extra.kx"))

    def check(m, t):
        m.expect(r"kiln-boot: module extra \(\d+ bytes\)", t)
        m.expect(r"kiln: kernel image at .*, 6 boot modules", t)
        expect_prompt(m, t)
        for bad in ("module notes", "module sub"):
            if bad in m.text():
                raise TestFailure(f"loader took {bad!r}\n" + m.tail())
    return check


def no_ps2_controller(esp):
    """A machine without a PS/2 controller (common on new hardware): port
    0x64 reads 0xFF, and the console must not wait on it forever."""
    def check(m, t):
        expect_prompt(m, t)
        m.type("echo still-alive\r")
        m.expect(r"\nstill-alive\n", 10)
    return check, ["-machine", "i8042=off"]


SCENARIOS = [kernel_missing, kernel_truncated, kernel_not_elf, kernel_entry_in_data, module_missing, module_corrupt, extra_files, no_ps2_controller]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--qemu", default="qemu-system-x86_64")
    ap.add_argument("--ovmf-code", required=True)
    ap.add_argument("--ovmf-vars", required=True, help="pristine OVMF variable store (copied per boot)")
    ap.add_argument("--esp", default="build/esp")
    ap.add_argument("--accel", default="tcg", help="e.g. kvm,kernel-irqchip=split")
    ap.add_argument("--cpu", default="qemu64,+smep,+smap")
    ap.add_argument("--memory", default="256M")
    ap.add_argument("--work", default="build/boot-test")
    ap.add_argument("--boot-timeout", type=float, default=60)
    ap.add_argument("-k", metavar="SUBSTR", help="run only scenarios whose name contains SUBSTR")
    args = ap.parse_args()

    scenarios = [s for s in SCENARIOS if not args.k or args.k in s.__name__]
    shutil.rmtree(args.work, ignore_errors=True)
    passed = 0
    t0 = time.monotonic()
    for scenario in scenarios:
        name = scenario.__name__
        d = os.path.join(args.work, name)
        esp = os.path.join(d, "esp")
        shutil.copytree(args.esp, esp)
        vars_copy = os.path.join(d, "OVMF_VARS.fd")
        shutil.copy(args.ovmf_vars, vars_copy)
        check = scenario(esp)
        extra = []
        if isinstance(check, tuple):  # (check, extra QEMU arguments)
            check, extra = check
        cmd = qemu_command(args.qemu, args.accel, args.cpu, args.memory, args.ovmf_code, vars_copy, esp) + extra
        m = Machine(cmd, os.path.join(d, "serial.log"))
        start = time.monotonic()
        try:
            check(m, args.boot_timeout)
        except TestFailure as e:
            print(f"FAIL  {name}\n  {e}")
        else:
            passed += 1
            print(f"ok    {name} ({time.monotonic() - start:.1f} s)")
        finally:
            m.close()
    print(f"\n{passed}/{len(scenarios)} boot scenarios passed in {time.monotonic() - t0:.1f} s (logs: {args.work}/*/serial.log)")
    sys.exit(0 if passed == len(scenarios) else 1)


if __name__ == "__main__":
    main()
