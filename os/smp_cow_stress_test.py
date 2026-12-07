"""Verify repeated same-root COW faults and protection on two QEMU CPUs."""

from hashlib import sha256
from pathlib import Path
import re
import shutil
import stat

import fs_test
from swap_in_scheduling_test import Trace


FIXTURE = Path(__file__).resolve().parent / "tests" / "smp_concurrency" / "cow_stress.asm"
TARGET = "0x60001000"
ROUND_DONE = "user: write_byte=0x43"
COMPLETE = "smp-concurrent: complete cpus=2 "
FATAL = ("kernel panic:", "memory: error", "smp-range: error", "smp-concurrent: error")


def verify(image, folder, qemu_monitor, wait_for, linker, *, smoke):
    rounds = 32 if smoke else 10_000
    name = "concurrent-cow-stress-2cpu"
    program = fs_test.link_program(linker, folder, name, FIXTURE, (f"ROUNDS={rounds}",))
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/cow-probe", regular, b"K"),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/cow-rendezvous-test", regular, b""),
        ("etc/smp-stop-wait", regular, b"epoch"),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    serial = folder / f"{name}.log"
    with qemu_monitor(boot, serial, folder / f"{name}.stderr.log", cpus=2,
                      threaded_tcg=True) as (_, process, _):
        wait_for(lambda: has_completed(serial), process, f"running {name}",
                 timeout=30 if smoke else 600)
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(serial),
            **verify_trace(serial, rounds)}


def has_completed(serial):
    # The full workload produces hundreds of thousands of lines. Poll only
    # the end of the serial file and stream the complete trace after exit.
    with serial.open("rb") as stream:
        end = stream.seek(0, 2)
        stream.seek(max(0, end - 4096))
        tail = stream.read().decode("utf-8", errors="replace")
    lines = tail.split("\n")[:-1]
    if any(line.startswith(FATAL) for line in lines):
        raise RuntimeError(tail)
    return any(line.startswith(COMPLETE) for line in lines)


def verify_trace(serial, expected_rounds):
    lines = []
    previous = None
    rounds = 0
    with serial.open(encoding="utf-8", errors="replace") as stream:
        for line in stream:
            line = line.rstrip("\r\n")
            if line.startswith(FATAL):
                raise RuntimeError(f"{serial}: {line}")
            if line == ROUND_DONE:
                rounds += 1
                previous = verify_round(Trace(f"{serial} round {rounds}", "\n".join(lines)),
                                        rounds, previous)
                lines.clear()
            else:
                lines.append(line)

    trace = Trace(str(serial), "\n".join(lines))
    trace.require(rounds == expected_rounds, f"expected {expected_rounds} checked rounds, saw {rounds}")
    root, incarnation, version, stable_pages, _, _ = previous
    trace.ordered(r"process: exit pid=1 status=0",
                  rf"smp-root: retire root={root} incarnation={incarnation} version={version}",
                  COMPLETE + r"pages-before=\d+ pages-after=\d+")
    trace.require(len(trace.events(r"smp-root: retire .*")) == 1, "unexpected root retirement after the final round")
    before, after = map(int, trace.one(COMPLETE + r"pages-before=(\d+) pages-after=(\d+)").groups())
    trace.require(before > 0 and after == before, "physical page baseline changed after cleanup")
    return {"rounds": rounds, "cow_copies": rounds, "cow_merges": rounds,
            "protection_changes": 2 * rounds, "remote_invlpg_acks": rounds,
            "free_pages_during_rounds": stable_pages, "free_pages_after_cleanup": after,
            "retired_root_incarnations": rounds + 1}


