"""Verify independent CPU scheduling and cross-core VM operations in QEMU."""

from functools import partial
from hashlib import sha256
import json
from pathlib import Path
import re
import shutil
import stat

import fs_test
import smp_archive_file_test
import smp_disk_file_test
import smp_fault_cleanup_test
import smp_fault_exec_test
import swap_in_scheduling_test as swap_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "smp_concurrency"
FUTEX_ROUNDS = 1000
DISPATCH = re.compile(
    r"smp-concurrent: dispatch cpu=([01]) task=(left|right) seq=(\d+) root=(0x[0-9a-f]+)"
)
STOP = re.compile(
    r"smp-concurrent: stop cpu=([01]) task=(left|right) seq=(\d+) "
    r"reason=(preempted|syscall|fault) ticks=(\d+)"
)
SYSCALL = re.compile(
    r"smp-concurrent: syscall cpu=([01]) task=(left|right) seq=(\d+) number=(\d+) result=(-?\d+)"
)
EXIT = re.compile(
    r"smp-concurrent: exit cpu=([01]) task=(left|right) status=(-?\d+) checksum=(-?\d+|none)"
)
COMPLETE = re.compile(
    r"smp-(?:concurrent|sched): complete cpus=(\d+) pages-before=(\d+) pages-after=(\d+)"
)
CLEANUP_INVENTORY = re.compile(
    r"smp-cleanup: inventory task-slots-before=(\d+) task-slots-after=(\d+) "
    r"wait-records-before=(\d+) wait-records-after=(\d+) "
    r"swap-slots-before=(\d+) swap-slots-after=(\d+) "
    r"swap-pins-before=(\d+) swap-pins-after=(\d+) "
    r"resident-cache-before=(\d+) resident-cache-after=(\d+)"
)
SHOOTDOWN_COMPLETE = re.compile(
    r"smp-range: complete source=([01]) target=([01]) generation=(\d+) pages=2 "
    r"ack=(invlpg|cr3) reads=2"
)
SHOOTDOWN_HELD = re.compile(
    r"smp-range: held source=([01]) target=([01]) generation=(\d+) stale=(\d+) "
    r"first=(0x[0-9a-f]+) second=(0x[0-9a-f]+) probe=(0x[0-9a-f]+)"
)
SHOOTDOWN_REAP = re.compile(
    r"smp-range: reaped source=([01]) target=([01]) generation=(\d+) "
    r"first=(0x[0-9a-f]+) second=(0x[0-9a-f]+)"
)
SHOOTDOWN_RECIPROCAL = re.compile(
    r"smp-range: reciprocal generation-0=(\d+) generation-1=(\d+) ack=invlpg"
)
PROCESS_DISPATCH = re.compile(
    r"smp-concurrent: process dispatch cpu=(?P<cpu>[01]) pid=(?P<pid>\d+) "
    r"seq=(?P<sequence>\d+) root=(?P<root>0x[0-9a-f]+)"
)
PROCESS_STOP = re.compile(
    r"smp-concurrent: process stop cpu=(?P<cpu>[01]) pid=(?P<pid>\d+) "
    r"seq=(?P<sequence>\d+) ticks=(?P<ticks>\d+) vector=(?P<vector>0x[0-9a-f]+)"
    r" local-queries=(?P<queries>\d+)"
)
PROCESS_COMMIT = re.compile(
    r"smp-concurrent: process commit cpu=([01]) pid=(\d+) seq=(\d+) root=(0x[0-9a-f]+)"
)
VMEM_RANGE = (r"cpu=([01]) target=([01]) pid=(\d+) root=(0x[0-9a-f]+) "
              r"address=0x601ff000 pages=2 generation=([1-9]\d*) op=(protect|unmap)")
VMEM_PUBLISHED = re.compile(r"smp-concurrent: vmem shootdown " + VMEM_RANGE)
VMEM_ACKNOWLEDGED = re.compile(r"smp-concurrent: vmem ack " + VMEM_RANGE + r" ack=(invlpg|cr3)")
VMEM_COMPLETED = re.compile(r"smp-concurrent: vmem complete " + VMEM_RANGE + r" retired=(\d+)")
PROCESS_PAGE_FAULT = re.compile(
    r"smp-concurrent: process page-fault cpu=([01]) pid=(\d+) address=(0x[0-9a-f]+) error=(0x[0-9a-f]+)"
)
VMEM_UNMAP = re.compile(
    r"vmem: unmap pid=1 address=0x601ff000 length=0x2000 resident=2 pages-before=(\d+) pages-after=(\d+)"
)
BATCH_DISPATCH = re.compile(
    r"smp: process dispatch cpu=(?P<cpu>[01]) pid=(?P<pid>\d+) "
    r"root=(?P<root>0x[0-9a-f]+) seq=(?P<sequence>\d+)"
)
BATCH_STOP = re.compile(
    r"smp: process stop cpu=(?P<cpu>[01]) pid=(?P<pid>\d+) "
    r"root=(?P<root>0x[0-9a-f]+) seq=(?P<sequence>\d+) "
    r"ticks=(?P<ticks>\d+) preempted=(?:true|false) vector=(?P<vector>0x[0-9a-f]+)"
)


