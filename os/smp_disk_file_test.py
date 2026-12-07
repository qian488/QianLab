"""Reject stale ATA file-page completions after an SMP mapping change."""

from hashlib import sha256
import shutil
import stat

import fs_test
from swap_in_scheduling_test import FIXTURES, SECTOR, Trace


ADDRESS = "0x60001000"
FILE_SECTORS = list(range(8, 16))


def verify(image, folder, qemu_monitor, wait_for, linker, *, run_case, disk_service=None):
    results = {}
    cases = [("remap", ("REMAP",)), ("version", ()), ("joined", ("JOINED",))]
    if disk_service == "split-command":
        cases.append(("timeout", ("TIMEOUT",)))
    for case, defines in cases:
        name = f"concurrent-disk-file-{case}-2cpu"
        program = fs_test.link_program(linker, folder, name, FIXTURES / "disk_file_stale.asm", defines)
        directory = stat.S_IFDIR | 0o755
        regular = stat.S_IFREG | 0o644
        entries = [
            ("bin", directory, b""),
            ("bin/init", regular | 0o111, program),
            ("etc", directory, b""),
            ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
            ("etc/observe-disk-gate", regular, b""),
        ]
        if disk_service is not None:
            entries.append(("etc/smp-disk-service", regular, disk_service.encode("ascii")))
        archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
        boot = folder / f"{name}.img"
        shutil.copyfile(image(archive), boot)
        disk = folder / f"{name}-data.img"
        disk.write_bytes(bytes(8 * SECTOR) + b"\x79" * (8 * SECTOR) + bytes(48 * SECTOR))
        lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for, memory_mib=4,
                         data_drive={"driver": "file", "filename": str(disk), "cache": {"no-flush": True}})
        trace = Trace(name, "\n".join(lines))
        service = disk_service or "split"
        trace.one(rf"smp-disk: service mode={service}")
        if case == "joined":
            result = verify_joined(trace)
        elif case == "timeout":
            result = verify_timeout(trace)
        else:
            result = verify_trace(trace, case)
        results[name] = {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(folder / f"{name}.log"),
                         "disk_service": service, **result}
    return results


def verify_trace(trace, case):
    def request(ticket):
        return (rf"disk-file: request ticket={ticket} pid=2 root=(0x[0-9a-f]+) incarnation=(\d+) "
                rf"version=(\d+) address={ADDRESS} backing=(\d+) region=(\d+)")

    old_root, old_incarnation, old_version, old_backing, old_region = trace.one(request(1)).groups()
    new_root, new_incarnation, new_version, new_backing, new_region = trace.one(request(2)).groups()
    trace.require((old_root, old_incarnation, old_backing) == (new_root, new_incarnation, new_backing),
                  "retry changed the shared root or the disk backing identity")
    trace.require(int(old_incarnation) > 0 and int(new_version) == int(old_version) + 1,
                  "the range change did not advance the live root version")
    trace.require((new_region != old_region) == (case == "remap"), "incorrect mapping identity across retry")
    reason = "mapping-changed" if case == "remap" else "root-version"
    cancellation = (rf"disk-file: cancel ticket=1 pid=2 root={old_root} incarnation={old_incarnation} "
                    rf"version={old_version} address={ADDRESS} backing={old_backing} region={old_region} reason={reason}")
    change = (rf"smp-transaction: local-update root={old_root} version={new_version} op=unmap" if case == "remap" else
              rf"vmem: protect root={old_root} address=0x60003000 length=0x1000 prot=1")
    issue = r"ata-async: issue ticket=1 lba=8 mode=deferred"
    second_issue = r"ata-async: issue ticket=2 lba=8 mode=deferred"
    first_irq = trace.events(r"ata-async: irq ticket=1 status=0x[0-9a-f]+")
    second_irq = trace.events(r"ata-async: irq ticket=2 status=0x[0-9a-f]+")
    trace.require(first_irq and trace.one(issue).start() < first_irq[0].start() < trace.one(change).start(),
                  "the mapping changed before the first IRQ")
    trace.require(second_irq and trace.one(second_issue).start() < second_irq[0].start()
                  < trace.one(r"ata-async: release ticket=2").start(), "the retry did not wait for its own IRQ")
    complete = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    trace.ordered(
        rf"thread: create parent=1 pid=2 root={old_root} stack=0x60202000 tls=0x0",
        request(1), issue, change, r"user: write_byte=0x4d", r"ata-async: release ticket=1",
        cancellation, request(2), second_issue, r"ata-async: release ticket=2",
        r"disk-file: staged ticket=2",
        rf"disk-file: map ticket=2 pid=2 address={ADDRESS} frame=0x[0-9a-f]+",
        r"user: write_byte=0x44", r"process: reap parent=1 pid=2 result=45",
        r"process: exit pid=1 status=0", complete,
    )
    trace.sectors(1, FILE_SECTORS)
    trace.sectors(2, FILE_SECTORS)
    trace.require(not trace.events(r"disk-file: staged ticket=1|disk-file: map ticket=1 .*|disk-file: failed .*|process: fault .*"),
                  "a stale request installed a page or the guest could not consume fresh data")
    trace.require(len(trace.events(r"disk-file: request .*")) == 2, "the guest started another file read")
    before, after = map(int, trace.one(complete).groups())
    trace.require(before > 0 and after == before, "physical page baseline changed")
    return {"root": old_root, "backing": int(old_backing), "old_region": int(old_region),
            "new_region": int(new_region), "cancel_reason": reason, "free_pages": after}


