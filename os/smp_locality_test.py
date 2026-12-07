"""Verify the QianOS affinity scheduler and ready-task ownership in QEMU."""

import json
from pathlib import Path
import re
import shutil
import stat

import fs_test
import smp_concurrency_test
import smp_scaling_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "smp_locality"
TIMED_FUTEX_ROUNDS = 6
ENQUEUE = re.compile(r"smp-locality: enqueue pid=(\d+) generation=(\d+) home=(\d+)")
RESERVE = re.compile(r"smp-locality: reserve cpu=(\d+) pid=(\d+) generation=(\d+)")
SCHEDULE = re.compile(r"smp-locality: schedule cpu=(\d+) pid=(\d+) generation=(\d+) seq=(\d+)")
METRICS = re.compile(r"smp-locality: metrics queued=(\d+) notifications=(\d+) "
                     r"coalesced=(\d+) empty=(\d+) steal-attempts=(\d+)")
FUTEX_WAKE = re.compile(r"smp-concurrent: process wake cpu=(\d+) pid=(\d+) reason=futex ticket=(\d+)")
PARK_SENT = re.compile(r"smp-locality: park sent source=0 target=1 pid=2 generation=(\d+)")
SNAPSHOT = re.compile(r"smp-locality: snapshot cpu=2 pid=(\d+) generation=(\d+)")
STALE = re.compile(r"smp-locality: stale cpu=2 pid=(\d+) generation=(\d+)")


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    profile = "release" if release else "debug"
    folder = target_dir / "smp-locality" / profile
    folder.mkdir(parents=True, exist_ok=True)
    boot_program = fs_test.link_program(
        linker, folder, "boot", smp_scaling_test.FIXTURES / "boot.asm",
    )
    futex_program = fs_test.link_program(
        linker, folder, "futex", smp_concurrency_test.FIXTURES / "futex.asm",
        (f"ROUNDS={smp_concurrency_test.FUTEX_ROUNDS}",),
    )
    results = {}
    for lock in ("shared", "per-cpu"):
        cases = (
            ("startup", boot_program, (1, 2, 3, 4), ()),
            ("skew", boot_program, (4,), (("etc/smp-test-placement", b"cpu1"),)),
            ("futex", futex_program, (4,), ()),
        )
        for workload, program, cpu_counts, options in cases:
            case = f"{workload}-{lock}"
            boot = build_guest(image, folder, case, program, lock, options)
            for cpus in cpu_counts:
                name = f"{case}-{cpus}cpu"
                lines = smp_scaling_test.run_boot(
                    boot, folder, name, cpus, qemu_monitor, wait_for, timeout=60,
                )
                require = smp_scaling_test.trace_checks(lines, name)
                summary = smp_scaling_test.verify_boot(cpus, lines, require)
                summary.update(verify_generations(cpus, lines, require))
                trace = smp_scaling_test.process_trace(cpus, lines, require)
                if workload == "futex":
                    summary.update(smp_concurrency_test.verify_futex_trace(
                        lines, require, cpus=cpus, fixed_placement=False,
                    ))
                    require(set(trace["roots"]) == {1, 2} and len(set(trace["roots"].values())) == 2
                            and trace["dispatch_cpus"][1] == [0], "futex partners lost their address spaces")
                    summary.update(verify_futex_affinity(lines, trace["migrations"], require))
                else:
                    verify_compute(cpus, trace, require, skewed=workload == "skew")
                del trace["roots"], trace["reaped"]
                results[name] = {**summary, **trace, **smp_scaling_test.artifacts(boot, folder, name),
                                 "ready_policy": "affinity", "ready_lock": lock}
    park_program = fs_test.link_program(linker, folder, "park", FIXTURES / "park.asm")
    timed_futex_program = fs_test.link_program(
        linker, folder, "timed-futex", FIXTURES / "timed_futex.asm",
        (f"ROUNDS={TIMED_FUTEX_ROUNDS}",),
    )
    reuse_program = fs_test.link_program(linker, folder, "stale-reuse", FIXTURES / "stale_reuse.asm")
    interleavings = (
        ("park-window", 2, park_program, (("etc/smp-test-park-window", b"1"),), verify_park),
        ("stale-candidate", 4, boot_program,
         (("etc/smp-test-placement", b"cpu1"), ("etc/smp-test-stale-candidate", b"2")), verify_stale),
        ("stale-reuse", 3, reuse_program, (("etc/smp-test-placement", b"cpu1"),
         ("etc/smp-test-stale-candidate", b"2"), ("etc/smp-test-stale-reuse", b"1")), verify_stale_reuse),
        ("timed-futex", 4, timed_futex_program, (), verify_timed_futex),
    )
    for case, cpus, program, options, check in interleavings:
        name = f"{case}-{cpus}cpu"
        boot = build_guest(image, folder, case, program, "per-cpu", options)
        lines = smp_scaling_test.run_boot(boot, folder, name, cpus, qemu_monitor, wait_for)
        require = smp_scaling_test.trace_checks(lines, name)
        coverage = smp_scaling_test.verify_boot(cpus, lines, require)
        coverage.update(verify_generations(cpus, lines, require))
        trace = smp_scaling_test.process_trace(cpus, lines, require)
        results[name] = {**coverage, **check(lines, trace, require),
                         **smp_scaling_test.artifacts(boot, folder, name),
                         "ready_policy": "affinity", "ready_lock": "per-cpu"}
    program = fs_test.link_program(linker, folder, "independent-root", FIXTURES / "independent_root.asm")
    name = "independent-root-4cpu"
    boot = build_guest(image, folder, name, program, "per-cpu", (
        ("etc/live-vmem-test", b""),
        ("etc/smp-test-independent-root", b"1"),
    ))
    lines = smp_scaling_test.run_boot(boot, folder, name, 4, qemu_monitor, wait_for)
    require = smp_scaling_test.trace_checks(lines, name)
    results[name] = {**smp_scaling_test.verify_boot(4, lines, require),
                     **verify_generations(4, lines, require),
                     **verify_independent_root(lines, require),
                     **smp_scaling_test.artifacts(boot, folder, name),
                     "ready_policy": "affinity", "ready_lock": "per-cpu"}
    (folder / "correctness.json").write_text(
        json.dumps({"schema": 1, "profile": profile, "results": results}, indent=2) + "\n",
        encoding="utf-8",
    )
    print(f"QEMU R8 locality: verified {len(results)} cases")
    return results