def verify_round(trace, number, previous):
    observer_pid = 2 * number
    sibling_pid = observer_pid + 1
    fork = trace.one(rf"process: fork parent=1 pid={observer_pid} shared=(\d+) "
                     r"pages-before=(\d+) pages-after=(\d+)")
    shared, pages_before, pages_after = map(int, fork.groups())
    trace.require(shared > 0 and pages_before > pages_after > 0, "fork did not retain inherited pages")
    thread = trace.one(rf"thread: create parent=1 pid={sibling_pid} root=(0x[0-9a-f]+) .*?")
    root = thread[1]

    readonly = trace.one(rf"vmem: protect root={root} address={TARGET} length=0x1000 prot=1")
    writable = trace.one(rf"vmem: protect root={root} address={TARGET} length=0x1000 prot=3")
    change = trace.one(rf"smp-transaction: prepare root={root} id=(\d+) old-version=(\d+) "
                       rf"new-version=(\d+) cpu=1 address={TARGET} pages=1 op=protect active=0x1")
    txid, old_version, new_version = map(int, change.groups())
    publication = trace.one(rf"smp-transaction: publish root={root} id={txid} version={new_version} "
                            r"targets=0x1 generation=(\d+)")
    ack = trace.one(rf"smp-concurrent: vmem ack cpu=1 target=0 pid={sibling_pid} root={root} "
                    rf"address={TARGET} pages=1 generation={publication[1]} op=protect ack=invlpg")
    completion = trace.one(rf"smp-transaction: complete root={root} id={txid} version={new_version} ack=0x1")

    faults = trace.events(rf"smp-concurrent: process page-fault cpu=([01]) pid=(\d+) "
                          rf"address=({TARGET}|0x60001001) error=0x7")
    trace.require({fault.groups() for fault in faults} ==
                  {("0", "1", TARGET), ("1", str(sibling_pid), "0x60001001")} and len(faults) == 2,
                  "the two same-root stores did not each fault once")
    prepared = trace.one(rf"smp-cow: prepare seq=(\d+) cpu=([01]) pid=(\d+) root={root} "
                         rf"incarnation=(\d+) version={new_version} address={TARGET}")
    seq, cpu, pid, incarnation = map(int, prepared.groups())
    trace.require((cpu, pid) in ((0, 1), (1, sibling_pid)), "COW copy came from an unexpected writer")
    writer_fault = next(fault for fault in faults if int(fault[2]) == pid)
    writer_stop = trace.one(rf"smp-concurrent: process stop cpu={cpu} pid={pid} seq={seq} "
                           r"ticks=\d+ vector=0xe local-queries=\d+")
    writer_commit = trace.one(rf"smp-concurrent: process commit cpu={cpu} pid={pid} seq={seq} root={root}")
    trace.require(writer_stop.start() < writer_fault.start() < prepared.start(),
                  "COW preparation did not use the faulting slice")
    other_pid = sibling_pid if pid == 1 else 1
    request = rf"seq={seq} cpu={cpu} pid={pid} root={root} address={TARGET}"
    copied = trace.one(rf"smp-cow: copied {request}")
    install = trace.one(rf"cow: write pid={pid} address={TARGET} mode=copy pages-before=(\d+) pages-after=(\d+)")
    trace.require(int(install[1]) - int(install[2]) == 1, "COW publication did not use exactly one new frame")
    cow_version = new_version + 1
    published = trace.one(rf"smp-cow: publish {request} version={cow_version}")
    merged = trace.one(rf"smp-cow: merge pid={other_pid} root={root} version={cow_version} "
                       rf"address={TARGET} error=0x7 reason=cow-merged")
    trace.require(not trace.events(r"smp-cow: cancel .*|smp-transaction: stale-complete .*"),
                  "valid COW and protection requests must complete without cancellation")
    trace.require(len(trace.events(rf"cow: write pid=\d+ address={TARGET} mode=\w+ .*")) == 1,
                  "the shared-root writers installed more than one mapping")

    observer = trace.one(rf"process: reap parent=1 pid={observer_pid} result=41")
    sibling = trace.one(rf"process: reap parent=1 pid={sibling_pid} result=42")
    observer_slices = trace.events(rf"smp-concurrent: process dispatch cpu=1 pid={observer_pid} seq=\d+ root=(0x[0-9a-f]+)")
    observer_roots = {event[1] for event in observer_slices}
    trace.require(len(observer_roots) == 1 and root not in observer_roots, "the observer did not use an independent root")
    observer_root = observer_slices[0][1]
    observer_register = trace.one(rf"smp-root: register root={observer_root} incarnation=([1-9]\d*)")
    observer_incarnation = int(observer_register[1])
    observer_exit = trace.one(rf"process: exit pid={observer_pid} status=41")
    sibling_exit = trace.one(rf"process: exit pid={sibling_pid} status=42")
    observer_retire = trace.one(rf"smp-root: retire root={observer_root} incarnation={observer_incarnation} version=0")
    trace.require(observer_slices[-1].start() < observer_exit.start()
                  and len(trace.events(r"smp-root: retire .*")) == 1,
                  "the observer did not retire its root after the final slice")
    if number == 1:
        writer_register = trace.one(rf"smp-root: register root={root} incarnation={incarnation}")
        trace.require(writer_register.start() < readonly.start(), "the writer used an unregistered root")
    trace.require(len(trace.events(r"smp-root: register .*")) == (2 if number == 1 else 1),
                  "unexpected root registered during a COW round")
    positions = [match.start() for match in (readonly, fork, thread, writable, change, publication, ack,
                 completion, *faults, prepared, copied, writer_commit, install, published, merged,
                 sibling_exit, sibling, observer_exit, observer_retire, observer)]
    trace.require(positions == sorted(set(positions)), "permission, COW, or observer events were out of order")
    trace.require(fork.start() < observer_register.start() < observer_slices[0].start() < thread.start(),
                  "the observer entered before registering the forked root or after the sibling ran")
    trace.require(incarnation > 0 and new_version == old_version + 1, "invalid root identity or protection version")
    if previous is not None:
        last_root, last_incarnation, last_version, last_pages, last_txid, last_observer_incarnation = previous
        trace.require((root, incarnation, old_version, pages_before, txid) ==
                      (last_root, last_incarnation, last_version + 2, last_pages, last_txid + 1),
                      "root identity, versions, or free pages diverged between rounds")
        trace.require(observer_incarnation > last_observer_incarnation, "a fork reused a retired incarnation")
    else:
        trace.require(observer_incarnation > incarnation, "the observer did not get a new root incarnation")
    return root, incarnation, cow_version, pages_before, txid, observer_incarnation
