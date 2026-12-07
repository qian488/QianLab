"""Verify that an active root holds a completion and blocks queued ATA reads."""

from hashlib import sha256
import shutil
import stat

import fs_test
from swap_in_scheduling_test import FIXTURES, SECTOR, Trace


def verify(image, folder, qemu_monitor, wait_for, linker, *, run_case, disk_service):
    name = "concurrent-held-disk-2cpu"
    program = fs_test.link_program(linker, folder, name, FIXTURES / "disk_completion_hold.asm")
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/smp-disk-service", regular, disk_service.encode("ascii")),
        ("etc/smp-test-held-disk", regular, b"1"),
        ("etc/observe-disk-gate", regular, b""),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    disk = folder / f"{name}-data.img"
    disk.write_bytes(bytes(SECTOR) + b"\xa5" * SECTOR + b"\x79" * SECTOR + bytes(61 * SECTOR))
    lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for, data_drive=disk)
    result = verify_trace(Trace(name, "\n".join(lines)))
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(folder / f"{name}.log"), **result}


def verify_trace(trace):
    trace.one(r"smp-disk: service mode=split-command")
    gate = r"smp-disk: hold-test gate ticket=1 queued=2 root=(0x[0-9a-f]+)"
    gate_event = trace.one(gate)
    root = gate_event[1]
    queued = r"ata-async: blocked ticket=2 pid=2"
    queued_event = trace.one(queued)
    holder_dispatches = trace.events(rf"smp-concurrent: process dispatch cpu=1 pid=3 seq=(\d+) root={root}")
    holder = [event for event in holder_dispatches if queued_event.start() < event.start() < gate_event.start()]
    trace.require(len(holder) == 1, "the holder did not enter the readers' root after the successor queued")
    sequence = holder[0][1]
    holder_stop = rf"smp-concurrent: process stop cpu=1 pid=3 seq={sequence} ticks=0 vector=0x81 local-queries=0"
    complete = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    trace.ordered(
        r"ata-async: queued ticket=1 pid=1", r"ata-async: blocked ticket=1 pid=1",
        r"ata-async: issue ticket=1 lba=1 mode=deferred", r"ata-async: irq ticket=1 status=0x[0-9a-f]+",
        r"ata-async: queued ticket=2 pid=2", queued, holder[0][0], gate,
        r"ata-async: release ticket=1", r"ata-async: transfer ticket=1 lba=1 words=256",
        r"disk-request: hold ticket=1", rf"smp-disk: hold-test release ticket=1 queued=2 root={root}",
        holder_stop, r"ata-async: wake ticket=1 pid=1 result=512", r"ata-async: issue ticket=2 lba=2 mode=pio",
        r"ata-async: transfer ticket=2 lba=2 words=256", r"ata-async: wake ticket=2 pid=2 result=512",
    )
    trace.ordered(r"user: write_byte=0x41", r"process: reap parent=1 pid=2 result=48",
                  r"process: reap parent=1 pid=3 result=49", r"process: exit pid=1 status=0", complete)
    trace.ordered(r"user: write_byte=0x42", r"process: exit pid=2 status=48",
                  r"process: reap parent=1 pid=2 result=48")
    trace.require(not trace.events(r"(?:ata-async: timeout|disk-request: cancel|process: fault) .*"),
                  "a request timed out, was cancelled, or damaged its target buffer")
    before, after = map(int, trace.one(complete).groups())
    trace.require(before > 0 and before == after, "physical page baseline changed")
    return {"disk_service": "split-command", "held_ticket": 1, "queued_ticket": 2,
            "target_root": root, "bytes_verified_per_read": SECTOR, "free_pages": after}