def build_guest(image, folder, name, program, lock, options=()):
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"balanced-process"),
        ("etc/smp-ready-policy", regular, b"affinity"),
        ("etc/smp-ready-lock", regular, lock.encode("ascii")),
        *((path, regular, content) for path, content in options),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    return boot


def verify_compute(cpus, trace, require, *, skewed):
    require(set(trace["roots"]) == {1, 2, 3, 4} and len(set(trace["roots"].values())) == 4,
            "expected four independent processes")
    require(trace["dispatch_cpus"][1] == [0], "PID 1 must stay on CPU 0")
    require(trace["reaped"] == [(2, 41), (3, 42), (4, 43)],
            "workers did not verify their saved context")
    require(trace["syscall_cpus"] == trace["preempted_cpus"] == list(range(cpus)),
            "every CPU must execute user syscalls and preempt a task")
    require(trace["peak_overlapping_slices"] == cpus, "missing overlapping user slices")
    if skewed:
        require(len(trace["migrations"]) >= 2, "idle cores did not take ready work from a loaded core")


def one(lines, pattern, require):
    matches = [(index, match) for index, line in enumerate(lines) if (match := re.fullmatch(pattern, line))]
    require(len(matches) == 1, f"expected one {pattern}, observed {len(matches)}")
    return matches[0]


def verify_generations(cpus, lines, require):
    ready = {}
    scheduled = {}
    dispatched = set()
    latest_generation = 0
    reservations = 0
    for line in lines:
        if enqueue := ENQUEUE.fullmatch(line):
            pid, generation, home = map(int, enqueue.groups())
            require(generation > latest_generation and 0 <= home < cpus,
                    f"invalid ready generation or CPU in {line}")
            latest_generation = generation
            ready[generation] = pid
        elif reservation := RESERVE.fullmatch(line):
            target, pid, generation = map(int, reservation.groups())
            require(0 <= target < cpus and ready.get(generation) == pid,
                    f"reservation does not name a ready task in {line}")
            reservations += 1
        elif schedule := SCHEDULE.fullmatch(line):
            cpu, pid, generation, sequence = map(int, schedule.groups())
            require(0 <= cpu < cpus and ready.pop(generation, None) == pid and sequence not in scheduled,
                    f"duplicate or mismatched ready ownership in {line}")
            scheduled[sequence] = (cpu, pid)
        elif dispatch := smp_scaling_test.DISPATCH.fullmatch(line):
            cpu, pid, sequence = map(int, dispatch.groups()[:3])
            require(scheduled.get(sequence) == (cpu, pid) and sequence not in dispatched,
                    f"dispatch did not claim the matching ready generation in {line}")
            dispatched.add(sequence)
    _, counts = one(lines, METRICS, require)
    queued, notified, coalesced, empty, steals = map(int, counts.groups())
    require(not ready and dispatched and dispatched == scheduled.keys() and len(dispatched) == queued,
            "the finished workload must consume each ready generation exactly once")
    require(notified == reservations, "notification count did not match the reservation records")
    return {"queued": queued, "notifications": notified, "coalesced": coalesced,
            "empty_wakes": empty, "steal_attempts": steals}