def verify_cleanup_inventory(lines, name="SMP cleanup"):
    cleanup = None
    complete_index = None
    for index, line in enumerate(lines):
        if line.startswith("smp-cleanup: inventory "):
            match = CLEANUP_INVENTORY.fullmatch(line.rstrip("\r\n"))
            if cleanup is not None or match is None:
                raise RuntimeError(f"{name}: expected one cleanup inventory line")
            cleanup = (index, match)
        elif line.startswith(("smp-concurrent: complete ", "smp-sched: complete ")):
            if COMPLETE.fullmatch(line.rstrip("\r\n")):
                if complete_index is not None:
                    raise RuntimeError(f"{name}: expected one scheduler completion line")
                complete_index = index
    if cleanup is None:
        raise RuntimeError(f"{name}: expected one cleanup inventory line")
    cleanup_index, match = cleanup
    if complete_index is None or cleanup_index >= complete_index:
        raise RuntimeError(f"{name}: cleanup inventory did not precede completion")
    fields = (
        "task_slots_before", "task_slots_after", "wait_records_before", "wait_records_after",
        "swap_slots_before", "swap_slots_after", "swap_pins_before", "swap_pins_after",
        "resident_cache_before", "resident_cache_after",
    )
    values = dict(zip(fields, map(int, match.groups()), strict=True))
    for before, after in (
        ("task_slots_before", "task_slots_after"),
        ("wait_records_before", "wait_records_after"),
        ("swap_slots_before", "swap_slots_after"),
        ("swap_pins_before", "swap_pins_after"),
        ("resident_cache_before", "resident_cache_after"),
    ):
        if values[before] < values[after] or values[after] != 0:
            raise RuntimeError(f"{name}: cleanup inventory did not return {before} to zero")
    return values


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    profile = "release" if release else "debug"
    folder = target_dir / "smp-concurrency" / profile
    folder.mkdir(parents=True, exist_ok=True)
    workers = {
        name: fs_test.link_program(linker, folder, name, FIXTURES / "task.asm", (f"TASK_ID={task}",))
        for task, name in enumerate(("left", "right"))
    }
    shootdown = fs_test.link_program(linker, folder, "shootdown-range", FIXTURES / "shootdown.asm")
    init_program = fs_test.link_program(linker, folder, "init", FIXTURES.parent / "smp_scheduler" / "process.asm",
                                   ("CONCURRENT=1",))
    data_drive = folder / "process-data.img"
    disk_page = bytes((index * 13 + (index >> 9) + 5) & 255 for index in range(4096))
    data_drive.write_bytes(bytes(8 * 512) + disk_page + bytes(48 * 512))
    process_programs = {"init": init_program}
    cases = (
        ("concurrent", workers, (1, 2), verify_workers),
        ("concurrent-gate", workers, (2,), verify_workers),
        ("concurrent-migrate", workers, (2,), verify_workers),
        ("concurrent-stress", workers, (1, 2), verify_workers),
        ("concurrent-shootdown", {"shootdown-range": shootdown}, (2,), verify_shootdown),
        ("concurrent-process", process_programs, (1, 2), verify_process),
        ("process", process_programs, (2,), verify_process),
    )
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    results = {}
    for mode, tasks, cpu_counts, validate in cases:
        entries = [
            ("bin", directory, b""),
            ("etc", directory, b""),
            ("etc/smp-scheduler-mode", regular, mode.encode("ascii")),
        ]
        is_process = validate is verify_process
        if is_process:
            entries.append(("etc/swap-in-mode", regular, b"irq-deferred"))
        entries.extend((f"bin/{name}", regular | 0o111, program) for name, program in tasks.items())
        archive = fs_test.write_entries(folder / f"{mode}.cpio", entries)
        boot = folder / f"{mode}.img"
        shutil.copyfile(image(archive), boot)
        digest = sha256(boot.read_bytes()).hexdigest()
        for cpus in cpu_counts:
            name = f"{mode}-{cpus}cpu"
            lines = run_case(boot, folder, name, cpus, qemu_monitor, wait_for,
                             data_drive=data_drive if is_process else None)
            results[name] = {"boot_sha256": digest, **validate(cpus, lines, mode)}
    comparison = compare_processes(results["process-2cpu"], results["concurrent-process-2cpu"],
                                   init_program, data_drive, folder)
    (folder / "process-comparison.json").write_text(json.dumps(comparison, indent=2) + "\n", encoding="utf-8")
    results.update(verify_adverse_io(image, folder, qemu_monitor, wait_for, linker))
    results["concurrent-archive-cache-2cpu"] = smp_archive_file_test.verify(
        image, folder, qemu_monitor, wait_for, linker, run_case=run_case
    )
    results.update(smp_disk_file_test.verify(image, folder, qemu_monitor, wait_for, linker, run_case=run_case))
    results["concurrent-swap-cleanup-2cpu"] = smp_fault_cleanup_test.verify(
        image, folder, qemu_monitor, wait_for, linker, run_case=run_case
    )
    results["concurrent-swap-exec-2cpu"] = smp_fault_exec_test.verify(
        image, folder, qemu_monitor, wait_for, linker, run_case=run_case
    )
    results["concurrent-futex-2cpu"] = verify_futex_case(image, folder, qemu_monitor, wait_for, linker)
    results.update(verify_live_vmem(image, folder, qemu_monitor, wait_for, linker))
    results.update(verify_live_vmem(image, folder, qemu_monitor, wait_for, linker, epoch=True))
    results["concurrent-cow-2cpu"] = verify_cow_rendezvous(image, folder, qemu_monitor, wait_for, linker)
    results["concurrent-cow-epoch-2cpu"] = verify_cow_rendezvous(
        image, folder, qemu_monitor, wait_for, linker, epoch=True
    )
    results["concurrent-stop-wait-timeout-2cpu"] = verify_stop_wait_timeout(
        image, folder, qemu_monitor, wait_for, linker
    )
    (folder / "summary.json").write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print("QEMU SMP concurrency: verified independent progress, TLB shootdown, COW, futex and process I/O")


def run_case(boot, folder, name, cpus, qemu_monitor, wait_for, **options):
    with qemu_monitor(boot, folder / f"{name}.log", folder / f"{name}.stderr.log",
                      cpus=cpus, threaded_tcg=cpus == 2, **options) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if line.startswith(("kernel panic:", "memory: error", "smp-range: error", "smp-sched: error",
                                    "smp-concurrent: error")):
                    raise RuntimeError("\n".join(lines[-120:]))
            return lines if any(COMPLETE.fullmatch(line) for line in lines) else None

        return wait_for(completed, process, f"running {name}")


def complete(cpus, lines, require):
    matches = [match for line in lines if (match := COMPLETE.fullmatch(line))]
    require(len(matches) == 1, "expected one completion")
    processors, before, after = map(int, matches[0].groups())
    require(processors == cpus and before > 0 and after == before, "physical page baseline changed")
    return after


def verify_workers(cpus, lines, mode):
    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{mode} {cpus} vCPU(s): {detail}\n" + "\n".join(lines[-120:]))

    active = {}
    saved = {}
    roots = {}
    last_sequence = {}
    dispatch_cpus = {"left": [], "right": []}
    preemptions = [0] * cpus
    runtime_queries = {"left": 0, "right": 0}
    runtime_ticks = {"left": 0, "right": 0}
    stopped_ticks = {"left": 0, "right": 0}
    exits = {}
    gate = {}
    gate_preemptions = 0
    ap_runtime_query = False
    for line_index, line in enumerate(lines):
        if match := DISPATCH.fullmatch(line):
            cpu, task, sequence, root = match.groups()
            cpu, sequence = int(cpu), int(sequence)
            require(cpu < cpus and cpu not in active and all(owner[0] != task for owner in active.values()),
                    f"duplicate ownership in {line}")
            require(task not in exits and sequence > last_sequence.get(task, 0),
                    f"non-increasing task sequence in {line}")
            require(task not in roots or roots[task] == root, f"task changed its root in {line}")
            roots[task] = root
            last_sequence[task] = sequence
            active[cpu] = (task, sequence)
            history = dispatch_cpus[task]
            if not history or history[-1] != cpu:
                history.append(cpu)
        elif match := STOP.fullmatch(line):
            cpu, task, sequence, reason, ticks = match.groups()
            cpu, sequence, ticks = int(cpu), int(sequence), int(ticks)
            require(active.pop(cpu, None) == (task, sequence), f"stop did not match a running task in {line}")
            require(reason != "fault", f"worker faulted in {line}")
            stopped_ticks[task] += ticks
            if reason == "syscall":
                saved[(cpu, task, sequence)] = stopped_ticks[task]
            else:
                require(ticks > 0, f"preemption without a local tick in {line}")
                preemptions[cpu] += 1
                if cpu == 1 and "enter" in gate and "release" not in gate:
                    gate_preemptions += 1
        elif match := SYSCALL.fullmatch(line):
            cpu, task, sequence, number, result = match.groups()
            cpu, sequence, number, result = map(int, (cpu, sequence, number, result))
            ticks = saved.pop((cpu, task, sequence), None)
            require(ticks is not None, f"syscall did not match a saved frame in {line}")
            if number == 37:
                require(result == ticks and result >= runtime_ticks[task], f"incorrect task runtime in {line}")
                runtime_queries[task] += 1
                runtime_ticks[task] = result
                if cpu == 1 and result >= 4 and "enter" in gate and "release" not in gate:
                    ap_runtime_query = True
        elif match := EXIT.fullmatch(line):
            cpu, task, status, checksum = match.groups()
            require(int(cpu) < cpus and task not in exits and status == "0" and checksum.isdecimal(),
                    f"unexpected exit in {line}")
            exits[task] = int(checksum)
        elif match := re.fullmatch(r"smp-concurrent: gate (enter|release|leave) cpu=([01])", line):
            event, cpu = match.groups()
            require(event not in gate and int(cpu) == (event == "release"), f"unexpected gate event in {line}")
            gate[event] = line_index

    require(not active and not saved, "unmatched dispatch or unfinished syscall")
    require(len(set(roots.values())) == 2, "expected two private page table roots")
    require(exits == {"left": 36_000_000, "right": 36_000_001}, "worker checksums changed")
    require(all(preemptions), "some CPU never delivered a preemption")
    expected = {"left": [0], "right": [cpus - 1]}
    if mode == "concurrent-migrate":
        expected = {"left": [0, 1, 0], "right": [1, 0, 1]}
    require(dispatch_cpus == expected, f"unexpected worker placement or migration {dispatch_cpus}")

    result = {"cpus": cpus, "dispatch_cpus": dispatch_cpus, "preemptions": preemptions,
              "checksums": exits, "free_pages": complete(cpus, lines, require)}
    if mode == "concurrent-gate":
        require(gate.keys() == {"enter", "release", "leave"}
                and gate["enter"] < gate["release"] < gate["leave"], "gate handshake was out of order")
        require(gate_preemptions >= 2 and ap_runtime_query, "AP did not independently preempt and complete a query")
        result["gate"] = {"ap_preemptions": gate_preemptions, "ap_runtime_query": ap_runtime_query}
    else:
        require(not gate, "unexpected gate events in an ungated test")
    if mode == "concurrent-stress":
        require(all(count >= 1000 for count in runtime_queries.values()),
                f"expected at least 1,000 matched runtime queries per task, got {runtime_queries}")
        result["runtime_queries"] = runtime_queries
        result["task_runtime_ticks"] = runtime_ticks
    return result