def verify_joined(trace):
    request = (rf"disk-file: request ticket=1 pid=2 root=(0x[0-9a-f]+) incarnation=(\d+) "
               rf"version=(\d+) address={ADDRESS} backing=(\d+) region=(\d+)")
    root, incarnation, version, backing, region = trace.one(request).groups()
    alias = (rf"disk-file: request ticket=1 pid=1 root={root} incarnation={incarnation} "
             rf"version={version} address=0x60003000 backing={backing} region=(\d+)")
    trace.require(trace.one(alias)[1] != region, "the requests did not use different regions")
    pte = rf"disk-file: map ticket=1 pid=1 address=0x60003000 frame=(0x[0-9a-f]+)"
    frame = trace.one(pte)[1]
    shared_pte = rf"disk-file: map ticket=1 pid=2 address={ADDRESS} frame={frame}"
    complete = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    trace.ordered(
        r"disk-file: block ticket=1 pid=2 joined=false", request,
        r"ata-async: issue ticket=1 lba=8 mode=deferred",
        r"disk-file: block ticket=1 pid=1 joined=true", alias, r"disk-file: staged ticket=1",
        pte, shared_pte, rf"smp-transaction: local-update root={root} version={int(version) + 1} op=disk-file",
        r"user: write_byte=0x44", r"process: reap parent=1 pid=2 result=45",
        r"process: exit pid=1 status=0", complete,
    )
    trace.sectors(1, FILE_SECTORS)
    trace.require(len(trace.events(r"disk-file: request .*")) == 2
                  and len(trace.events(r"smp-transaction: local-update .* op=disk-file")) == 1,
                  "loading one backing did not publish one version for both aliases")
    before, after = map(int, trace.one(complete).groups())
    trace.require(before > 0 and after == before, "physical page baseline changed")
    return {"root": root, "backing": int(backing), "ticket": 1, "frame": frame,
            "installed_aliases": 2, "free_pages": after}


def verify_timeout(trace):
    first_issue = r"ata-async: issue ticket=1 lba=8 mode=deferred"
    second_issue = r"ata-async: issue ticket=2 lba=8 mode=pio"
    complete = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    trace.ordered(
        r"disk-file: block ticket=1 pid=2 joined=false", first_issue,
        r"ata-async: irq ticket=1 status=0x[0-9a-f]+", r"user: write_byte=0x4d",
        r"ata-async: timeout ticket=1", r"ata-async: reset ticket=1 status=0x[0-9a-f]+",
        r"disk-file: failed ticket=1 pid=2 result=-5", r"disk-file: block ticket=2 pid=2 joined=false",
        second_issue, r"disk-file: staged ticket=2",
        rf"disk-file: map ticket=2 pid=2 address={ADDRESS} frame=0x[0-9a-f]+",
        r"user: write_byte=0x44", r"process: reap parent=1 pid=2 result=45",
        r"process: exit pid=1 status=0", complete,
    )
    trace.sectors(1, [])
    trace.sectors(2, FILE_SECTORS)
    trace.require(not trace.events(r"ata-async: release ticket=1|disk-file: (?:staged|map) ticket=1(?: .*)?"),
                  "the timed-out read progressed past its gate")
    before, after = map(int, trace.one(complete).groups())
    trace.require(before > 0 and after == before, "physical page baseline changed")
    return {"timed_out_ticket": 1, "installed_ticket": 2, "free_pages": after}