def verify_futex_affinity(lines, migrations, require):
    pending = {}
    ready = {}
    home_resumptions = 0
    moved_resumptions = 0
    moves = {(move["pid"], move["sequence"]): (move["source"], move["target"]) for move in migrations}
    for line in lines:
        if wake := FUTEX_WAKE.fullmatch(line):
            cpu, pid, ticket = map(int, wake.groups())
            require(pid not in pending, f"two wakes pending for PID {pid}")
            pending[pid] = (cpu, ticket)
        elif enqueue := ENQUEUE.fullmatch(line):
            pid, generation, home = map(int, enqueue.groups())
            if wake := pending.pop(pid, None):
                require(home == wake[0], f"futex ticket {wake[1]} did not publish to its previous CPU")
                ready[generation] = wake
        elif schedule := SCHEDULE.fullmatch(line):
            cpu, pid, generation, sequence = map(int, schedule.groups())
            if wake := ready.pop(generation, None):
                home, ticket = wake
                if cpu == home:
                    home_resumptions += 1
                else:
                    require(moves.get((pid, sequence)) == (home, cpu),
                            f"futex ticket {ticket} resumed on another CPU without a migration")
                    moved_resumptions += 1
    require(not pending and not ready and home_resumptions + moved_resumptions == smp_concurrency_test.FUTEX_ROUNDS,
            "all 1,000 futex wakes must publish and resume exactly once")
    return {"futex_home_resumptions": home_resumptions, "futex_moved_resumptions": moved_resumptions}


def verify_timed_futex(lines, trace, require):
    reaped = []
    same_tick_rounds = []
    for round_index in range(TIMED_FUTEX_ROUNDS):
        long_pid = 2 + 2 * round_index
        short_pid = long_pid + 1
        offset = f"{4 * round_index:#x}"
        long_block, long_wait = one(
            lines, rf"futex: block pid={long_pid} object=(\d+) offset={offset} value=0 deadline=(\d+)", require,
        )
        object_id, long_deadline = map(int, long_wait.groups())
        key = rf"object={object_id} offset={offset}"
        short_block, short_wait = one(
            lines, rf"futex: block pid={short_pid} {key} value=0 deadline=(\d+)", require,
        )
        timeout, expired = one(
            lines, rf"futex: timeout pid={short_pid} {key} deadline={short_wait[1]} tick=(\d+)", require,
        )
        selected, _ = one(lines, rf"futex: ready pid={long_pid} {key}", require)
        wake, woken = one(lines, rf"futex: wake pid=1 {key} limit=1 woken=1 tick=(\d+)", require)
        late_wake, _ = one(lines, rf"futex: wake pid=1 {key} limit=1 woken=0", require)
        short_exit, _ = one(lines, rf"process: exit pid={short_pid} status=101", require)
        long_exit, _ = one(lines, rf"process: exit pid={long_pid} status=102", require)
        timeout_tick = int(expired[1])
        wake_tick = int(woken[1])
        require(int(short_wait[1]) <= timeout_tick <= wake_tick < long_deadline
                and max(short_block, long_block) < timeout < short_exit < selected < wake < long_exit < late_wake,
                f"timed futex round {round_index + 1} did not expire the short waiter before waking the long waiter")
        if int(short_wait[1]) == timeout_tick == wake_tick:
            same_tick_rounds.append(round_index + 1)
        verify_timed_futex_resume(lines, short_pid, timeout, short_exit, require)
        verify_timed_futex_resume(lines, long_pid, wake, long_exit, require)
        reaped.extend(((short_pid, 101), (long_pid, 102)))

    require(trace["reaped"] == reaped and "process: exit pid=1 status=0" in lines,
            "the timed waiters and parent must return the expected statuses")
    require(same_tick_rounds, "no explicit wake and short deadline were observed in the same PIT tick")
    reuse_count = verify_root_reuse(lines, {1, *(pid for pid, _ in reaped)}, require)
    return {"futex_rounds": TIMED_FUTEX_ROUNDS, "same_tick_rounds": same_tick_rounds,
            "reused_roots": reuse_count}


