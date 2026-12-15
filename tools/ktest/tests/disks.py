"""The disk drivers (NVMe and virtio block) and the file system on disk."""

import re

from ktest.check import check
from ktest.images import file_hash, NVME_BLOCKS, NVME_MARKS, outside_kiln_hash
from ktest.shell import since
from ktest.tests.fs import fs_info


# The disk drivers, NVMe and virtio block, serve the same protocol (through
# ulib::disk), and glaze has the same commands for both: the checks below
# take the driver's name. Each has its own test image, laid out the same.
DISK_HEAD = {
    "nvme": (r"^nvme: 00:04\.0 QEMU NVMe Ctrl, firmware \S+, NVMe 1\.4, MSI-X, (\d+) interrupts?$",
             r"^nvme: namespace 1: 131072 blocks of 512 bytes \(64\.0 MiB\); "),
    "vblk": (r"^vblk: 00:09\.0 virtio block, features 0x100000200/0x[0-9a-f]+, queue of 16, (\d+) interrupts?, \d+ flush(es)?$",
             r"^vblk: kiln-vblk: 131072 sectors of 512 bytes \(64\.0 MiB\); "),
}


def check_disk(m, name):
    """`nvme` or `vblk`: the device (MSI-X, and its interrupts arrive), its
    size, the partition table as sfdisk wrote it, and the free space."""
    out = m.run(name)
    head, size = DISK_HEAD[name]
    f = re.search(head, out, re.M)
    check(f, "no device line", out)
    check(int(f[1]) > 0, "no interrupts came", out)
    check(re.search(size + r"\d+ blocks? read, \d+ written, all to p4 \(kiln data\)$", out, re.M), "no size line", out)
    check(re.search(rf"^{name}: GPT, disk 01234567-89ab-cdef-0123-456789abcdef: 4 partitions$", out, re.M), "no table line", out)
    rows = re.findall(rf"^{name}:   (p\d+|free) +(\d+)-(\d+) +([\d.]+ \w+)  (.*)$", out, re.M)
    want = [
        ("p1", "2048", "18431", "8.0 MiB", 'EFI system "EFI system"'),
        ("p2", "18432", "83967", "32.0 MiB", 'Linux filesystem "root"'),
        ("p3", "86016", "94207", "4.0 MiB", 'EFI system "TESSERA"'),
        ("p4", "94208", "110591", "8.0 MiB", 'kiln data "kiln"'),
        ("free", "83968", "86015", "1.0 MiB", "(not a partition)"),
        ("free", "110592", "131038", "9.9 MiB", "(not a partition)"),
    ]
    check(rows == want, f"partitions and free space {rows}, expected {want}", out)


def check_disk_read(m, name):
    """`nvme read` / `vblk read`: the protective MBR's signature, the marked
    blocks, and past the end refused."""
    out = m.run(f"{name} read 0")
    check(re.search(r"^01f0  (00 ){14}55 aa ", out, re.M), "block 0 has no MBR signature", out)
    for lba, mark in NVME_MARKS.items():
        out = m.run(f"{name} read {lba}")
        data = bytes.fromhex("".join(re.findall(r"^[0-9a-f]{4}  ((?:[0-9a-f]{2} ){16})", out, re.M)).replace(" ", ""))
        check(data == mark + bytes(512 - len(mark)), f"block {lba} isn't {mark!r} and zeroes", out)
        check(len(re.findall(r"^[0-9a-f]{4}  ", out, re.M)) == 32, f"block {lba} isn't 32 rows", out)
    out = m.run(f"{name} read {NVME_BLOCKS}")
    check(f"{name} read {NVME_BLOCKS}: E_INVAL" in out, "a read past the end wasn't refused", out)
    before = re.search(r"\); (\d+) blocks? read", m.run(name))
    m.run(f"{name} read 2048")
    after = re.search(r"\); (\d+) blocks? read", m.run(name))
    check(before and after and int(after[1]) == int(before[1]) + 1, "reading a block didn't read it once")