def verify_shootdown(cpus, lines, mode):
    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{mode}: {detail}\n" + "\n".join(lines[-100:]))

    held = {}
    reaped = set()
    cases = []
    reciprocal = []
    for line in lines:
        if match := SHOOTDOWN_HELD.fullmatch(line):
            source, target, generation, stale, first, second, probe = match.groups()
            key = (source, target, generation)
            require(key not in held and source != target and int(stale) < int(generation)
                    and len({first, second, probe}) == 3, f"stale acknowledgement released a frame in {line}")
            held[key] = {first, second}
        elif match := SHOOTDOWN_REAP.fullmatch(line):
            source, target, generation, first, second = match.groups()
            key = (source, target, generation)
            require(key not in reaped and held.get(key) == {first, second}, f"unexpected reclaimed frames in {line}")
            reaped.add(key)
        elif match := SHOOTDOWN_COMPLETE.fullmatch(line):
            source, target, generation, ack = match.groups()
            require((source, target, generation) in reaped, f"completion preceded frame reclamation in {line}")
            cases.append({"source": int(source), "target": int(target), "generation": int(generation), "ack": ack})
        elif match := SHOOTDOWN_RECIPROCAL.fullmatch(line):
            reciprocal.append(tuple(map(int, match.groups())))
    require(len(held) == len(reaped) == len(cases) == 3 and
            {(run["source"], run["target"], run["ack"]) for run in cases} ==
            {(0, 1, "invlpg"), (1, 0, "invlpg"), (0, 1, "cr3")},
            "expected both active directions and the switched-root path")
    require(reciprocal == [(2, 3)], "both concurrently published requests must advance their target generations")
    return {"cpus": cpus, "shootdowns": cases, "reciprocal_generations": reciprocal[0],
            "free_pages": complete(cpus, lines, require)}


