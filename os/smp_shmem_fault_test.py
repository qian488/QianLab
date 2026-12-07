"""Verify concurrent first touches of shared anonymous pages across two roots."""

from hashlib import sha256
from pathlib import Path
import shutil
import stat

import fs_test
from swap_in_scheduling_test import Trace


FIXTURE = Path(__file__).resolve().parent / "tests" / "smp_concurrency" / "shmem_fault.asm"
PAGE_SIZE = 4096
ROUNDS = 32
BASE = 0x601ff000


def verify(image, folder, qemu_monitor, wait_for, linker, *, run_case):
    name = "concurrent-shmem-fault-2cpu"
    program = fs_test.link_program(linker, folder, name, FIXTURE)
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for)
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(folder / f"{name}.log"),
            **verify_trace(Trace(name, "\n".join(lines)))}


def verify_trace(trace):
    dispatches = {event.groups() for event in trace.events(
        r"smp-concurrent: process dispatch cpu=([01]) pid=([12]) seq=\d+ root=(0x[0-9a-f]+)"
    )}
    trace.require({(cpu, pid) for cpu, pid, _ in dispatches} == {("0", "1"), ("1", "2")}
                  and len(dispatches) == 2 and len({root for _, _, root in dispatches}) == 2,
                  "the readers did not use separate roots and CPUs")
    roots = {int(pid): root for _, pid, root in dispatches}
    reserve = trace.one(rf"shmem: reserve pid=1 address={BASE:#x} length={ROUNDS * PAGE_SIZE:#x} "
                        r"id=(\d+) pages-before=(\d+) pages-after=(\d+)")
    backing = reserve[1]
    trace.require(reserve[2] == reserve[3], "reservation allocated pages before first touch")

    installed = trace.events(rf"shmem: fault pid=([12]) address=(0x[0-9a-f]+) id={backing} "
                             r"mode=(new|reuse) frame=(0x[0-9a-f]+) pages-before=\d+ pages-after=\d+")
    trace.require(len(installed) == 2 * ROUNDS and reserve.start() < installed[0].start(),
                  "expected one shared mapping per root and page after reservation")
    faults = trace.events(r"smp-concurrent: process page-fault cpu=([01]) pid=([12]) "
                          r"address=(0x[0-9a-f]+) error=(0x[0-9a-f]+)")
    frames = {}
    staged_new = 0
    staged_reuse = 0
    for address in range(BASE, BASE + ROUNDS * PAGE_SIZE, PAGE_SIZE):
        pages = [event for event in installed if event[2] == f"{address:#x}"]
        trace.require({event[1] for event in pages} == {"1", "2"} and [event[3] for event in pages] == ["new", "reuse"]
                      and len({event[4] for event in pages}) == 1,
                      f"expected two mappings of one shared frame at {address:#x}")
        frames[f"{address:#x}"] = pages[0][4]
        page_faults = [event for event in faults if int(event[3], 16) & -PAGE_SIZE == address]
        trace.require(len(page_faults) == 2 and {event.groups() for event in page_faults} ==
                      {("0", "1", f"{address:#x}", "0x4"), ("1", "2", f"{address:#x}", "0x4")},
                      f"expected two first-read faults and writable shared mappings at {address:#x}")
        for mapping in pages:
            pid = int(mapping[1])
            fault = next(event for event in page_faults if int(event[2]) == pid)
            trace.require(fault.start() < mapping.start(), "mapping preceded its faulting slice")
            if verify_staging(trace, fault, mapping, roots[pid]):
                if mapping[3] == "new":
                    staged_new += 1
                else:
                    staged_reuse += 1
    trace.require(len(set(frames.values())) == ROUNDS, "distinct shared pages used the same physical frame")
    trace.require(staged_new > 0, "no shared page was initialized outside the runtime lock")

    for pid, marker in (("1", "50"), ("2", "43")):
        done = trace.one(rf"user: write_byte=0x{marker}")
        trace.require(max(event.start() for event in installed if event[1] == pid) < done.start(),
                      "a reader reported before validating its shared pages")
    complete = r"smp-concurrent: complete cpus=2 pages-before=(\d+) pages-after=(\d+)"
    trace.ordered(r"user: write_byte=0x43", r"process: exit pid=2 status=48",
                  r"process: reap parent=1 pid=2 result=48", r"process: exit pid=1 status=0", complete)
    trace.require(not trace.events(r"process: fault .*"), "one reader faulted while checking the shared pages")
    before, after = map(int, trace.one(complete).groups())
    trace.require(before > 0 and before == after, "physical page baseline changed")
    return {"roots": roots, "backing": int(backing), "shared_frames_by_address": frames,
            "staged_new_mappings": staged_new, "staged_reuses": staged_reuse,
            "zero_bytes_verified_per_root": ROUNDS * PAGE_SIZE, "free_pages": after}


def verify_staging(trace, fault, mapping, root):
    pid, address, mode = mapping[1], mapping[2], mapping[3]
    identity = rf"cpu={int(pid) - 1} pid={pid} root={root}"
    preparations = trace.events(rf"smp-shmem: prepare seq=(\d+) {identity} incarnation=[1-9]\d* "
                                rf"version=(\d+) address={address}")
    if mode == "reuse" and not preparations:
        return False
    trace.require(len(preparations) == 1, "expected one preparation for a staged shared fault")
    prepared = preparations[0]
    sequence, version = map(int, prepared.groups())
    request = rf"seq={sequence} {identity} address={address}"
    cancelled = trace.events(rf"smp-shmem: cancel {request} reason=frame-unavailable")
    if cancelled:
        trace.require(len(cancelled) == 1
                      and fault.start() < prepared.start() < cancelled[0].start() < mapping.start()
                      and not trace.events(rf"smp-shmem: (?:copied {request}|publish {request} version=\d+)"),
                      "shared fault allocation fallback did not follow the cancelled preparation")
        return False
    copied = trace.one(rf"smp-shmem: copied {request}")
    published = trace.one(rf"smp-shmem: publish {request} version={version + 1}")
    trace.require(fault.start() < prepared.start() < copied.start() < mapping.start() < published.start(),
                  "shared fault did not complete the off-lock initialization and publish in order")
    return True
