"""Verify archive page cache reuse across independently scheduled roots."""

from hashlib import sha256
from pathlib import Path
import shutil
import stat

import file_mapping_test
import fs_test
from swap_in_scheduling_test import Trace


FIXTURE = Path(__file__).resolve().parent / "tests" / "smp_concurrency" / "archive_file.asm"
PAGE_SIZE = 4096
FILE = bytes(((offset * 17) ^ (offset >> 7) ^ 0x5a) & 0xff for offset in range(PAGE_SIZE)) + b"WXYZT"
BASES = {1: 0x601ff000, 2: 0x70400000}


def verify(image, folder, qemu_monitor, wait_for, linker, *, run_case):
    name = "concurrent-archive-cache-2cpu"
    program = fs_test.link_program(linker, folder, name, FIXTURE)
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/archive-pages", regular, FILE),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    serial = folder / f"{name}.log"
    lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for)
    trace = Trace(name, "\n".join(lines))
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(serial),
            **verify_trace(trace)}


def verify_trace(trace):
    dispatches = {event.groups() for event in trace.events(
        r"smp-concurrent: process dispatch cpu=([01]) pid=([12]) seq=\d+ root=(0x[0-9a-f]+)"
    )}
    trace.require(len(dispatches) == 2 and {(cpu, pid) for cpu, pid, _ in dispatches} == {("0", "1"), ("1", "2")}
                  and len({root for _, _, root in dispatches}) == 2, "the readers did not use separate roots and CPUs")
    roots = {pid: root for _, pid, root in dispatches}
    reserves = trace.events(file_mapping_test.RESERVE.pattern)
    trace.require({event.groups()[:6] for event in reserves} ==
                  {(str(pid), f"{address:#x}", "0x2000", "0x0", "1", "1") for pid, address in BASES.items()}
                  and len(reserves) == 2 and len({event[7] for event in reserves}) == 1,
                  "the readers did not reserve the same backing")
    backing = reserves[0][7]

    installed = trace.events(file_mapping_test.MAP.pattern)
    trace.require(len(installed) == 4, "expected one first-touch installation per root and page")
    trace.require(max(event.start() for event in reserves) < installed[0].start(),
                  "a reader installed a page before its peer reserved the region")
    frames = {}
    staged_misses = {}
    staged_reuses = {}
    for offset in (0, PAGE_SIZE):
        pages = [event for event in installed if int(event[3], 16) == offset]
        trace.require({(event[1], event[2], event[4]) for event in pages} ==
                      {(str(pid), f"{address + offset:#x}", backing) for pid, address in BASES.items()},
                      f"wrong root aliases or backing for offset {offset:#x}")
        trace.require([event[5] for event in pages] == ["new", "reuse"] and len({event[6] for event in pages}) == 1,
                      f"two roots did not publish one shared cache frame at offset {offset:#x}")
        frames[f"{offset:#x}"] = pages[0][6]
        for pid, address in BASES.items():
            fault = trace.one(rf"smp-concurrent: process page-fault cpu={pid - 1} pid={pid} "
                              rf"address={address + offset:#x} error=0x4")
            mapping = next(event for event in pages if int(event[1]) == pid)
            trace.require(fault.start() < mapping.start(), "mapping preceded its faulting slice")
            staged = verify_staging(trace, fault, mapping, roots[str(pid)])
            if staged is not None:
                phases = staged_misses if mapping[5] == "new" else staged_reuses
                phases[f"{offset:#x}"] = staged
    trace.require(len(set(frames.values())) == 2, "distinct file offsets used the same physical page")

    for pid, marker in (("1", "50"), ("2", "43")):
        done = trace.one(rf"user: write_byte=0x{marker}")
        trace.require(max(event.start() for event in installed if event[1] == pid) < done.start(),
                      "a reader reported before validating the archive data")
    complete = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    trace.ordered(r"user: write_byte=0x43", r"process: exit pid=2 status=47",
                  r"process: reap parent=1 pid=2 result=47", r"process: exit pid=1 status=0", complete)
    trace.require(not trace.events(r"process: fault .*"), "one reader faulted while validating bytes")
    before, after = map(int, trace.one(complete).groups())
    trace.require(before > 0 and before == after, "physical page baseline changed")
    return {"roots": roots, "backing": int(backing), "shared_frames_by_offset": frames,
            "staged_cache_misses": staged_misses, "staged_cache_reuses": staged_reuses,
            "file_bytes_verified_per_root": len(FILE), "zero_tail_bytes_verified_per_root": PAGE_SIZE - 5,
            "free_pages": after}


def verify_staging(trace, fault, mapping, root):
    pid, address = mapping[1], mapping[2]
    identity = rf"cpu={int(pid) - 1} pid={pid} root={root}"
    preparations = trace.events(rf"smp-archive: prepare seq=(\d+) {identity} incarnation=[1-9]\d* "
                                rf"version=(\d+) address={address}")
    if mapping[5] == "reuse" and not preparations:
        return None
    trace.require(len(preparations) == 1, "expected one preparation for a staged cache request")
    prepared = preparations[0]
    sequence, version = map(int, prepared.groups())
    request = rf"seq={sequence} {identity} address={address}"
    copied = trace.one(rf"smp-archive: copied {request}")
    published = trace.one(rf"smp-archive: publish {request} version={version + 1}")
    trace.require(fault.start() < prepared.start() < copied.start() < mapping.start() < published.start(),
                  "cache miss did not complete the off-lock copy and publish in order")
    return {"pid": int(pid), "sequence": sequence, "version": version + 1}