def fnv1a(data):
    h = 0xcbf29ce484222325
    for b in data:
        h = ((h ^ b) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return h


def check_disk_sum(m, st, name, image_path):
    """Hundreds of blocks in a row (the queue wraps several times) checksum
    to what the image holds: the partition entries, and a stretch of p1
    around its marked block."""
    with open(image_path, "rb") as f:
        image = f.read()
    for lba, n in ((2, 32), (2000, 300)):
        out = m.run(f"{name} sum {lba} {n}", timeout=30)
        f = re.search(rf"^{name} sum: {n} blocks from {lba}: fnv1a ([0-9a-f]{{16}}) in (\d+) ms$", out, re.M)
        check(f, "no checksum", out)
        want = fnv1a(image[lba * 512:(lba + n) * 512])
        check(int(f[1], 16) == want, f"blocks {lba}+{n} checksum {f[1]}, the image's is {want:016x}", out)
    if not getattr(st, f"{name}_timed", False):
        st.info.append(f"{name}: 300 blocks (150 KiB, 900 messages) in {f[2]} ms")
        setattr(st, f"{name}_timed", True)


def check_disk_restart(m, st, name, bdf, tid, ready, image_path):
    """The driver dies: the kernel shuts the device off and releases it;
    the restarted driver resets it and reads the table again."""
    start = m.pos
    out = m.run(f"{name} crash", timeout=15)
    check(f"{name} crash: E_DEAD" in out, "the crash call didn't fail with E_DEAD", out)
    m.pos = start
    m.expect(rf"kiln: PCI {bdf} released: its driver died", 10)
    m.expect(rf"kiln: restarted task {tid} '{name}'", 10)
    m.expect(rf"kiln: PCI {bdf} claimed by '{name}'", 10)
    m.expect(ready, 15)
    check_disk(m, name)
    check_disk_read(m, name)
    check_disk_sum(m, st, name, image_path)


def test_nvme(m, st):
    check_disk(m, "nvme")


def test_nvme_read(m, st):
    check_disk_read(m, "nvme")


def test_nvme_sum(m, st):
    check_disk_sum(m, st, "nvme", st.nvme)


def test_nvme_restart(m, st):
    check_disk_restart(m, st, "nvme", r"00:04\.0", 7, r"nvme: ready: QEMU NVMe Ctrl, 64\.0 MiB, GPT with 4 partitions", st.nvme)


def test_vblk(m, st):
    check_disk(m, "vblk")


def test_vblk_read(m, st):
    check_disk_read(m, "vblk")


def test_vblk_sum(m, st):
    check_disk_sum(m, st, "vblk", st.vblk)


def test_disk_fs(m, st):
    """/disk is a second volume, served by the disk fs on the
    virtio test disk's kiln partition (the NVMe disk has one too: virtio
    comes first) through the virtio block driver: files and directories
    there, a program copied onto it and run from it, a path that only
    starts like /disk staying on the ramdisk, and the driver counting its
    writes. glaze's own handle to the driver can't write; the partition's
    pieces end where it does."""
    check(m.run("ls /disk") == "", "the new disk volume isn't empty")
    m.run("echo on the disk > /disk/note")
    check(m.run("cat /disk/note") == "on the disk\n", "cat /disk/note")
    m.run("mkdir /disk/bin")
    out = m.run("cp /bin/hello.kx /disk/bin/h.kx")
    size = int(re.search(r"^ +(\d+)  hello\.kx$", m.run("ls /bin"), re.M)[1])
    check(out == f"cp: {size} bytes\n", "cp", out)
    out = m.run("run /disk/bin/h.kx exit 9")
    check(re.search(r"run: task \d+ 'h' exited with 9\n$", out), "a program run from the disk", out)
    check(m.run("ls /disk") == "      12  note\n     dir  bin/\n", "ls /disk")
    # Only /disk and what is below it: /diskette is on the ramdisk.
    m.run("echo ramdisk > /diskette")
    check("diskette" not in m.run("ls /disk") and "diskette" in m.run("ls /"), "/diskette went to the disk")
    m.run("rm /diskette")
    m.run("cd /disk/bin")
    check(m.run("pwd").startswith("/disk/bin (handle "), "pwd on the disk")
    check(m.run("ls") == f"{size:>8}  h.kx\n", "ls in /disk/bin")
    m.run("cd /")
    out = m.run("fs disk")
    check(re.search(r"^volume:   virtio disk, kiln partition p4: 8072 KiB used of 8192 KiB, 4096-byte blocks; 63 segments, \d+ free$", out, re.M),
          "fs disk", out)
    check(re.search(rf"^contents: 2 files \({size + 12} bytes\), 1 directory;", out, re.M), "fs disk contents", out)
    out = m.run("vblk")
    f = re.search(r"\); \d+ blocks? read, (\d+) written, all to p4 \(kiln data\)$", out, re.M)
    check(f and int(f[1]) > 0, "the driver counted no writes", out)
    # glaze's handle to the driver reads the partition but can't write it.
    out = m.run("call vblk PART_INFO")
    check("PART_INFO (4): ok" in out and "reply args[0] = 65536" in out, "PART_INFO", out)
    check("E_PERM" in m.run("call vblk PART_WRITE =0 xx"), "glaze wrote the kiln partition")
    check("E_INVAL" in m.run("call vblk PART_READ =65536"), "a piece past the partition's end")
    check("PART_READ (5): ok" in m.run("call vblk PART_READ =65535"), "the partition's last piece")
    # Whole blocks move through a buffer the client lends the driver. Each
    # client's is its own: glaze can read the partition with it, never
    # write, and diskfs's goes on working.
    check("PART_READ_BLOCKS (8): E_BADHANDLE" in m.run("call vblk PART_READ_BLOCKS =0 =1 =0"), "a block read with no buffer")
    rw = int(re.fullmatch(r"shm: 4 pages in slot (\d+), mapped at 0x600000000\n", m.run("shm new 4"))[1])
    ro = int(re.fullmatch(r"dup: new handle in slot (\d+)\n", m.run(f"dup {rw} grant"))[1])
    check("PART_BUF (7): E_INVAL" in m.run(f"call vblk PART_BUF +{ro}"), "a read-only buffer was lent")
    out = m.run(f"call vblk PART_BUF +{rw}")
    check("PART_BUF (7): ok" in out and "reply args[0] = 4\n" in out, "lending a buffer", out)
    for args, want in (("=0 =1 =0", "ok"), ("=2047 =1 =3", "ok"),  # the first and last blocks
                       ("=2047 =2 =0", "E_INVAL"), ("=0 =1 =4", "E_INVAL"), ("=0 =0 =0", "E_INVAL"),
                       ("=18446744073709551615 =2 =0", "E_INVAL")):
        out = m.run(f"call vblk PART_READ_BLOCKS {args}")
        check(f"PART_READ_BLOCKS (8): {want}" in out, f"PART_READ_BLOCKS {args}: expected {want}", out)
    check("PART_WRITE_BLOCKS (9): E_PERM" in m.run("call vblk PART_WRITE_BLOCKS =0 =1 =0"), "glaze wrote blocks")
    m.run(f"close {ro}")
    m.run("shm free")
    m.run("echo after glaze > /disk/after")
    check(m.run("cat /disk/after") == "after glaze\n", "diskfs after glaze lent a buffer")
    m.run("rm /disk/after")


def test_vblk_restart(m, st):
    check_disk_restart(m, st, "vblk", r"00:09\.0", 12, r"vblk: ready: virtio disk kiln-vblk, 64\.0 MiB, GPT with 4 partitions", st.vblk)


def test_disk_fs_restart(m, st):
    """The disk fs restarts from what is on the disk; its driver's restart
    (test_vblk_restart, before) lost nothing and needed no rewrite;
    overwriting a file many times over the volume's size checkpoints and
    reuses its segments, which a restart rolls forward from; and a big file
    goes to the disk and back in 256 KiB calls."""
    out = m.run("fs disk")
    check(re.search(r"^since:    \d+ chunks, \d+ checkpoints, \d+ segments cleaned; 1 disk driver restarts \(nothing lost\); "
                    r"\d+ block calls, buffer lent 2 times$", out, re.M),
          "the vblk restart (and the buffer lent to the new driver)", out)
    start = len(m.text())
    check(m.run("fs disk crash").endswith("fs disk crash: E_DEAD\n"), "fs disk crash")
    since(m, start, r"kiln: restarted task \d+ 'diskfs'")
    since(m, start, r"diskfs: mounted the virtio disk's kiln partition \(p4\): replayed \d+ chunks in \d+ us: 2 files, 1 directory, \d+ bytes\n")
    check(m.run("cat /disk/note") == "on the disk\n", "the note after a restart")
    # Two blocks a write, 2016 blocks in the volume: 17000 writes go round
    # it many times.
    out = m.run("fs disk churn /disk/churn 17000", timeout=120)
    f = re.fullmatch(r"fs churn: 17000 writes in (\d+) ms\n", out)
    check(f, "churn on the disk", out)
    st.info.append(f"diskfs: 17000 overwrites (with the log on the virtio disk) in {f[1]} ms")
    i = fs_info(m, "fs disk")
    check(i["checkpoints"] >= 10 and i["since"] < 17000, f"no checkpoints: {i}")
    start = len(m.text())
    m.run("fs disk crash")
    f = since(m, start, r"diskfs: mounted the virtio disk's kiln partition \(p4\): replayed (\d+) chunks in \d+ us: 3 files, 1 directory")
    check(int(f[1]) == i["since"], f"replayed {f[1]} chunks, {i['since']} were written since the checkpoint")
    out = m.run("cat /disk/churn")
    check(re.match(r"pass +17000 of +17000\.+\n$", out), "the last write after checkpoints and a restart", out)
    m.run("rm /disk/churn")
    out = m.run("fs fill /disk/big 2500", timeout=60)
    f = re.fullmatch(r"fs fill: 2500 KiB written in (\d+) ms, read back in (\d+) ms: ok\n", out)
    check(f, "a 2.5 MB file on the disk", out)
    st.info.append(f"diskfs: a 2500 KiB file written in {f[1]} ms, read back in {f[2]} ms")
    start = len(m.text())
    m.run("fs disk crash")
    since(m, start, r"diskfs: mounted the virtio disk's kiln partition \(p4\): replayed \d+ chunks in \d+ us: 3 files, 1 directory, \d+ bytes")
    check(m.run("stat /disk/big").startswith("/disk/big: file, 2560000 bytes"), "the big file after a restart")
    out = m.run("cp /disk/big /disk/big2")
    check(out == "cp: 2560000 bytes\n", "cp of the big file", out)
    out = m.run("fs disk")
    check(re.search(r"^contents: 4 files \(\d+ bytes\)", out, re.M), "4 files", out)
    m.run("rm /disk/big2")
    m.run("rm /disk/big")


def test_disks_unchanged(m, st):
    """The images QEMU served (writable, as far as QEMU is concerned) are
    byte for byte what the harness made, outside the kiln partition: the
    drivers wrote nowhere else. And the NVMe disk wasn't written at all: the
    disk fs is on the virtio disk."""
    check(outside_kiln_hash(st.vblk) == st.vblk_hash, "the virtio image changed outside the kiln partition")
    check(file_hash(st.nvme) == st.nvme_hash, "the NVMe image changed")
    check(re.search(r"; \d+ blocks? read, 0 written, all to p4", m.run("nvme")), "the NVMe driver counted writes")
