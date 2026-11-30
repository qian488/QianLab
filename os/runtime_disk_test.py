"""Read a second IDE disk at runtime and verify ATA PIO data and failure traces."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "runtime_disk" / "program.asm"
SECTOR = 512
CAPACITY = 64
CHANGED_LBA = 7
SECTOR_EVENT = re.compile(r"ata: sector lba=(\d+) status=(0x[0-9a-f]+) checksum=(\d+)")
ERROR_EVENT = re.compile(r"ata: error lba=(\d+) status=(0x[0-9a-f]+) error=(0x[0-9a-f]+)")
CHECKS = {111: "out-of-range request sizes", 112: "first sector and copy length",
          113: "cross-page copy of two sectors", 114: "nonadjacent sector",
          115: "past-end LBA", 116: "short read", 117: "cross-page EFAULT rollback",
          118: "media error rollback and channel recovery", 119: "absent drive rollback"}


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "runtime-disk" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    executable = fs_test.link_program(linker, folder, "init", FIXTURE)
    archive = fs_test.write_entries(folder / "initramfs.cpio", [
        ("bin", stat.S_IFDIR | 0o755, b""),
        ("bin/init", stat.S_IFREG | 0o755, executable),
    ])
    boot_image = image(archive)
    raw = bytes(0 if byte in (64, 65) else (lba + 3 * byte) & 0xff
                for lba in range(CAPACITY) for byte in range(SECTOR))
    altered = bytearray(raw)
    altered[(CHANGED_LBA + 1) * SECTOR - 1] += 1
    baseline = folder / "data.img"
    changed = folder / "changed.img"
    baseline.write_bytes(raw)
    changed.write_bytes(altered)
    config = folder / "media-error.conf"
    config.write_text('[inject-error]\n'
                      'event = "read_aio"\n'
                      'errno = "5"\n'
                      f'sector = "{CHANGED_LBA}"\n'
                      'once = "on"\n'
                      'immediately = "on"\n', encoding="ascii")
    faulted = {
        "driver": "blkdebug",
        "config": str(config),
        "image": {"driver": "file", "filename": str(baseline)},
    }
    variants = (("serial", baseline, raw, 4), ("changed", changed, altered, 5),
                ("media-error", faulted, raw, 5), ("absent", None, raw, 19))
    observations = {}
    for name, drive, data, output in variants:
        with qemu_monitor(boot_image, folder / f"{name}.log", folder / f"{name}.stderr.log",
                          data_drive=drive) as (_, process, logs):
            def completed():
                lines = logs().split("\n")[:-1]
                for line in lines:
                    if line.startswith(("fs: error", "memory: error", "kernel panic:", "exception:")):
                        raise RuntimeError(line)
                return lines if any(line.startswith("fs: complete ") for line in lines) else None

            lines = wait_for(completed, process, f"waiting for ATA experiment {name}")
            observations[name] = verify_trace(lines, name, data, output)
    before = observations["serial"]
    after = observations["changed"]
    if before.keys() != after.keys() or [lba for lba in before if before[lba] != after[lba]] != [CHANGED_LBA]:
        raise RuntimeError("Changing one host sector did not change exactly one observed checksum")
    print("QEMU ATA PIO verified independent disk data, sector change, short read, media and copy errors")


def verify_trace(lines, name, data, output):
    boot = next((m for line in lines if (m := re.fullmatch(r"fs: boot path=/bin/init pages=(\d+)", line))), None)
    done = next((m for line in lines if (m := re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)", line))), None)
    if not boot or not done:
        raise RuntimeError("ATA experiment did not report start and completion")
    if done[1] != "0":
        raise RuntimeError(f"Guest failed {CHECKS.get(int(done[1]), 'unknown check')} ({done[1]})")
    if done[2] != str(output) or done[3] != boot[1] or int(boot[1]) == 0:
        raise RuntimeError(f"Unexpected ATA output or unreclaimed pages in {name}: {done[0]}")

    events = [line for line in lines if line.startswith("ata: ")]
    if name == "absent":
        if events not in (["ata: unavailable lba=1"], ["ata: unsupported lba=1"]):
            raise RuntimeError(f"An IDE channel without an ATA disk reported an unexpected result: {events}")
        return {}

    expected = {
        "serial": [1, "ata: read lba=1 requested=1 result=512", 6, 7,
                   "ata: read lba=6 requested=2 result=1024", 31,
                   "ata: read lba=31 requested=1 result=512",
                   "ata: range lba=64 sectors=1 capacity=64", 63,
                   "ata: read lba=63 requested=4 result=512", 31,
                   "ata: copyout lba=31 sectors=1 result=-14"],
        "media-error": [1, "ata: read lba=1 requested=1 result=512", 6, "media error", 31,
                        "ata: read lba=31 requested=1 result=512"],
    }
    wanted = ["ata: identify channel=secondary drive=master sectors=64",
              *expected["serial" if name == "changed" else name]]
    if len(events) != len(wanted):
        raise RuntimeError(f"Unexpected ATA event count in {name}: {events}")
    checksums = {}
    for line, expectation in zip(events, wanted):
        if isinstance(expectation, int):
            sector = SECTOR_EVENT.fullmatch(line)
            start = expectation * SECTOR
            if not sector or int(sector[1]) != expectation:
                raise RuntimeError(f"Expected LBA {expectation}, observed {line}")
            status, checksum = int(sector[2], 16), int(sector[3])
            if status == 0 or status & 0xa9 or checksum != sum(data[start:start + SECTOR]):
                raise RuntimeError(f"Wrong completed status or checksum at LBA {expectation}: {line}")
            checksums[expectation] = checksum
        elif expectation == "media error":
            error = ERROR_EVENT.fullmatch(line)
            if not error or int(error[1]) != CHANGED_LBA or not int(error[2], 16) & 1 or int(error[3], 16) == 0:
                raise RuntimeError(f"QEMU did not report the injected ATA media error: {line}")
        elif line != expectation:
            raise RuntimeError(f"Expected {expectation}, observed {line}")
    return checksums
