"""Verify cleanup of an outstanding swap-in when SMP init exits."""

from hashlib import sha256
import shutil
import stat

import fs_test
import swap_in_scheduling_test as swap_test


def verify(image, folder, qemu_monitor, wait_for, linker, *, run_case, disk_service=None):
    name = "concurrent-swap-cleanup-2cpu"
    program = fs_test.link_program(linker, folder, name, swap_test.FIXTURES / "swap_in_cleanup.asm")
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    entries = [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/swap-in-mode", regular, b"irq-deferred"),
        ("etc/observe-disk-gate", regular, b""),
    ]
    if disk_service is not None:
        entries.append(("etc/smp-disk-service", regular, disk_service.encode("ascii")))
    archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    disk = folder / f"{name}-data.img"
    disk.write_bytes(bytes(64 * swap_test.SECTOR))
    drive = {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}}
    lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for, memory_mib=4,
                     data_drive=drive, persistent_data=True)
    trace = swap_test.Trace(name, "\n".join(lines))
    result = verify_cleanup(trace, disk.read_bytes(), disk_service or "split")
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(folder / f"{name}.log"), **result}


def verify_cleanup(trace, disk, disk_service="split"):
    target = swap_test.ADDRESS
    request = rf"swap-in: block ticket=1 pid=2 address={target} slot=0 root-version=\d+ joined=false"
    completion = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    trace.one(rf"smp-disk: service mode={disk_service}")
    trace.ordered(
        rf"swap: out address={target} slot=0 .*",
        rf"smp-concurrent: process page-fault cpu=1 pid=2 address={target} error=0x4",
        request,
        rf"swap: pin-read slot=0 address={target} generation=1",
        r"ata-async: issue ticket=1 lba=32 mode=deferred",
        r"ata-async: irq ticket=1 status=0x[0-9a-f]+",
        r"user: write_byte=0x58",
        r"process: exit pid=1 status=0",
        r"ata-async: reset ticket=1 status=0x[0-9a-f]+",
        rf"swap: unpin-read slot=0 address={target} generation=1",
        rf"swap-in: cancel ticket=1 pid=2 address={target} slot=0 reason=process-cleanup",
        r"swap: discard slot=0",
        r"process: cleanup pid=2",
        completion,
    )
    trace.require(not trace.events(r"ata-async: (?:release|transfer|timeout) ticket=1(?: .*)?"),
                  "the gated read advanced before cleanup")
    trace.require(not trace.events(r"swap: in .*|swap-in: (?:complete|retry|failed) .*"),
                  "the cancelled swap-in reached an installation or retry path")
    trace.require(not trace.events(r"user: write_byte=0x44|process: (?:exit|fault) pid=2 .*"),
                  "the blocked child resumed before cleanup")
    before, after = map(int, trace.one(completion).groups())
    trace.require(before > 0 and after == before, "physical page baseline changed")
    swap_page = bytes([0x5c]) * len(swap_test.SWAP_SECTORS) * swap_test.SECTOR
    expected = bytes(32 * swap_test.SECTOR) + swap_page + bytes(24 * swap_test.SECTOR)
    trace.require(disk == expected, "swap-out wrote unexpected disk data")
    return {"free_pages": after, "occupied_swap_slots_after": 0, "cancelled_ticket": 1,
            "released_slot_generation": 1,
            "child_irq_before_init_exit": True, "disk_service": disk_service}