def verify_process(cpus, lines, mode):
    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{mode} {cpus} vCPU(s): {detail}\n" + "\n".join(lines[-120:]))

    def one(pattern):
        matches = [(index, match) for index, line in enumerate(lines) if (match := re.fullmatch(pattern, line))]
        require(len(matches) == 1, f"expected one {pattern}")
        return matches[0]

    batched = mode == "process"
    dispatch_pattern, stop_pattern = (BATCH_DISPATCH, BATCH_STOP) if batched else (PROCESS_DISPATCH, PROCESS_STOP)
    running = {}
    pending_commits = set()
    same_root_overlaps = 0
    roots = {}
    latest = {}
    dispatched = []
    stopped = []
    preemptions = [0] * cpus
    runtime_ticks = [0] * cpus
    local_queries = {1: 0, 2: 0, 3: 0}
    for line_index, line in enumerate(lines):
        if match := dispatch_pattern.fullmatch(line):
            cpu, pid, sequence = map(int, match.group("cpu", "pid", "sequence"))
            root = match["root"]
            require(cpu < cpus and cpu not in running and all(owner[0] != pid for owner in running.values()),
                    f"duplicate ownership in {line}")
            require(sequence > latest.get(pid, 0), f"non-increasing task sequence in {line}")
            require(roots.get(pid, root) == root, f"unexpected root change in {line}")
            roots[pid] = root
            if any(roots[peer_pid] == root for peer_pid, _ in running.values()):
                same_root_overlaps += 1
            latest[pid] = sequence
            running[cpu] = (pid, sequence)
            dispatched.append((line_index, cpu, pid))
        elif match := stop_pattern.fullmatch(line):
            cpu, pid, sequence, ticks = map(int, match.group("cpu", "pid", "sequence", "ticks"))
            vector = match["vector"]
            require(running.pop(cpu, None) == (pid, sequence), f"stop did not match a dispatch in {line}")
            if batched:
                require(match["root"] == roots[pid], f"stop changed its root in {line}")
            else:
                local_queries[pid] += int(match["queries"])
                pending_commits.add((cpu, pid, sequence))
            runtime_ticks[cpu] += ticks
            if vector == "0xf2":
                require(ticks > 0, f"LAPIC preemption without a timer tick in {line}")
                preemptions[cpu] += 1
            stopped.append((line_index, cpu, pid, vector))
        elif match := PROCESS_COMMIT.fullmatch(line):
            cpu, pid, sequence = map(int, match.groups()[:3])
            key = (cpu, pid, sequence)
            root = match[4]
            require(key in pending_commits and roots[pid] == root, f"commit lacks a matching stop in {line}")
            require(all(roots[peer_pid] != root for peer_pid, _ in running.values()),
                    f"trap committed while its root was still running in {line}")
            pending_commits.remove(key)

    require(not running and roots.keys() == {1, 2, 3}, "missing process dispatches or stops")
    require(not pending_commits, "stopped processes did not commit")
    if not batched and cpus == 2:
        require(same_root_overlaps > 0, "shared-root threads never overlapped")
    require(roots[1] == roots[2] and roots[1] != roots[3], "incorrect thread or child address space")
    require(all(preemptions), "some CPU never delivered a user preemption")
    child_cpu = cpus - 1
    if batched:
        require(any(pid == 2 and vector == "0x81" for _, _, pid, vector in stopped),
                "batched child thread did not enter via SYSCALL")
    else:
        require(local_queries[2] > 0, "child thread did not complete a CPU-local runtime query")

    exits = dict((int(match[1]), int(match[2])) for line in lines if
                 (match := re.fullmatch(r"process: exit pid=(\d+) status=(\d+)", line)))
    require(exits == {1: 0, 2: 21, 3: 22}, f"unexpected process exit statuses {exits}")
    reports = [chr(int(match[1], 16)) for line in lines if
               (match := re.fullmatch(r"user: write_byte=(0x[0-9a-f]+)", line))]
    require(reports == list("JRDVC"), f"unexpected user reports {reports}")
    one(r"process: reap parent=1 pid=2 result=21")
    one(r"process: reap parent=1 pid=3 result=22")
    futex, blocked = one(r"futex: block pid=1 object=(\d+) offset=0x4 value=0")
    futex_wake, _ = one(rf"futex: wake pid=2 object={blocked[1]} offset=0x4 limit=1 woken=1")
    require(futex < futex_wake, "futex wait did not precede its matching wake")
    one(r"cow: write pid=[13] address=0x60001000 mode=copy .*")
    one(r"cow: write pid=[13] address=0x60001000 mode=reuse .*")

    file_block, file_wait = one(r"disk-file: block ticket=(\d+) pid=3 joined=false")
    file_loaded, _ = one(rf"disk-file: map ticket={file_wait[1]} pid=3 address=0x60002000 frame=0x[0-9a-f]+")
    swap_block, swap_wait = one(r"swap-in: block ticket=(\d+) pid=3 address=0x60001000 slot=0(?: root-version=\d+)? joined=false")
    swap_unblocked, _ = one(rf"ata-async: release ticket={swap_wait[1]}")
    swap_loaded, _ = one(rf"swap-in: complete ticket={swap_wait[1]} pid=3 address=0x60001000 slot=0 writable=true")
    require(file_block < file_loaded < swap_block < swap_unblocked < swap_loaded,
            "file and swap requests completed out of order")
    resumed = next(((index, cpu) for index, cpu, pid in dispatched if index > swap_block and pid == 3), None)
    require(resumed is not None and resumed[0] > swap_loaded, "swap task resumed before its page was mapped")
    swap_cpus = [cpu for index, cpu, pid, _ in stopped if swap_block < index < swap_unblocked and pid == 1]
    require(swap_cpus and (batched or 0 in swap_cpus), "PID 1 did not progress while swap-in was gated")
    swap_fault_cpu = next((cpu for index, cpu, pid, vector in reversed(stopped)
                           if pid == 3 and index < swap_block and vector == "0xe"), None)
    require(swap_fault_cpu is not None, "missing user page fault before swap-in")
    if not batched:
        staged, _ = one(rf"swap-in: staged ticket={swap_wait[1]}")
        last_transfer, _ = one(rf"ata-async: transfer ticket={swap_wait[1]} lba=39 words=256")
        require(swap_unblocked < last_transfer < staged < swap_loaded,
                "swap frame was not staged between ATA completion and mapping publication")
        blocked, _ = one(rf"smp-concurrent: process block cpu={child_cpu} pid=3 reason=swap-in ticket={swap_wait[1]}")
        woken, _ = one(rf"smp-concurrent: process wake cpu={child_cpu} pid=3 reason=swap-in ticket={swap_wait[1]}")
        require(swap_block < blocked < swap_unblocked and swap_loaded < woken < resumed[0],
                "swap did not block and wake on its target CPU")
        require(resumed[1] == child_cpu and swap_fault_cpu == child_cpu,
                "swap task did not fault and resume on its target CPU")
    cleanup_inventory = verify_cleanup_inventory(lines, f"{mode}-{cpus}")
    io_sectors = {}
    for kind, ticket, start in (("file", file_wait[1], 8), ("swap", swap_wait[1], 32)):
        sectors = [int(match[1]) for line in lines if (match := re.fullmatch(
            rf"ata-async: transfer ticket={ticket} lba=(\d+) words=256", line))]
        require(sectors == list(range(start, start + 8)), f"wrong ATA sector sequence for ticket {ticket}")
        io_sectors[kind] = sectors
    return {
        "cpus": cpus,
        "dispatches": len(dispatched),
        "preemptions": preemptions,
        "runtime_ticks_per_cpu": runtime_ticks,
        "local_queries_by_pid": local_queries,
        "same_root_overlaps": same_root_overlaps,
        "pid1_stops_during_held_swap_per_cpu": [swap_cpus.count(cpu) for cpu in range(cpus)],
        "disk_fault_ticket": int(file_wait[1]),
        "swap_ticket": int(swap_wait[1]),
        "swap_fault_cpu": swap_fault_cpu,
        "swap_wake_cpu": None if batched else child_cpu,
        "swap_resume_cpu": resumed[1],
        "io_sectors": io_sectors,
        "reports": "".join(reports),
        "exit_statuses": exits,
        "free_pages": complete(cpus, lines, require),
        "cleanup_inventory": cleanup_inventory,
    }


def compare_processes(batched, independent, program, data_drive, folder):
    shared = ("cpus", "disk_fault_ticket", "swap_ticket", "io_sectors", "reports", "exit_statuses", "free_pages")
    for field in shared:
        if batched[field] != independent[field]:
            raise RuntimeError(f"R4 and R5 process workload disagreed on {field}")
    return {
        "init_sha256": sha256(program).hexdigest(),
        "data_drive_sha256": sha256(data_drive.read_bytes()).hexdigest(),
        "swap_mode": "irq-deferred",
        "qemu_accelerator": "tcg,thread=multi",
        "shared_results": {field: batched[field] for field in shared},
        "batch_scheduler": {"serial": str(folder / "process-2cpu.log"), **batched},
        "independent_scheduler": {"serial": str(folder / "concurrent-process-2cpu.log"), **independent},
    }


def verify_futex_case(image, folder, qemu_monitor, wait_for, linker):
    name = "concurrent-futex-2cpu"
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    program = fs_test.link_program(linker, folder, name, FIXTURES / "futex.asm", (f"ROUNDS={FUTEX_ROUNDS}",))
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    lines = run_case(boot, folder, name, 2, qemu_monitor, partial(wait_for, timeout=45))

    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{name}: {detail}\n" + "\n".join(lines[-60:]))

    return {
        "boot_sha256": sha256(boot.read_bytes()).hexdigest(),
        "cpus": 2,
        "free_pages": complete(2, lines, require),
        **verify_futex_trace(lines, require),
    }


