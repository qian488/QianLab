"""Verify ATA data, write-cache flushing and two-sector redo recovery in QEMU."""

from pathlib import Path
import re
import stat
import struct
import zlib

import fs_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "storage"
SECTOR = 512
HOME = (16, 17)
REDO = (24, 25)
COMMIT = 26
EMPTY = bytes(SECTOR)


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "storage" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    raw = bytes((lba + 3 * offset) & 255 for lba in range(64) for offset in range(SECTOR))
    data_disk = folder / "data.img"
    data_disk.write_bytes(raw)

    def build(name, fixture, *defines):
        executable = fs_test.link_program(linker, folder, name, FIXTURES / f"{fixture}.asm", defines)
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            ("bin", stat.S_IFDIR | 0o755, b""),
            ("bin/init", stat.S_IFREG | 0o755, executable),
        ])
        # The build helper overwrites its output when the next archive is embedded.
        path = folder / f"{name}-boot.img"
        path.write_bytes(image(archive).read_bytes())
        return path

    def run(name, boot, disk, *, persistent=False):
        return run_boot(boot, folder, name, disk, qemu_monitor, wait_for, persistent)

    check_cache(build, run, folder, data_disk)
    check_write(build, run, folder, raw)
    check_recovery(build, run, folder, raw)
    print("QEMU storage: LRU cache, failed fill, ATA flush retry, cold read and redo recovery verified")


def check_cache(build, run, folder, data_disk):
    control = run("cache-disabled", build("cache-disabled", "cache"), data_disk)
    cached = run("cache-enabled", build("cache-enabled", "cache", "CACHED=1"), data_disk)
    fault = run("cache-fault", build("cache-fault", "cache", "CACHED=1", "FAULTED=1"),
                inject(folder / "cache-error.conf", data_disk, "read_aio", lba=7))
    expect_read_lbas(control, [1, 7, 1, 12, 1, 7])
    expect_read_lbas(cached, [1, 7, 12, 7])
    expect_read_lbas(fault, [7])
    ordered(cached, r"ata-cache: miss lba=1", r"ata-cache: miss lba=7", r"ata-cache: hit lba=1",
            r"ata-cache: miss lba=12", r"ata-cache: evict lba=7", r"ata-cache: hit lba=1",
            r"ata-cache: miss lba=7", r"ata-cache: evict lba=12")
    ordered(fault, r"ata-cache: miss lba=7", r"ata: error lba=7 .*", r"ata-cache: miss lba=7",
            r"ata: sector lba=7 .*", r"ata-cache: hit lba=7")


def check_write(build, run, folder, raw):
    cold_boot = build("cold", "write", "CHECK_ONLY=1")
    for failure in (False, True):
        name = "flush-error" if failure else "flush-success"
        disk = folder / f"{name}.img"
        disk.write_bytes(raw)
        definitions = ("FAIL_FLUSH=1",) if failure else ()
        boot = build(name, "write", *definitions)
        drive = inject(folder / f"{name}.conf", disk, "flush_to_disk") if failure else disk
        records = run(name, boot, drive, persistent=True)
        sequence = [r"ata: write lba=4 status=0x[0-9a-f]+"]
        if failure:
            sequence.extend((r"ata: flush failed", r"ata: error lba=0 .*"))
        sequence.append(r"ata: flush status=0x[0-9a-f]+")
        ordered(records, *sequence)
        run(f"{name}-cold", cold_boot, disk, persistent=True)

        expected = bytearray(raw)
        put(expected, 4, bytes([0xc4]) * SECTOR)
        if disk.read_bytes() != expected:
            raise RuntimeError(f"{name} changed unexpected disk bytes")


