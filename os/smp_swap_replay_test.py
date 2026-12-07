"""Verify that a duplicate swap completion leaves a successor request intact."""

from hashlib import sha256
import shutil
import stat

import fs_test
from swap_in_scheduling_test import ADDRESS, FIXTURES, SECTOR, SWAP_SECTORS, Trace


def verify(image, folder, qemu_monitor, wait_for, linker, *, run_case, disk_service="split-command"):
    name = "concurrent-swap-completion-replay"
    program = fs_test.link_program(linker, folder, name, FIXTURES / "swap_completion_replay.asm")
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/smp-disk-service", regular, disk_service.encode("ascii")),
        ("etc/smp-test-swap-replay", regular, b"1"),
        ("etc/swap-in-mode", regular, b"irq"),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    disk = folder / f"{name}-data.img"
    disk.write_bytes(bytes(64 * SECTOR))
    drive = {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}}
    lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for, memory_mib=4,
                     data_drive=drive, persistent_data=True)
    trace = Trace(name, "\n".join(lines))
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(folder / f"{name}.log"),
            **verify_trace(trace, disk.read_bytes(), disk_service)}


def verify_trace(trace, disk, disk_service="split-command"):
    identity = rf"root=(0x[0-9a-f]+) address={ADDRESS} slot=0 incarnation=([1-9]\d*) version=(\d+)"
    captured = trace.one(rf"swap-replay: capture ticket=1 {identity}")
    injected = trace.one(rf"swap-replay: inject ticket=1 successor=2 {identity}")
    root, incarnation, first_version = captured.groups()
    successor_root, successor_incarnation, successor_version = injected.groups()
    trace.require((root, incarnation) == (successor_root, successor_incarnation)
                  and int(first_version) < int(successor_version),
                  "the successor did not reuse the same address space at a later version")
    trace.one(rf"smp-disk: service mode={disk_service}")
    registered = rf"smp-root: register root={root} incarnation={incarnation}"
    retired = rf"smp-root: retire root={root} incarnation={incarnation} version=\d+"
    completed = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    user_a, user_b = r"user: write_byte=0x41", r"user: write_byte=0x42"
    reuse = rf"vmem: unmap pid=1 address={ADDRESS} length=0x1000 resident=1 .*"
    discard = r"disk-request: cancel ticket=1 reason=stale-task"
    verified = r"swap-replay: verified ticket=1 successor=2"

    block = rf"swap-in: block ticket={{ticket}} pid=1 address={ADDRESS} slot=0 root-version={{version}} joined=false"
    request = rf"swap-in: request id={{ticket}} root-version={{version}} incarnation={incarnation} joined=false"
    issue = r"ata-async: issue ticket={ticket} lba=32 mode=pio"
    complete_swap = rf"swap-in: complete ticket={{ticket}} pid=1 address={ADDRESS} slot=0 writable=true"
    first_block = block.format(ticket=1, version=first_version)
    second_block = block.format(ticket=2, version=successor_version)
    trace.ordered(
        registered,
        first_block,
        request.format(ticket=1, version=first_version),
        rf"swap: pin-read slot=0 address={ADDRESS} generation=1",
        issue.format(ticket=1),
        complete_swap.format(ticket=1),
        rf"swap: unpin-read slot=0 address={ADDRESS} generation=1",
        user_a,
        reuse,
        second_block,
        injected[0],
        discard,
        verified,
        complete_swap.format(ticket=2),
        rf"swap: unpin-read slot=0 address={ADDRESS} generation=2",
        user_b,
        r"process: exit pid=1 status=0",
        retired,
        completed,
    )
    trace.ordered(second_block, request.format(ticket=2, version=successor_version),
                  rf"swap: pin-read slot=0 address={ADDRESS} generation=2", issue.format(ticket=2),
                  complete_swap.format(ticket=2))
    trace.require(trace.one(issue.format(ticket=1)).start() < captured.start() < trace.one(user_a).start(),
                  "the replay record was captured outside the first read")

    swap_outs = trace.events(r"swap: out .*")
    swap_ins = trace.events(r"swap: in .*")
    trace.require(len(swap_outs) == len(swap_ins) == 2, "expected two swap-outs and two genuine installations")
    for event, pattern in ((swap_outs, rf"swap: out address={ADDRESS} slot=0 .*"),
                           (swap_ins, rf"swap: in address={ADDRESS} slot=0 writable=true")):
        trace.require([match.start() for match in event] == [match.start() for match in trace.events(pattern)],
                      "swap did not use the expected address, slot or permissions")
    trace.require(swap_outs[0].start() < trace.one(first_block).start()
                  and swap_outs[1].start() > trace.one(reuse).start()
                  and swap_outs[1].start() < trace.one(second_block).start()
                  and swap_ins[0].start() < trace.one(complete_swap.format(ticket=1)).start()
                  and trace.one(verified).start() < swap_ins[1].start()
                  < trace.one(complete_swap.format(ticket=2)).start(),
                  "the replay changed installation or slot reuse order")
    issued_tickets = trace.values(r"ata-async: issue ticket=(\d+) .*")
    completed_tickets = trace.values(r"swap-in: complete ticket=(\d+) .*")
    trace.require(sorted(set(issued_tickets)) == ["1", "2"]
                  and issued_tickets.count("1") == len(SWAP_SECTORS)
                  and issued_tickets.count("2") == len(SWAP_SECTORS)
                  and completed_tickets == ["1", "2"],
                  "the replay issued or completed an extra read")
    for ticket in (1, 2):
        trace.sectors(ticket, SWAP_SECTORS)
    trace.require(not trace.events(r"swap: discard .*|swap-in: (?:cancel|stale|retry|failed) .*|process: fault .*"),
                  "the successor was cancelled, retried or faulted")

    before, after = map(int, trace.one(completed).groups())
    trace.require(before > 0 and after == before, "physical page baseline changed")
    payload = bytes([0xa6]) * len(SWAP_SECTORS) * SECTOR
    trace.require(disk == bytes(32 * SECTOR) + payload + bytes(24 * SECTOR),
                  "the persisted successor page differs from the guest pattern")
    return {"replayed_ticket": 1, "successor_ticket": 2, "slot": 0, "generations": [1, 2],
            "root": root, "incarnation": int(incarnation),
            "versions": [int(first_version), int(successor_version)],
            "free_pages": after, "occupied_swap_slots_after": 0, "disk_service": disk_service}