def verify_futex_trace(lines, require, *, cpus=2, fixed_placement=True):
    result = {}
    if fixed_placement:
        placements = {1: set(), 2: set()}
        for line in lines:
            if match := PROCESS_DISPATCH.fullmatch(line):
                pid = int(match["pid"])
                require(pid in placements, f"unexpected PID in {line}")
                placements[pid].add((int(match["cpu"]), match["root"]))
        require(all(len(history) == 1 for history in placements.values()), f"wrong task placements {placements}")
        (parent_cpu, parent_root), = placements[1]
        (child_cpu, child_root), = placements[2]
        require((parent_cpu, child_cpu) == (0, 1) and parent_root != child_root,
                "expected separate roots on the BSP and AP")
        result["roots_by_cpu"] = [parent_root, child_root]

    events = iter(line for line in lines if line.startswith("futex:") or
                  line.startswith("smp-concurrent: process ") and " reason=futex " in line)

    def take(pattern):
        line = next(events, "<end of futex trace>")
        match = re.fullmatch(pattern, line)
        require(match is not None, f"expected {pattern}, got {line}")
        return match

    object_id = None
    retries = 0
    blocked_by_cpu = [0] * cpus
    for round_number in range(1, FUTEX_ROUNDS + 1):
        waiter, waker = round_number % 2 + 1, 2 - round_number % 2
        object_pattern = r"\d+" if object_id is None else object_id
        object_id = take(rf"futex: wake pid={waker} object=({object_pattern}) offset=0x0 limit=1 woken=0")[1]
        take(rf"futex: mismatch pid={waiter} object={object_id} offset=0x0 "
             rf"expected={round_number - 1} actual={round_number}")
        take(rf"futex: timeout pid={waiter} object={object_id} offset=0x8 deadline=(\d+) tick=\1")
        early_attempt = f"futex: wake pid={waker} object={object_id} offset=0x4 limit=1 woken=0"
        line = next(events, "<end of futex trace>")
        while line == early_attempt:
            retries += 1
            line = next(events, "<end of futex trace>")
        require(line == f"futex: block pid={waiter} object={object_id} offset=0x4 value=0",
                f"round {round_number} did not block as expected: {line}")
        ticket = round_number - 1
        block = take(rf"smp-concurrent: process block cpu=(\d+) pid={waiter} reason=futex ticket={ticket}")
        waiter_cpu = int(block[1])
        require(waiter_cpu < cpus and (not fixed_placement or waiter_cpu == waiter - 1),
                f"waiter ran on an unexpected CPU in round {round_number}")
        take(rf"futex: ready pid={waiter} object={object_id} offset=0x4")
        take(rf"futex: wake pid={waker} object={object_id} offset=0x4 limit=1 woken=1")
        take(rf"smp-concurrent: process wake cpu={waiter_cpu} pid={waiter} reason=futex ticket={ticket}")
        blocked_by_cpu[waiter_cpu] += 1
    require(next(events, None) is None, "extra futex events after the final round")

    exits = [line for line in lines if line.startswith("process: exit ")]
    require(exits == ["process: exit pid=2 status=71", "process: exit pid=1 status=0"], f"unexpected exits {exits}")
    require(lines.count("process: reap parent=1 pid=2 result=71") == 1, "missing child reap")
    return {
        **result,
        "shared_object": int(object_id),
        "rounds": FUTEX_ROUNDS,
        "early_wake_mismatches": FUTEX_ROUNDS,
        "immediate_timeouts": FUTEX_ROUNDS,
        "blocked_wakes_by_cpu": blocked_by_cpu,
        "early_blocked_wake_attempts": retries,
    }


def verify_live_vmem(image, folder, qemu_monitor, wait_for, linker, *, epoch=False):
    results = {}
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    for change, case in enumerate(("tighten", "unmap", "relax")):
        name = f"concurrent-vmem-{case}{'-epoch' if epoch else ''}-2cpu"
        program = fs_test.link_program(linker, folder, name, FIXTURES / "vmem.asm", (f"CHANGE={change}",))
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            ("bin", directory, b""),
            ("bin/init", regular | 0o111, program),
            ("etc", directory, b""),
            ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
            ("etc/live-vmem-test", regular, b""),
            ("etc/smp-stop-wait", regular, b"epoch" if epoch else b"poll"),
        ])
        boot = folder / f"{name}.img"
        shutil.copyfile(image(archive), boot)
        # Preemption can flush the TLB independently of the IPI. Keep those
        # logs and retry the timing window. Incorrect faults fail immediately.
        for attempt in range(1, 7):
            run_name = name if attempt == 1 else f"{name}-attempt-{attempt}"
            lines = run_case(boot, folder, run_name, 2, qemu_monitor, wait_for)
            evidence = verify_live_vmem_trace(lines, case, run_name)
            if evidence["active_target_probe"]:
                results[name] = {"boot_sha256": sha256(boot.read_bytes()).hexdigest(),
                                 "serial": str(folder / f"{run_name}.log"), "attempts": attempt, **evidence}
                break
        else:
            raise RuntimeError(f"{name}: no uninterrupted target probe after six boots\n" + "\n".join(lines[-100:]))
    return results


def verify_live_vmem_trace(lines, case, name):
    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{name}: {detail}\n" + "\n".join(lines[-100:]))

    def events(pattern):
        return [(index, match) for index, line in enumerate(lines) if (match := pattern.fullmatch(line))]

    dispatches = events(PROCESS_DISPATCH)
    placements = {(int(match["cpu"]), int(match["pid"])) for _, match in dispatches}
    roots = {match["root"] for _, match in dispatches}
    require(placements == {(0, 1), (1, 2)} and len(roots) == 1, "unexpected same-root thread placement")
    root = next(iter(roots))
    relaxing = case == "relax"
    source, target = (1, 0) if relaxing else (0, 1)
    expected_reports = {"tighten": "P", "unmap": "MZ", "relax": "W"}[case]
    reports = events(re.compile(r"user: write_byte=0x([0-9a-f]+)"))
    require("".join(chr(int(match[1], 16)) for _, match in reports) == expected_reports,
            "unexpected userspace verification results")
    report_index = reports[0][0]
    require(lines.count("process: exit pid=1 status=0") == 1 and
            lines.count(f"process: reap parent=1 pid=2 result={21 if relaxing else -5}") == 1,
            "unexpected process results")
    free_pages = complete(2, lines, require)

    page_faults = events(PROCESS_PAGE_FAULT)
    target_faults = [(index, match[3], match[4]) for index, match in page_faults
                     if int(match[1]) == target and int(match[2]) == target + 1
                     and match[3] in ("0x601ff000", "0x60200000")]
    if relaxing:
        require([(address, error) for _, address, error in target_faults] ==
                [("0x601ff000", "0x4"), ("0x60200000", "0x4")],
                "expected only the two read faults that first populated the mapping")
        probe_index = report_index
        probe_vector = "0x81"
    else:
        expected_error = "0x7" if case == "tighten" else "0x4"
        require([(address, error) for _, address, error in target_faults] == [("0x60200000", expected_error)],
                "expected a user page fault for the changed mapping")
        probe_index = target_faults[0][0]
        probe_vector = "0xe"
        require(probe_index < report_index, "userspace reported success before the target page fault")
    if case == "unmap":
        remap_faults = [(match[3], match[4]) for index, match in page_faults
                        if report_index < index < reports[1][0] and match.groups()[:2] == ("0", "1")]
        require(remap_faults == [("0x601ff000", "0x4"), ("0x60200000", "0x4")],
                "same-address remap did not fault in two fresh pages")
        unmaps = events(VMEM_UNMAP)
        require(len(unmaps) == 1, "missing two-leaf unmap")
        reclaim_index, reclaim = unmaps[0]
        require(int(reclaim[2]) - int(reclaim[1]) == 4, "allocator did not regain all four retired frames")

    published = events(VMEM_PUBLISHED)
    acknowledged = events(VMEM_ACKNOWLEDGED)
    finished = events(VMEM_COMPLETED)
    require(len(published) == len(acknowledged) == len(finished) <= 1, "unexpected live shootdown count")
    if not published:
        return {"active_target_probe": False}
    issue_index, issue = published[0]
    ack_index, acknowledgement = acknowledged[0]
    finish_index, finish = finished[0]
    cpu, peer, pid, task_root, generation, operation = issue.groups()
    ack = acknowledgement[7]
    retired_frames = int(finish[7])
    expected_op = "unmap" if case == "unmap" else "protect"
    require(issue.groups() == acknowledgement.groups()[:6] == finish.groups()[:6] and
            (int(cpu), int(peer), int(pid), task_root, operation) ==
            (source, target, source + 1, root, expected_op), "shootdown request and acknowledgement disagree")
    require(issue_index < ack_index < finish_index < probe_index, "unexpected shootdown event order")
    # The range crosses a page-table boundary, and each table has one leaf.
    require(retired_frames == (4 if case == "unmap" else 0), "unexpected number of reclaimed frames")
    if case == "unmap":
        require(ack_index < reclaim_index < finish_index, "frame reclamation did not follow acknowledgement")
    if relaxing:
        require(target_faults[-1][0] < issue_index, "live permission grant raced the initial mapping setup")

    stops = [(match["vector"], int(match["queries"])) for index, match in events(PROCESS_STOP)
             if issue_index < index <= probe_index and int(match["cpu"]) == target]
    return {
        "cpus": 2,
        "source": source,
        "target": target,
        "root": root,
        "operation": expected_op,
        "generation": int(generation),
        "ack": ack,
        "retired_frames": retired_frames,
        # Syscall 37 stays in userspace and marks the slice warming the range.
        "active_target_probe": ack == "invlpg" and stops == [(probe_vector, 1)],
        "probe_faults": [] if relaxing else [{"address": target_faults[0][1], "error": target_faults[0][2]}],
        "reports": expected_reports,
        "free_pages": free_pages,
    }


