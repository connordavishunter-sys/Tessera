"""The test disks: GPT images for the NVMe and virtio block drivers, and
their hashes (what a driver may and may not change)."""

import hashlib
import os
import subprocess


# The NVMe test disk: a GPT laid out like the laptop's (an EFI system
# partition, a Linux one, a gap, a second ESP named TESSERA, free space to
# the end), with marked blocks to read back, and a kiln data partition
# (8 MiB) in the free space after TESSERA: the one place the driver may
# write. (Not the last block: that is the backup GPT header, which the
# firmware repairs if it is damaged.)
NVME_BLOCKS = 64 * 2048
NVME_MARKS = {2048: b"kiln nvme test: first block of p1", 131000: b"kiln nvme test: in the free space at the end"}
KILN_GUID = "C4105330-E0F2-495C-B98B-C2EB6660A105"
KILN_FIRST, KILN_SIZE = 94208, 16384


def nvme_image(path="build/test-nvme.img", kiln=True):
    """A fresh test disk (with a kiln partition unless `kiln` is false)."""
    path = os.path.abspath(path)
    with open(path, "wb") as f:
        f.truncate(NVME_BLOCKS * 512)
    table = "\n".join([
        "label: gpt",
        "label-id: 01234567-89AB-CDEF-0123-456789ABCDEF",
        'start=2048, size=16384, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name="EFI system"',
        'start=18432, size=65536, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name="root"',
        'start=86016, size=8192, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, uuid=3C1E3DEA-64C4-4035-905C-8C422027DB3E, name="TESSERA"',
        *([f'start={KILN_FIRST}, size={KILN_SIZE}, type={KILN_GUID}, name="kiln"'] if kiln else []),
    ]) + "\n"
    subprocess.run(["sfdisk", "-q", path], input=table.encode(), check=True, capture_output=True)
    with open(path, "r+b") as f:
        for lba, mark in NVME_MARKS.items():
            f.seek(lba * 512)
            f.write(mark)
    return path


def file_hash(path, skip=None):
    """The file's SHA-256, leaving out blocks `skip` = (first, count)."""
    with open(path, "rb") as f:
        data = f.read()
    if skip:
        data = data[: skip[0] * 512] + data[(skip[0] + skip[1]) * 512 :]
    return hashlib.sha256(data).hexdigest()


def outside_kiln_hash(path):
    """The test disk's hash, all but the kiln partition: what the driver
    may never change."""
    return file_hash(path, (KILN_FIRST, KILN_SIZE))
