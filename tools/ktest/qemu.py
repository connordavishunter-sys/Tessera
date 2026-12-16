"""A QEMU session: the command line for the test machine, its HMP monitor
(screendumps, key presses, hot-plugged CPUs) and QMP (what HMP has no
command for: absolute pointer positions)."""

import json
import os
import re
import socket

from ktest.check import check


def hmp(path, cmd):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    s.settimeout(5)
    out = b""
    try:
        while not out.endswith(b"(qemu) "):
            out += s.recv(65536)
        s.sendall(cmd.encode() + b"\n")
        out = b""
        while not out.endswith(b"(qemu) "):
            out += s.recv(65536)
    finally:
        s.close()
    return out.decode(errors="replace")


def qmp(path, cmd, **args):
    """One QMP command on the socket at `path`; its "return" value."""
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    s.settimeout(5)
    f = s.makefile("rw")
    try:
        def reply():
            while True:
                r = json.loads(f.readline())
                if "event" not in r:
                    return r
        reply()  # the greeting
        for c, a in (("qmp_capabilities", {}), (cmd, args)):
            f.write(json.dumps({"execute": c, "arguments": a}) + "\n")
            f.flush()
            r = reply()
            check("return" in r, f"QMP {c}: {r}")
        return r["return"]
    finally:
        f.close()
        s.close()


def screendump(monitor, path):
    """The screen as (width, height, rgb bytes), from QEMU's monitor at the
    socket path `monitor`."""
    if os.path.exists(path):
        os.remove(path)
    hmp(monitor, f"screendump {os.path.abspath(path)}")
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    check(m, f"{path} is not a binary PPM")
    w, h = int(m[1]), int(m[2])
    return w, h, data[m.end():]


# QEMU's xHCI offers MSI-X only (its default): the kernel binds entry 0.
XHCI = "qemu-xhci,id=xhci,msi=off,msix=on"


def qemu_command(qemu, accel, cpu, memory, ovmf_code, ovmf_vars, esp, monitor=None,
                 serial=True, debug_exit=True, xhci=XHCI, usb_keyboard=False, acpi_table=None, nvme=None,
                 virtio_rng=True, vblk=None, usb_pointers=False, qmp=None, net="user"):
    """`monitor`: a Unix socket path for the HMP monitor (screendump), or None.
    `serial=False` gives the machine no COM1 at all, like most laptops.
    `debug_exit=False` leaves out the exit device, so a kernel panic halts
    instead of ending QEMU (to look at the screen afterwards). `net`: the
    virtio network card's backend options (QEMU's user networking: the
    host is 10.0.2.2), or None for no card."""
    mon = f"unix:{monitor},server,nowait" if monitor else "none"
    return [
        qemu,
        "-machine", "q35", "-accel", accel, "-cpu", cpu, "-m", memory,
        *(["-netdev", f"{net},id=net0", "-device", "virtio-net-pci,disable-legacy=on,netdev=net0,addr=0a.0"] if net else ["-net", "none"]),
        # One CPU, room to hot-add two more (an ACPI GPE: see test_acpi_sci).
        "-smp", "1,maxcpus=3",
        "-drive", f"if=pflash,format=raw,readonly=on,file={ovmf_code}",
        "-drive", f"if=pflash,format=raw,file={ovmf_vars}",
        "-drive", f"format=raw,file=fat:rw:{esp}",
        "-display", "none", "-monitor", mon, *(["-qmp", f"unix:{qmp},server,nowait"] if qmp else []), "-serial", "stdio" if serial else "none",
        *(["-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"] if debug_exit else []),
        # PCI devices for the drivers: edu (MSI and DMA, for the edu driver's
        # self-test) and an xHCI controller (USB, for the laptop's keyboard).
        "-device", "edu", "-device", xhci,
        # A virtio entropy device (modern only) for the rng driver.
        *(["-device", "virtio-rng-pci,disable-legacy=on,addr=08.0"] if virtio_rng else []),
        # A USB keyboard takes QEMU's key events (sendkey) from the PS/2 one.
        # `usb_keyboard` may also be the device's own option string.
        *(["-device", usb_keyboard if isinstance(usb_keyboard, str) else "usb-kbd,bus=xhci.0"] if usb_keyboard else []),
        # A tablet (absolute, report protocol) and a mouse (boot protocol)
        # for the input server; QEMU's mouse_move goes to one of them.
        *(["-device", "usb-tablet,bus=xhci.0", "-device", "usb-mouse,bus=xhci.0"] if usb_pointers else []),
        # An NVMe disk (an image file) for the NVMe driver.
        *(["-drive", f"if=none,id=nvme0,format=raw,file={nvme}", "-device", "nvme,serial=kiln-test,drive=nvme0"] if nvme else []),
        # A virtio disk (an image file) for the virtio block driver.
        *(["-drive", f"if=none,id=vblk0,format=raw,file={vblk}",
           "-device", "virtio-blk-pci,disable-legacy=on,drive=vblk0,serial=kiln-vblk,addr=09.0"] if vblk else []),
        # An extra SSDT (a battery, AC adapter and lid for the ACPI server).
        *(["-acpitable", f"file={acpi_table}"] if acpi_table else []),
        "-no-reboot",  # a triple fault ends the run instead of rebooting forever
    ]