def verify_cow_rendezvous(image, folder, qemu_monitor, wait_for, linker, *, epoch=False):
    name = f"concurrent-cow{'-epoch' if epoch else ''}-2cpu"
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    program = fs_test.link_program(linker, folder, name, FIXTURES / "cow.asm")
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/cow-rendezvous-test", regular, b""),
        ("etc/smp-stop-wait", regular, b"epoch" if epoch else b"poll"),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for)

    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{name}: {detail}\n" + "\n".join(lines[-100:]))

    def events(pattern):
        return [(index, match) for index, line in enumerate(lines) if (match := pattern.fullmatch(line))]

    dispatches = {(match["cpu"], match["pid"], match["sequence"]): match["root"]
                  for _, match in events(PROCESS_DISPATCH)}
    writers = {(cpu, pid, root) for (cpu, pid, _), root in dispatches.items() if pid != "2"}
    require(len(writers) == 2 and {(cpu, pid) for cpu, pid, _ in writers} == {("0", "1"), ("1", "3")}
            and len({root for _, _, root in writers}) == 1, "unexpected writer placement or address space")
    root = next(iter(writers))[2]
    observers = {(cpu, observer_root) for (cpu, pid, _), observer_root in dispatches.items() if pid == "2"}
    require(len(observers) == 1, "unexpected observer placement")
    observer_cpu, observer_root = next(iter(observers))
    require(observer_cpu == "1" and observer_root != root, "observer did not use an independent address space")
    require(all(match["vector"] != "0xf2" for _, match in events(PROCESS_STOP)),
            "a local timer preempted the rendezvous")

    faults = [(index, match) for index, match in events(PROCESS_PAGE_FAULT)
              if int(match[3], 16) // 4096 == 0x60001]
    require(len(faults) == 3 and faults[0][1].groups() == ("0", "1", "0x60001000", "0x6"),
            "expected one demand-zero fault and two COW faults on the target page")
    require({fault.groups() for _, fault in faults[1:]} ==
            {("0", "1", "0x60001000", "0x7"), ("1", "3", "0x60001001", "0x7")},
            "both writers must fault at their own store")
    fault_dispatches = set()
    for index, fault in faults[1:]:
        stop = PROCESS_STOP.fullmatch(lines[index - 1])
        require(stop and stop["vector"] == "0xe" and (stop["cpu"], stop["pid"]) == (fault[1], fault[2]),
                "COW fault did not match the stopped slice")
        owner = (stop["cpu"], stop["pid"], stop["sequence"])
        require(dispatches.get(owner) == root, "COW fault was outside the shared address space")
        fault_dispatches.add((*owner, root))
    commits = [(index, match) for index, match in events(PROCESS_COMMIT) if match.groups() in fault_dispatches]
    copies = events(re.compile(r"cow: write pid=(\d+) address=0x60001000 mode=(\w+) "
                               r"pages-before=(\d+) pages-after=(\d+)"))
    require(len(copies) == 1 and len(commits) == 2, "expected one COW copy and one commit per fault")
    copy_index, copy = copies[0]
    require(faults[-1][0] < commits[0][0] < copy_index < commits[1][0],
            "both COW faults must be pending before the first commit and copy")
    require(copy[1] == commits[0][1][2] and copy[2] == "copy" and int(copy[3]) - int(copy[4]) == 1,
            "the first writer did not install exactly one new frame")
    prepared = events(re.compile(
        r"smp-cow: prepare seq=(\d+) cpu=(\d+) pid=(\d+) root=(0x[0-9a-f]+) "
        r"incarnation=(\d+) version=(\d+) address=0x60001000"
    ))
    copied = events(re.compile(
        r"smp-cow: copied seq=(\d+) cpu=(\d+) pid=(\d+) root=(0x[0-9a-f]+) address=0x60001000"
    ))
    published = events(re.compile(
        r"smp-cow: (publish|cancel) seq=(\d+) cpu=(\d+) pid=(\d+) root=(0x[0-9a-f]+) "
        r"address=0x60001000 version=(\d+)"
    ))
    require(len(prepared) == len(copied) == len(published) == 1, "expected one three-phase COW request")
    prepare_index, preparation = prepared[0]
    copied_index, copied_event = copied[0]
    publish_index, publication = published[0]
    first_cpu, first_pid, first_sequence, first_root = commits[0][1].groups()
    request = (first_sequence, first_cpu, first_pid, first_root)
    require(preparation.groups()[:4] == copied_event.groups() == publication.groups()[1:5] == request,
            "COW phase identity differs from the faulting slice")
    require(publication[1] == "publish" and int(preparation[5]) > 0
            and int(publication[6]) == int(preparation[6]) + 1,
            "COW publication did not advance the prepared root version")
    require(faults[-1][0] < prepare_index < copied_index < commits[0][0]
            < copy_index < publish_index < commits[1][0], "COW request stages were out of order")
    merges = events(re.compile(
        r"smp-cow: merge pid=(\d+) root=(0x[0-9a-f]+) version=(\d+) "
        r"address=0x60001000 error=0x7 reason=cow-merged"
    ))
    require(len(merges) == 1, "the second COW fault did not record a merge")
    merge_index, merge = merges[0]
    merge_pid, merge_root, merge_version = merge.groups()
    require(merge_index > copy_index and merge_pid == commits[1][1][2]
            and merge_root == root and merge_version == publication[6],
            "COW merge metadata did not identify the waiting writer and shared root")
    reports = events(re.compile(r"user: write_byte=0x([0-9a-f]+)"))
    exits = events(re.compile(r"process: exit pid=(\d+) status=(-?\d+)"))
    require([int(match[1], 16) for _, match in reports] == [ord("O"), ord("C")] and
            [match.groups() for _, match in exits] == [("3", "42"), ("2", "41"), ("1", "0")],
            "guest did not verify both writes and the observer's original bytes")
    return {
        "boot_sha256": sha256(boot.read_bytes()).hexdigest(),
        "serial": str(folder / f"{name}.log"),
        "cpus": 2,
        "writer_root": root,
        "observer_root": observer_root,
        "fault_order": [{"cpu": int(fault[1]), "pid": int(fault[2]), "address": fault[3], "error": fault[4]}
                        for _, fault in faults[1:]],
        "first_commit_pid": int(copy[1]),
        "copies": len(copies),
        "cow_merges": len(merges),
        "cow_version": int(publication[6]),
        "reports": "OC",
        "free_pages": complete(2, lines, require),
    }


def verify_stop_wait_timeout(image, folder, qemu_monitor, wait_for, linker):
    name = "concurrent-stop-wait-timeout-2cpu"
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    program = fs_test.link_program(linker, folder, name, FIXTURES / "stop_wait.asm")
    archive = fs_test.write_entries(folder / f"{name}.cpio", [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
        ("etc/cow-rendezvous-test", regular, b""),
        ("etc/smp-stop-wait", regular, b"epoch"),
    ])
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    serial = folder / f"{name}.log"
    error = "smp-concurrent: error address space did not quiesce for trap completion"
    with qemu_monitor(boot, serial, folder / f"{name}.stderr.log", cpus=2, threaded_tcg=True) as (_, process, logs):
        def completed():
            lines = logs().splitlines()
            if any(line.startswith(("memory: error", "kernel panic:", "smp-concurrent: complete")) for line in lines):
                raise RuntimeError(f"{name}: unexpected guest outcome\n" + "\n".join(lines[-40:]))
            return lines if error in lines else None

        lines = wait_for(completed, process, f"running {name}")

    stops = {(match["cpu"], match["pid"], match["sequence"]): match["vector"]
             for line in lines if (match := PROCESS_STOP.fullmatch(line))}
    dispatches = [(match["cpu"], match["pid"], match["sequence"], match["root"])
                  for line in lines if (match := PROCESS_DISPATCH.fullmatch(line))]
    bsp = [item for item in dispatches if item[:2] == ("0", "1")][-1]
    workers = [item for item in dispatches if item[:2] == ("1", "2")]
    commits = {match.groups() for line in lines if (match := PROCESS_COMMIT.fullmatch(line))}
    if (len(workers) != 1 or workers[0][3] != bsp[3] or workers[0][:3] in stops
            or stops.get(bsp[:3]) != "0x81" or bsp in commits
            or any(line.startswith(("process: exit", "vmem: unmap")) for line in lines)):
        raise RuntimeError(f"{name}: timeout did not preserve the active root and pending trap\n" + "\n".join(lines))
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(serial),
            "cpus": 2, "root": bsp[3], "outcome": "expected-stop-timeout"}


