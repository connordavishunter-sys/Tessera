"""What the tests know about kiln from its source tree: the kernel's task
slots, the boot manifest, init's services and the boot programs."""

import os
import re

# The repository's root (tools/ktest/../..).
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))



def kconfig_default(name):
    """kiln.kconfig's default for int option `name` (the tests expect the
    defaults)."""
    text = open(os.path.join(ROOT, "kiln.kconfig")).read()
    return int(re.search(rf"^config {name}\n(?:    .*\n)*?    default (\d+)$", text, re.M)[1])


# The kernel's task slots (slot 0 is idle), endpoints, handle slots per
# task, a spawned task's memory limit (pages) and the largest program.
MAX_TASKS = kconfig_default("KERNEL_TASKS")
MAX_ENDPOINTS = kconfig_default("KERNEL_ENDPOINTS")
MAX_HANDLES = kconfig_default("TASK_HANDLES")
SPAWN_MEM_PAGES = kconfig_default("TASK_MEM_MIB") << 8
SPAWN_MAX_IMAGE = kconfig_default("SPAWN_IMAGE_MIB") << 20
ABI_RS = os.path.join(ROOT, "abi", "src", "lib.rs")
MAX_THREADS = int(re.search(r"^pub const MAX_THREADS: usize = (\d+);$", open(ABI_RS).read(), re.M)[1])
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
BOOT_PROGRAMS = ("console", "edu", "xhci", "acpi", "ramdisk", "fs", "nvme", "names", "init", "rng", "vblk", "input", "display", "net")
# What the initial ramdisk's /bin holds: what init starts, and hello.
INITRD_PROGRAMS = ("glaze", "ping", "filter", "time", "wasm", "hello", "shell", "term", "edit", "explorer", "tpkg", "permask")
# With KSTD=1 (kstd/README.md) the Makefile also builds the programs that use
# std, and puts them there; a build without it removes them.
STD_PROGRAMS = tuple(p for p in ("hello-std",) if os.path.exists(os.path.join(ROOT, "build", "kx", p + ".kx")))
INITRD_PROGRAMS += STD_PROGRAMS
# The ramdisk's size (kiln.kconfig's default RAMDISK_MIB), and the log
# segments (128 KiB) its volume has after the two checkpoint blocks.
RAMDISK_MIB = kconfig_default("RAMDISK_MIB")
RAMDISK_SEGMENTS = ((RAMDISK_MIB << 10) - 8) // 128
# The toolkit's fonts, in /fonts (the Makefile's INITRD_FONTS).
INITRD_FONTS = ("third_party/fonts/Inter-Regular.ttf", "third_party/fonts/JetBrainsMono-Regular.ttf")
# The ramdisk's files: those programs, /etc/init, /etc/apps and the fonts (as fs says
# when it mounts), in /bin, /etc and /fonts.
INITRD_ETC = ("initrd/etc/init", "initrd/etc/apps", "initrd/etc/tpkg.conf", "server/state/ca.pem")
INITRD_FILES = len(INITRD_PROGRAMS) + len(INITRD_ETC) + len(INITRD_FONTS)
INITRD_DIRS = 4  # bin, etc, etc/tpkg, fonts
# The boot programs and the initial ramdisk.
BOOT_MODULES = len(BOOT_PROGRAMS) + 1
# Where a KX image may start: from USER_BASE to 1 MiB below the stack top,
# minus the image itself.
USER_BASE = 0x40_0000
IMAGE_LIMIT = 0x8000_0000 - 0x10_0000