def verify_root_reuse(lines, expected_pids, require):
    registered = re.compile(r"smp-root: register root=(0x[0-9a-f]+) incarnation=(\d+)")
    retired = re.compile(r"smp-root: retire root=(0x[0-9a-f]+) incarnation=(\d+) version=\d+")
    active = {}
    previous = set()
    dispatches = {}
    last_incarnation = 0
    reuse_count = 0
    for line in lines:
        if event := registered.fullmatch(line):
            root, incarnation = event[1], int(event[2])
            require(root not in active and incarnation > last_incarnation,
                    "root registration reused a live root or incarnation")
            active[root] = incarnation
            last_incarnation = incarnation
            if root in previous:
                reuse_count += 1
            previous.add(root)
        elif event := retired.fullmatch(line):
            root, incarnation = event[1], int(event[2])
            require(active.pop(root, None) == incarnation, "root retirement used the wrong incarnation")
        elif event := smp_scaling_test.DISPATCH.fullmatch(line):
            pid, root = int(event[2]), event[4]
            require(root in active, "dispatch used a root outside its registered lifetime")
            identity = (root, active[root])
            require(dispatches.setdefault(pid, identity) == identity, "task changed its address-space identity")
    require(not active and dispatches.keys() == expected_pids
            and len(set(dispatches.values())) == len(expected_pids),
            "each forked task must own one separately retired address space")
    require(reuse_count > 1, "timed futex did not repeatedly reuse a physical page-table root")
    return reuse_count


def verify_timed_futex_resume(lines, pid, completed, exited, require):
    block, blocked = one(lines, rf"smp-concurrent: process block cpu=\d+ pid={pid} reason=futex ticket=(\d+)", require)
    wake, woken = one(lines, rf"smp-concurrent: process wake cpu=(\d+) pid={pid} reason=futex ticket={blocked[1]}", require)
    enqueued = next((ENQUEUE.fullmatch(line) for line in lines[wake + 1:exited]
                     if line.startswith(f"smp-locality: enqueue pid={pid} ")), None)
    require(block < completed < wake < exited and enqueued is not None and enqueued[3] == woken[1],
            f"timed futex ticket {blocked[1]} for PID {pid} did not publish to its previous CPU")
    dispatched, _ = one(lines, rf"smp-locality: schedule cpu=\d+ pid={pid} generation={enqueued[2]} seq=\d+", require)
    require(wake < dispatched < exited, f"timed futex ticket {blocked[1]} for PID {pid} did not resume once")


def verify_park(lines, trace, require):
    window, _ = one(lines, "smp-locality: park window cpu=1", require)
    sent, event = one(lines, PARK_SENT, require)
    generation = event[1]
    halted, _ = one(lines, "smp-locality: park halted cpu=1", require)
    resumed, _ = one(lines, rf"smp-locality: park resumed cpu=1 generation={generation}", require)
    dispatched, _ = one(lines, rf"smp-locality: park dispatched cpu=1 pid=2 generation={generation}", require)
    ready, _ = one(lines, rf"smp-locality: enqueue pid=2 generation={generation} home=1", require)
    reserved, _ = one(lines, rf"smp-locality: reserve cpu=1 pid=2 generation={generation}", require)
    require(int(generation) > 0 and window < ready < reserved < sent < halted < resumed < dispatched,
            "IPI must be sent after the final empty check and before HLT")
    first_child = next(
        (index for index, line in enumerate(lines)
         if (match := smp_scaling_test.DISPATCH.fullmatch(line)) and match[2] == "2"),
        -1,
    )
    require(resumed < first_child and trace["dispatch_cpus"].get(2) == [1],
            "AP did not resume and dispatch the child after the IPI")
    require(trace["reaped"] == [(2, 41)], "the child did not return the expected result")
    return {"park_cpu": 1, "notification_generation": int(generation), "pid": 2}