def verify_adverse_io(image, folder, qemu_monitor, wait_for, linker):
    results = {}
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    for case, fixture, defines, mode, memory in (
        ("read-retry", "schedule", ("FAULT_DURING_IO=1",), b"irq-deferred", 4),
        ("permanent-read-error", "schedule", ("PERMANENT_ERROR=1",), b"irq-deferred", 4),
        ("timeout", "schedule", ("HOLD_GATE=1",), b"irq-deferred", 4),
        ("readonly", "schedule", ("CHECK_READONLY=1",), b"irq", 4),
        ("mprotect", "threads", ("CHANGE=1", "CONCURRENT=1"), b"irq-deferred", 4),
        ("remap", "threads", ("CHANGE=2", "CONCURRENT=1"), b"irq-deferred", 4),
        ("pressure-reclaim", "pressure", ("RESERVED_FRAMES=2",), b"irq", 3),
    ):
        name = f"concurrent-{case}-2cpu"
        program = fs_test.link_program(linker, folder, name, swap_test.FIXTURES / f"swap_in_{fixture}.asm", defines)
        entries = [
            ("bin", directory, b""),
            ("bin/init", regular | 0o111, program),
            ("etc", directory, b""),
            ("etc/smp-scheduler-mode", regular, b"concurrent-process"),
            ("etc/swap-in-mode", regular, mode),
        ]
        if fixture == "pressure":
            entries.append(("etc/clean-page", regular, bytes([0x79]) * 4096))
        if fixture == "threads" or case == "read-retry":
            entries.append(("etc/observe-disk-gate", regular, b""))
        archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
        disk = folder / f"{name}-data.img"
        disk.write_bytes(bytes(64 * 512))
        drive = {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}}
        if case in ("read-retry", "permanent-read-error"):
            config = folder / f"{name}.conf"
            once = 'once = "on"\n' if case == "read-retry" else ""
            config.write_text(
                '[inject-error]\nevent = "read_aio"\nerrno = "5"\n'
                f'sector = "35"\nimmediately = "on"\n{once}state = "2"\n\n'
                '[set-state]\nevent = "flush_to_disk"\nnew_state = "2"\n', encoding="ascii"
            )
            drive = {"driver": "blkdebug", "config": str(config), "image": drive}
        boot = folder / f"{name}.img"
        shutil.copyfile(image(archive), boot)
        lines = run_case(boot, folder, name, 2, qemu_monitor, wait_for, memory_mib=memory,
                         data_drive=drive, persistent_data=True)
        trace = swap_test.Trace(case, "\n".join(lines))
        trace.one(r"process: exit pid=1 status=0")
        free_pages = complete(2, lines, trace.require)
        if fixture == "pressure":
            summary = swap_test.verify_pressure(trace, direct_reclaim=case == "pressure-reclaim")
        elif case == "readonly":
            summary = swap_test.verify_readonly_swap(trace, concurrent=True)
        elif case == "mprotect":
            summary = verify_protected_swap_in(trace)
        elif case == "remap":
            summary = swap_test.verify_threads(trace)
            trace.ordered(
                r"ata-async: issue ticket=1 lba=32 mode=deferred",
                r"swap: discard slot=0",
                r"ata-async: release ticket=1",
            )
            discard = trace.one(r"swap: discard slot=0")
            irqs = trace.events(r"ata-async: irq ticket=1 status=0x[0-9a-f]+")
            trace.require(sum(irq.start() < discard.start() for irq in irqs) == 1,
                          "expected the first sector IRQ before the remapper was released")
            summary["remap_after_ata_irq"] = True
        else:
            summary = verify_read_error(trace, case)
        expected_page = swap_test.expected_disk_page(fixture)
        expected_disk = bytes(32 * 512) + expected_page + bytes(24 * 512)
        trace.require(disk.read_bytes() == expected_disk, "swap-out wrote unexpected sector contents")
        trace.one(r"swap: out address=0x[0-9a-f]+ slot=0 .*")
        trace.one(r"swap: (?:in address=0x[0-9a-f]+ slot=0 writable=(?:true|false)|discard slot=0)")
        results[name] = {"boot_sha256": sha256(boot.read_bytes()).hexdigest(),
                         "free_pages": free_pages, "occupied_swap_slots_after": 0, **summary}
    return results


