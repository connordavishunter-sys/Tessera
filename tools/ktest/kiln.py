"""What the tests know about kiln from its source tree: the kernel's task
slots, the boot manifest, init's services and the boot programs."""

import os
import re

# The repository's root (tools/ktest/../..).
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

# The kernel's task slots (slot 0 is idle).
TASK_RS = os.path.join(ROOT, "kernel", "src", "task.rs")
MAX_TASKS = int(re.search(r"pub const MAX_TASKS: usize = (\d+);", open(TASK_RS).read())[1])
# The boot tasks, in the order of the kernel's boot manifest (tasks 1, 2, ...),
# and the services init starts, in the order /etc/init lists them (the next
# tasks). The tests find tasks by name; these say where each should be.
BOOT_RS = os.path.join(ROOT, "kernel", "src", "boot.rs")
BOOT_TASKS = re.findall(r'^        name: "(\w+)",$', open(BOOT_RS).read(), re.M)


def boot_privileges():
    """Each boot task's privileges, as `ps` shows them, from the manifest."""
    privs = {}
    for block in open(BOOT_RS).read().split("BootTask {")[2:]:
        name = re.search(r'name: "(\w+)"', block)[1]
        flag = lambda f: re.search(rf"^        {f}: true,$", block, re.M) is not None
        privs[name] = "".join(c if flag(f) else "-" for f, c in (("driver", "d"), ("pci", "p"), ("acpi", "a"), ("spawn", "s")))
    return privs


BOOT_PRIVILEGES = boot_privileges()
INIT_CONF = os.path.join(ROOT, "initrd", "etc", "init")
INIT_SERVICES = [line.split()[0] for line in open(INIT_CONF) if line.strip() and line[0] not in "# \t"]
# Those init lets spawn (the `spawn` option).
INIT_SPAWNERS = [line.split()[0] for line in open(INIT_CONF) if line.strip() and line[0] not in "# \t" and "spawn" in line.split()[3:]]
BOOT_PROGRAMS = ("console", "edu", "xhci", "acpi", "ramdisk", "fs", "nvme", "names", "init", "rng", "vblk", "input", "display")
# What the initial ramdisk's /bin holds: what init starts, and hello.
INITRD_PROGRAMS = ("glaze", "ping", "filter", "time", "wasm", "hello", "demo", "fonts", "shell", "term")
# The ramdisk's size (kiln.kconfig's default RAMDISK_MIB), and the log
# segments (128 KiB) its volume has after the two checkpoint blocks.
RAMDISK_MIB = 12
RAMDISK_SEGMENTS = ((RAMDISK_MIB << 10) - 8) // 128
# The toolkit's fonts, in /fonts (the Makefile's INITRD_FONTS).
INITRD_FONTS = ("third_party/fonts/Inter-Regular.ttf", "third_party/fonts/JetBrainsMono-Regular.ttf")
# The ramdisk's files: those programs, /etc/init, /etc/apps and the fonts (as fs says
# when it mounts), in /bin, /etc and /fonts.
INITRD_ETC = ("initrd/etc/init", "initrd/etc/apps")
INITRD_FILES = len(INITRD_PROGRAMS) + len(INITRD_ETC) + len(INITRD_FONTS)
INITRD_DIRS = 3
# The boot programs and the initial ramdisk.
BOOT_MODULES = len(BOOT_PROGRAMS) + 1
# Where a KX image may start: from USER_BASE to 1 MiB below the stack top,
# minus the image itself.
USER_BASE = 0x40_0000
IMAGE_LIMIT = 0x8000_0000 - 0x10_0000