def verify_stale(lines, trace, require):
    snapshot, candidate = one(lines, SNAPSHOT, require)
    pid, generation = candidate.groups()
    rejected, stale = one(lines, STALE, require)
    require(stale.groups() == (pid, generation) and snapshot < rejected,
            "stale rejection must match the captured candidate generation")
    reserved, _ = one(lines, rf"smp-locality: reserve cpu=2 pid={pid} generation={generation}", require)
    claimed, dispatch = one(
        lines, rf"smp-locality: schedule cpu=(\d+) pid={pid} generation={generation} seq=(\d+)", require,
    )
    source, sequence = map(int, dispatch.groups())
    require(reserved < snapshot < claimed < rejected and source != 2,
            "the source must dispatch the candidate before AP 2 rejects its snapshot")
    require(trace["reaped"] == [(2, 41), (3, 42), (4, 43)], "workers did not verify their saved context")
    return {"snapshot_cpu": 2, "pid": int(pid), "generation": int(generation),
            "intervening_cpu": source, "intervening_dispatch": sequence}


def verify_stale_reuse(lines, trace, require):
    reserved, _ = one(lines, r"smp-locality: reserve cpu=2 pid=3 generation=(\d+)", require)
    snapshot, candidate = one(lines, r"smp-locality: snapshot cpu=2 pid=3 generation=(\d+)", require)
    generation = candidate[1]
    claimed, claim = one(lines, rf"smp-locality: schedule cpu=([01]) pid=3 generation={generation} seq=(\d+)", require)
    exited, _ = one(lines, "process: exit pid=3 status=43", require)
    reaped, _ = one(lines, "process: reap parent=1 pid=3 result=43", require)
    reused, replacement = one(
        lines, rf"smp-locality: reuse slot=(\d+) old-pid=3 old-generation={generation} pid=4 generation=(\d+)", require,
    )
    slot, new_generation = map(int, replacement.groups())
    stale, _ = one(lines, rf"smp-locality: stale cpu=2 pid=3 generation={generation}", require)
    scheduled, dispatch = one(lines, rf"smp-locality: schedule cpu=2 pid=4 generation={new_generation} seq=(\d+)", require)
    require(reserved < snapshot < claimed < exited < reaped < reused < stale < scheduled
            and new_generation > int(generation), "AP 2 must reject the retired identity before claiming the new one")
    require(trace["reaped"] == [(3, 43), (4, 44), (2, 42)], "unexpected old or replacement task results")
    require(trace["dispatch_cpus"].get(4) == [2], "the replacement must run on the AP that held the old snapshot")
    return {"snapshot_cpu": 2, "slot": slot, "old_pid": 3, "old_generation": int(generation),
            "old_dispatch_cpu": int(claim[1]), "new_pid": 4, "new_generation": new_generation,
            "new_dispatch": int(dispatch[1])}


def verify_independent_root(lines, require):
    published, request = one(lines, smp_scaling_test.RANGE, require)
    targets, root, generation = request.groups()
    require(targets == "0x6", "only AP1 and AP2 should share the updated root")
    fault, _ = one(lines, r"smp-concurrent: process page-fault cpu=3 pid=4 address=0x60010000 error=0x4", require)
    allocated, observer = one(
        lines, r"smp-locality: range observer cpu=3 pid=4 root=(0x[0-9a-f]+) frame=(0x[0-9a-f]+)", require,
    )
    observer_root, frame = observer.groups()
    require(observer_root != root, "the observer must use an independent page-table root")
    retained, _ = one(lines, rf"smp-locality: range retained generation={generation} frame={frame} retired=4", require)
    identity = rf"pid=1 root={root} address=0x601ff000 pages=2 generation={generation} op=unmap"
    reclaimed, _ = one(lines, r"vmem: unmap pid=1 address=0x601ff000 length=0x2000 resident=2 "
                       r"pages-before=\d+ pages-after=\d+", require)
    acknowledgements = {}
    for cpu in (1, 2):
        index, ack = one(lines, rf"smp-concurrent: vmem ack cpu=0 target={cpu} {identity} ack=(invlpg|cr3)", require)
        require(retained < index < reclaimed, "range reclamation did not follow the matching acknowledgement")
        acknowledgements[cpu] = ack[1]
    done, _ = one(lines, rf"smp-scale: vmem complete cpu=0 targets=0x6 {identity} retired=4", require)
    require(published < fault < allocated < retained < reclaimed < done,
            "the observer must allocate while the range still holds its retired frames")
    for pid, status in ((2, 41), (3, 41), (4, 43)):
        one(lines, f"process: reap parent=1 pid={pid} result={status}", require)
    one(lines, "process: exit pid=1 status=0", require)
    return {"targets": int(targets, 16), "generation": int(generation), "shared_root": root,
            "observer_cpu": 3, "observer_root": observer_root, "observer_frame": frame,
            "retired_frames": 4, "acknowledgements": acknowledgements}