def verify_protected_swap_in(trace):
    address = swap_test.ADDRESS
    old = r"swap-in: request id=1 root-version=(\d+) incarnation=(\d+) joined=false"
    new = r"swap-in: request id=2 root-version=(\d+) incarnation=(\d+) joined=false"
    old_version, incarnation = map(int, trace.one(old).groups())
    new_version, new_incarnation = map(int, trace.one(new).groups())
    trace.require(incarnation > 0 and new_incarnation == incarnation and new_version == old_version + 1,
                  "replacement ticket did not use the next version of the same address space")

    protect = rf"vmem: protect root=(0x[0-9a-f]+) address={address} length=0x1000 prot=1"
    changed = trace.one(protect)
    root = changed[1]
    publish_version = (rf"(?:smp-transaction: local-update root={root} version={new_version} op=protect"
                       rf"|smp-transaction: publish root={root} id=\d+ version={new_version} targets=0x1 generation=\d+)")
    release = r"ata-async: release ticket=2"
    installed = rf"swap: in address={address} slot=0 writable=false"
    completed = rf"swap-in: complete ticket=2 pid=2 address={address} slot=0 writable=false"
    trace.ordered(
        rf"swap-in: block ticket=1 pid=2 address={address} slot=0 root-version={old_version} joined=false",
        old,
        r"ata-async: issue ticket=1 lba=32 mode=deferred",
        protect,
        publish_version,
        r"user: write_byte=0x50",
        r"ata-async: release ticket=1",
        r"ata-async: transfer ticket=1 lba=39 words=256",
        rf"swap-in: cancel ticket=1 address={address} slot=0 reason=root-version",
        rf"swap-in: stale ticket=1 pid=2 address={address} slot=0",
        rf"swap-in: block ticket=2 pid=2 address={address} slot=0 root-version={new_version} joined=false",
        new,
        r"ata-async: issue ticket=2 lba=32 mode=deferred",
        release,
        r"ata-async: transfer ticket=2 lba=39 words=256",
        installed,
        completed,
        r"user: write_byte=0x44",
        rf"smp-concurrent: process page-fault cpu=1 pid=2 address={address} error=0x7",
        r"process: fault pid=2 vector=14",
        r"process: reap parent=1 pid=2 result=-5",
    )
    for ticket, boundary in ((1, changed), (2, trace.one(release))):
        irqs = trace.events(rf"ata-async: irq ticket={ticket} status=0x[0-9a-f]+")
        trace.require(sum(irq.start() < boundary.start() for irq in irqs) == 1,
                      f"expected exactly one gated IRQ before advancing ticket {ticket}")
        first_transfer = trace.one(rf"ata-async: transfer ticket={ticket} lba=32 words=256")
        released = trace.one(rf"ata-async: release ticket={ticket}")
        trace.require(released.start() < first_transfer.start(), f"ticket {ticket} transferred before gate release")
        trace.sectors(ticket, swap_test.SWAP_SECTORS)
    completions = trace.events(r"swap-in: complete ticket=(\d+) pid=(\d+) .* writable=(\w+)")
    trace.require(all(event[1] == "2" and event[2] in ("2", "3") and event[3] == "false"
                      for event in completions), "an obsolete ticket published a page")
    trace.one(r"process: reap parent=1 pid=3 result=22")
    trace.one(r"user: write_byte=0x54")
    return {"request_tickets": [1, 2], "cancelled_ticket": 1, "installed_ticket": 2,
            "root_incarnation": incarnation, "old_root_version": old_version,
            "protected_root_version": new_version, "write_fault_error": 7}


def verify_read_error(trace, case):
    address = swap_test.ADDRESS
    permanent = case == "permanent-read-error"
    timeout = case == "timeout"
    interrupted = [r"ata-async: timeout ticket=1", r"ata-async: reset ticket=1 status=0x[0-9a-f]+"] if timeout else [
        r"ata-async: release ticket=1"
    ]
    trace.ordered(
        rf"swap-in: block ticket=1 pid=2 address={address} slot=0(?: root-version=\d+)? joined=false",
        r"smp-concurrent: process block cpu=1 pid=2 reason=swap-in ticket=1",
        *interrupted,
        rf"swap-in: retry ticket=1 next=2 address={address} slot=0 result=-5",
    )
    errors = trace.values(r"ata: error lba=(\d+) status=0x[0-9a-f]+ error=0x[0-9a-f]+")
    if case == "read-retry":
        # The independent-root worker waits for the first IRQ before taking a
        # demand-zero fault. Its store completes while the device gate is held.
        roots = {match["pid"]: match["root"] for line in trace.report.splitlines()
                 if (match := PROCESS_DISPATCH.fullmatch(line))}
        trace.require(roots.get("2") is not None and roots.get("3") is not None
                      and roots["2"] != roots["3"], "worker and reader shared a root")
        first_irq = trace.events(r"ata-async: irq ticket=1 status=0x[0-9a-f]+")
        fault = trace.one(r"smp-concurrent: process page-fault cpu=1 pid=3 address=0x60008000 error=0x6")
        allocation = trace.one(r"vmem: commit pid=3 address=0x60008000 error=0x6 pages-before=\d+ pages-after=\d+")
        resumed = trace.one(r"user: write_byte=0x42")
        release = trace.one(r"ata-async: release ticket=1")
        trace.require(first_irq and first_irq[0].start() < fault.start() < allocation.start()
                      < resumed.start() < release.start(), "missing independent-root allocation while I/O was held")
    expected_errors = {"read-retry": ["35"], "permanent-read-error": ["35", "35"]}
    trace.require(errors == expected_errors.get(case, []), "wrong ATA read errors")
    trace.sectors(1, [] if timeout else [32, 33, 34])
    if permanent:
        trace.sectors(2, [32, 33, 34])
        trace.ordered(
            rf"swap-in: failed ticket=2 pid=2 address={address} slot=0 result=-5",
            r"process: fault pid=2 vector=14",
            r"swap: discard slot=0",
            r"process: reap parent=1 pid=2 result=-5",
        )
        trace.require(not trace.events(r"swap-in: complete .*") and not trace.events(r"user: write_byte=0x44"),
                      "failed request published page contents")
    else:
        trace.sectors(2, swap_test.SWAP_SECTORS)
        trace.ordered(
            rf"swap-in: complete ticket=2 pid=2 address={address} slot=0 writable=true",
            r"smp-concurrent: process wake cpu=1 pid=2 reason=swap-in ticket=2",
            r"user: write_byte=0x44",
            r"process: reap parent=1 pid=2 result=0",
        )
    return {"read_error_lbas": list(map(int, errors)), "request_tickets": [1, 2], "timed_out": timeout,
            "fault_cpu": 1, "wake_cpu": None if permanent else 1, "permanent_error": permanent,
            "independent_root_fault_while_gated": case == "read-retry"}