def check_recovery(build, run, folder, raw):
    old = bytearray(raw)
    for lba in HOME:
        put(old, lba, record(lba, 1))
    put(old, COMMIT, EMPTY)
    log_written = bytearray(old)
    for lba, payload in zip(REDO, (record(home, 2) for home in HOME)):
        put(log_written, lba, payload)
    committed = bytearray(log_written)
    put(committed, COMMIT, marker(*(record(lba, 2) for lba in HOME)))
    half_replayed = bytearray(committed)
    put(half_replayed, HOME[0], record(HOME[0], 2))
    cleared = bytearray(log_written)
    for lba in HOME:
        put(cleared, lba, record(lba, 2))

    in_place = bytearray(old)
    put(in_place, HOME[0], record(HOME[0], 2))
    bad = bytearray(committed)
    bad[REDO[1] * SECTOR + SECTOR - 1] ^= 1

    boot_commit = build("redo-update", "journal", "COMMIT=1", "FIRST=2", "SECOND=2")
    disk = folder / "redo-update.img"
    disk.write_bytes(old)
    trace = run("redo-update", boot_commit, disk, persistent=True)
    ordered(trace, r"ata-redo: payload durable generation=2", r"ata-redo: commit durable generation=2",
            r"ata-redo: replayed generation=2", r"ata-redo: empty")
    if disk.read_bytes() != cleared:
        raise RuntimeError("redo transaction left the wrong persisted image")

    clean_boot = build("redo-cleared", "journal", "FIRST=2", "SECOND=2")
    boot_images = {(2, 2, 0): clean_boot}
    for name, contents, first, second, result in (
        ("in-place-half", in_place, 2, 1, 0),
        ("log-durable", log_written, 1, 1, 0),
        ("commit-durable", committed, 2, 2, 1),
        ("replay-half", half_replayed, 2, 2, 1),
        ("cleared", cleared, 2, 2, 0),
        ("invalid", bad, 1, 1, -5),
    ):
        key = (first, second, result)
        if key not in boot_images:
            boot_images[key] = build(f"redo-{first}-{second}-{result}", "journal",
                                     f"FIRST={first}", f"SECOND={second}", f"RECOVER={result}")
        disk = folder / f"{name}.img"
        disk.write_bytes(contents)
        trace = run(name, boot_images[key], disk, persistent=True)
        expected = cleared if result == 1 else contents
        if disk.read_bytes() != expected:
            raise RuntimeError(f"{name} recovery resulted in unexpected persisted bytes")
        if result == 1:
            ordered(trace, r"ata-redo: replayed generation=2")
            again = run(f"{name}-second-boot", clean_boot, disk, persistent=True)
            ordered(again, r"ata-redo: empty")
            if disk.read_bytes() != cleared:
                raise RuntimeError(f"{name} changed during the second recovery")
        elif result == -5:
            ordered(trace, r"ata-redo: invalid payload index=1")
        else:
            ordered(trace, r"ata-redo: empty")


def record(lba, generation):
    return generation.to_bytes(8, "little") + bytes([lba + generation]) * (SECTOR - 8)


def marker(first, second):
    header = struct.pack("<8sQII", b"QIANREDO", 2, zlib.crc32(first), zlib.crc32(second))
    return (header + struct.pack("<I", zlib.crc32(header))).ljust(SECTOR, b"\0")


def put(disk, lba, payload):
    disk[lba * SECTOR:(lba + 1) * SECTOR] = payload


def inject(config, disk, event, *, lba=None):
    sector = f'sector = "{lba}"\n' if lba is not None else ""
    config.write_text(f'[inject-error]\nevent = "{event}"\nerrno = "5"\n{sector}'
                      'once = "on"\nimmediately = "on"\n', encoding="ascii")
    return {"driver": "blkdebug", "config": str(config),
            "image": {"driver": "file", "filename": str(disk)}}


def expect_read_lbas(lines, expected):
    observed = [int(match[1]) for line in lines
                if (match := re.fullmatch(r"ata: sector lba=(\d+) .+", line))]
    if observed != expected:
        raise RuntimeError(f"expected device read LBAs {expected}, observed {observed}")


def ordered(lines, *patterns):
    remaining = iter(lines)
    for pattern in patterns:
        if not any(re.fullmatch(pattern, line) for line in remaining):
            raise RuntimeError(f"missing or out-of-order event {pattern}\n" + "\n".join(lines))


def run_boot(boot, folder, name, drive, qemu_monitor, wait_for, persistent):
    with qemu_monitor(boot, folder / f"{name}.log", folder / f"{name}.stderr.log",
                      data_drive=drive, persistent_data=persistent) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("fs: error", "memory: error", "kernel panic:", "exception:")):
                    raise RuntimeError(line)
            return lines if any(line.startswith("fs: complete ") for line in lines) else None

        lines = wait_for(completed, process, f"storage {name}")
    boot_line = next((line for line in lines if line.startswith("fs: boot ")), "")
    pages = boot_line.partition("pages=")[2]
    if not pages or f"fs: complete status=0 output=none pages={pages}" not in lines:
        raise RuntimeError(f"{name} failed or leaked pages\n" + "\n".join(lines))
    return lines
