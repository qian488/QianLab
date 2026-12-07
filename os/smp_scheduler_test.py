"""Verify dual-core user task ownership, preemption and migration in QEMU."""

from pathlib import Path
from hashlib import sha256
import json
import re
import shutil
import stat

import fs_test


FIXTURE_DIR = Path(__file__).resolve().parent / "tests" / "smp_scheduler"
DISPATCH = re.compile(r"smp-sched: dispatch task=(left|right) cpu=(\d+) seq=(\d+) root=(0x[0-9a-f]+)")
STOP = re.compile(r"smp-sched: stop task=(left|right) cpu=(\d+) seq=(\d+) "
                  r"reason=(preempted|trap) rip=(0x[0-9a-f]+) stack=(0x[0-9a-f]+) "
                  r"cs=(0x[0-9a-f]+) ticks=(\d+)")
COMPLETE = re.compile(r"smp-sched: complete cpus=(\d+) pages-before=(\d+) pages-after=(\d+)")
TASK_EXIT = re.compile(r"smp-sched: exit task=(left|right) checksum=(\d+)")


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, qmp_command):
    profile = "release" if release else "debug"
    folder = target_dir / "smp-scheduler" / profile
    folder.mkdir(parents=True, exist_ok=True)
    executables = {}
    for task_id, name in enumerate(("left", "right")):
        executables[name] = fs_test.link_program(linker, folder, name, FIXTURE_DIR / "task.asm",
                                               (f"TASK_ID={task_id}",))
    for name in ("init", "shootdown"):
        fixture = "process" if name == "init" else name
        executables[name] = fs_test.link_program(linker, folder, name, FIXTURE_DIR / f"{fixture}.asm")

    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    results = {}
    for mode, tasks, cpu_counts in (
        ("pinned", ("left", "right"), (1, 2)),
        ("migrate", ("left", "right"), (2,)),
        ("shootdown", ("shootdown",), (2,)),
        ("shootdown-delayed", ("shootdown",), (2,)),
        ("shootdown-timeout", ("shootdown",), (2,)),
        ("process", ("init",), (2,)),
    ):
        entries = [("bin", directory, b""), ("etc", directory, b""),
                   ("etc/smp-scheduler-mode", regular, mode.encode("ascii"))]
        if mode == "process":
            entries.append(("etc/swap-in-mode", regular, b"irq"))
        entries.extend((f"bin/{task}", regular | 0o111, executables[task]) for task in tasks)
        archive = fs_test.write_entries(folder / f"{mode}.cpio", entries)
        boot = folder / f"{mode}.img"
        shutil.copyfile(image(archive), boot)
        digest = sha256(boot.read_bytes()).hexdigest()
        data_drive = None
        if mode == "process":
            data_drive = folder / "process-data.img"
            disk_page = bytes((index * 13 + (index >> 9) + 5) & 255 for index in range(4096))
            data_drive.write_bytes(bytes(8 * 512) + disk_page + bytes(48 * 512))
        for cpus in cpu_counts:
            name = f"{mode}-{cpus}cpu"
            with qemu_monitor(boot, folder / f"{name}.log", folder / f"{name}.stderr.log",
                              cpus=cpus, data_drive=data_drive) as (qmp, process, logs):
                def checked():
                    lines = logs().split("\n")[:-1]
                    for line in lines:
                        if line.startswith(("kernel panic:", "memory: error", "smp-sched: error")):
                            raise RuntimeError(line)
                    return lines

                if mode == "shootdown-delayed":
                    wait_for(lambda: any("smp-sched: shootdown held " in line for line in checked()),
                             process, "waiting for allocation while the shootdown is held")
                    qmp_command(qmp, "input-send-event", {"events": [
                        {"type": "key", "data": {"key": {"type": "qcode", "data": "a"}, "down": down}}
                        for down in (True, False)
                    ]})

                def completed():
                    lines = checked()
                    return lines if any(COMPLETE.fullmatch(line) for line in lines) else None

                lines = wait_for(completed, process, f"running {name} SMP scheduler")
            if mode.startswith("shootdown"):
                result = verify_shootdown(cpus, lines, mode)
            elif mode == "process":
                result = verify_process(cpus, lines)
            else:
                result = verify_trace(cpus, lines, mode)
            results[name] = {"boot_sha256": digest, **result}
    (folder / "summary.json").write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print("QEMU SMP scheduler: user rendezvous, local preemption, migration and shootdown verified")


def verify_trace(cpus, lines, mode):
    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{cpus} vCPU(s): {detail}\n" + "\n".join(lines[-120:]))

    completions = [match for line in lines if (match := COMPLETE.fullmatch(line))]
    require(len(completions) == 1, "expected one completion record")
    processors, before, after = map(int, completions[0].groups())
    require(processors == cpus and before > 0 and before == after, "physical page count changed")

    running = {}
    owners = {}
    roots = {}
    stacks = {cpu: set() for cpu in range(cpus)}
    dispatch_history = {"left": [], "right": []}
    preemptions = {"left": 0, "right": 0}
    cpu_ticks = [0] * cpus
    timer_cpus = set()
    exits = {}
    sequences = set()
    last_seq = {}
    active_overlap = False
    for line in lines:
        if match := DISPATCH.fullmatch(line):
            name, cpu_id, seq, root = match.groups()
            cpu = int(cpu_id)
            require(cpu in stacks and cpu not in owners and name not in running,
                    f"concurrent ownership in {line}")
            sequence = int(seq)
            require(sequence not in sequences and sequence > last_seq.get(name, 0)
                    and name not in exits, f"stale dispatch in {line}")
            sequences.add(sequence)
            last_seq[name] = sequence
            require(name not in roots or roots[name] == root, f"address space changed in {line}")
            roots[name] = root
            running[name] = (cpu, seq)
            owners[cpu] = name
            dispatch_history[name].append(cpu)
            active_overlap |= len(running) == 2
        elif match := STOP.fullmatch(line):
            name, cpu_id, seq, reason, rip, stack, cs, ticks = match.groups()
            cpu = int(cpu_id)
            require(running.get(name) == (cpu, seq), f"stop did not match a dispatch in {line}")
            require(cs == "0x23" and 0x40005000 <= int(rip, 16) < 0x40006000,
                    f"stop did not save a user frame in {line}")
            running.pop(name)
            owners.pop(cpu)
            stacks[cpu].add(stack)
            cpu_ticks[cpu] += int(ticks)
            if reason == "preempted":
                require(int(ticks) > 0, f"preemption had no timer ticks in {line}")
                preemptions[name] += 1
                timer_cpus.add(cpu)
        elif match := TASK_EXIT.fullmatch(line):
            name, checksum = match.groups()
            require(name not in running and name not in exits, f"unexpected task exit in {line}")
            exits[name] = int(checksum)
    require(not running and len(set(roots.values())) == 2, "missing private roots or unfinished task")
    require(all(preemptions.values()), "a CPU-only task never reached timer preemption")
    require(timer_cpus == set(range(cpus)), "not all cores delivered user preemptions")
    require(exits == {"left": 36_000_000, "right": 36_000_001}, "unexpected task checksums")
    if cpus == 2:
        require(active_overlap, "dual-core tasks never held both CPUs together")
        require(stacks[0] and stacks[1] and stacks[0].isdisjoint(stacks[1]), "entry stacks overlapped")
    if mode == "pinned":
        expected = {"left": [0], "right": [cpus - 1]}
        require({name: collapse_cpus(history) for name, history in dispatch_history.items()} == expected,
                "pinned task changed CPUs")
    if mode == "migrate":
        require(any(history[i:i + 3] == [0, 1, 0]
                    for history in (collapse_cpus(history) for history in dispatch_history.values())
                    for i in range(len(history) - 2)), "no complete BSP to AP to BSP migration")

    reports = [chr(int(match[1], 16)) for line in lines
               if (match := re.fullmatch(r"user: write_byte=(0x[0-9a-f]+)", line))]
    require(sorted(reports) == ["A", "B", "C", "D"], "missing rendezvous report")
    if cpus == 2:
        require(max(reports.index("A"), reports.index("B")) < min(reports.index("C"), reports.index("D")),
                "a task passed the rendezvous before its peer arrived")
    return {"mode": mode, "cpus": cpus, "preemptions": preemptions,
            "cpu_ticks": cpu_ticks, "checksums": exits,
            "dispatch_cpus": {name: collapse_cpus(history) for name, history in dispatch_history.items()},
            "barrier_reports": reports, "free_pages": after}


def collapse_cpus(history):
    return [cpu for index, cpu in enumerate(history) if index == 0 or history[index - 1] != cpu]

def verify_shootdown(cpus, lines, mode):
    def one(pattern):
        found = [(index, match) for index, line in enumerate(lines)
                 if (match := re.fullmatch(pattern, line))]
        if len(found) != 1:
            raise RuntimeError(f"{mode}: expected one event matching {pattern}\n" + "\n".join(lines))
        return found[0]

    warm, observed = one(r"smp-sched: shootdown warm cpu=1 root=(0x[0-9a-f]+) "
                         r"va=0x60001000 frame=(0x[0-9a-f]+)")
    root, frame = observed.groups()
    peer_report, _ = one(r"user: write_byte=0x4c")
    peer, _ = one(rf"smp-sched: shootdown peer cpu=0 root={root}")
    revoked, request = one(rf"smp-sched: shootdown revoke root={root} va=0x60001000 "
                           rf"frame={frame} seq=(\d+)")
    sequence = request[1]
    ack, _ = one(rf"smp-sched: shootdown ack cpu=1 seq={sequence} root={root}")
    reclaimed, _ = one(rf"smp-sched: shootdown reclaimed seq={sequence} frame={frame}")
    fault, dispatch = one(rf"smp-sched: shootdown fault cpu=1 seq=(\d+) root={root} "
                          r"vector=14 cr2=0x60001000 error=0x4")
    survivor, _ = one(r"user: write_byte=0x53")
    done, result = one(COMPLETE)
    processors, before, after = map(int, result.groups())
    if not warm < peer_report < peer < revoked < ack < reclaimed < fault < survivor < done:
        raise RuntimeError(f"{mode}: shootdown events are out of order")
    if processors != cpus or before <= 0 or before != after:
        raise RuntimeError(f"{mode}: shootdown leaked physical pages")
    if mode == "shootdown-delayed":
        held, proof = one(rf"smp-sched: shootdown held seq={sequence} frame={frame} "
                          r"allocated=(0x[0-9a-f]+)")
        if not revoked < held < ack or proof[1] == frame:
            raise RuntimeError("a physical frame was reusable before the AP invalidated it")
    if mode == "shootdown-timeout":
        stop_timeout, retained = one(
            rf"smp-sched: stop timeout cpu=1 seq={dispatch[1]} root={root} frame={frame} "
            r"allocated=(0x[0-9a-f]+)"
        )
        if not peer < stop_timeout < revoked or retained[1] in (root, frame):
            raise RuntimeError("a stop timeout released a root still in use by the AP")
        timed_out, proof = one(
            rf"smp-sched: shootdown timeout seq={sequence} stale=(\d+) frame={frame} "
            r"allocated=(0x[0-9a-f]+)"
        )
        if not revoked < timed_out < ack or int(proof[1]) != int(sequence) - 1 or proof[2] == frame:
            raise RuntimeError("a stale acknowledgement or timeout released the frame")
    return {"mode": mode, "cpus": cpus, "dispatch_sequence": int(dispatch[1]),
            "shootdown_sequence": int(sequence),
            "shared_user_root": root, "reclaimed_frame": frame, "free_pages": after}


PROCESS_DISPATCH = re.compile(r"smp: process dispatch cpu=([01]) pid=(\d+) root=(0x[0-9a-f]+) seq=(\d+)")
PROCESS_STOP = re.compile(r"smp: process stop cpu=([01]) pid=(\d+) root=(0x[0-9a-f]+) seq=(\d+) "
                          r"ticks=(\d+) preempted=(true|false) vector=(0x[0-9a-f]+)")


def verify_process(cpus, lines):
    def require(condition, reason):
        if not condition:
            raise RuntimeError(f"process mode: {reason}\n" + "\n".join(lines[-100:]))

    def one(pattern):
        matches = [match for line in lines if (match := re.fullmatch(pattern, line))]
        require(len(matches) == 1, f"expected one {pattern}")
        return matches[0]

    active = {}
    overlap = set()
    roots = {}
    migrations = {}
    latest_cpu = {}
    preemptions = [0, 0]
    cpu_ticks = [0, 0]
    syscall_instructions = []
    stops = []
    for line_index, line in enumerate(lines):
        if match := PROCESS_DISPATCH.fullmatch(line):
            cpu, pid, root, seq = match.groups()
            require(cpu not in active and all(value[0] != pid for value in active.values()),
                    f"duplicate ownership {line}")
            require(pid not in roots or roots[pid] == root, f"address space changed {line}")
            roots[pid] = root
            active[cpu] = (pid, root, seq)
            if len(active) == 2:
                overlap.add(tuple(sorted(value[0] for value in active.values())))
            if pid in latest_cpu:
                migrations[pid] = migrations.get(pid, 0) + (cpu != latest_cpu[pid])
            latest_cpu[pid] = cpu
        if match := PROCESS_STOP.fullmatch(line):
            cpu, pid, root, seq, ticks, preempted, vector = match.groups()
            require(active.pop(cpu, None) == (pid, root, seq), f"unmatched stop {line}")
            stops.append((line_index, match))
            cpu_ticks[int(cpu)] += int(ticks)
            if preempted == "true":
                require(int(ticks) > 0, f"zero-tick preemption {line}")
                preemptions[int(cpu)] += 1
            if vector == "0x81":
                require(pid == "1" and preempted == "false", f"unexpected SYSCALL frame {line}")
                syscall_instructions.append({"cpu": int(cpu), "pid": int(pid), "sequence": int(seq)})
    require(not active and set(roots) == {"1", "2", "3"}, "incomplete dispatches")
    require({("1", "2"), ("1", "3")} <= overlap, "missing concurrent thread or process pair")
    require(roots["1"] == roots["2"] and roots["1"] != roots["3"], "wrong shared/private roots")
    require(all(preemptions) and any(migrations.values()), "required preemption or migration did not occur")
    require(len(syscall_instructions) == 2 and any(entry["cpu"] == 1 for entry in syscall_instructions),
            "expected the two mapping SYSCALLs with at least one on the AP")

    one(r"process: reap parent=1 pid=2 result=21")
    one(r"process: reap parent=1 pid=3 result=22")
    block = one(r"futex: block pid=1 object=(\d+) offset=0x4 value=0")
    ready = one(rf"futex: ready pid=1 object={block[1]} offset=0x4")
    wake = one(rf"futex: wake pid=2 object={block[1]} offset=0x4 limit=1 woken=1")
    require(lines.index(block[0]) < lines.index(ready[0]) < lines.index(wake[0]),
            "futex did not block and wake in the expected order")
    sample_begin = lines.index(one(r"scheduler: sample begin pid=1 ticks=1")[0])
    sample = one(r"scheduler: sample pid=([12]) ticks=1")
    sample_end = lines.index(sample[0])
    latest_stops = [stop for index, stop in stops if index < sample_begin][-2:]
    opening_stops = {stop[2]: stop for stop in latest_stops}
    require(set(opening_stops) == {"1", "2"}, "sampling did not start after both tasks stopped")
    parent_stop, thread_stop = opening_stops["1"], opening_stops["2"]
    opening_batch = int(parent_stop[4])
    first_cpu = "1" if opening_batch % 2 == 0 else "0"
    require(thread_stop[4] == parent_stop[4] and parent_stop[1] == first_cpu
            and parent_stop[7] == "0x80" and thread_stop[6] == "true" and int(thread_stop[5]) > 0,
            "sampling opener did not precede a time-sliced peer in the batch")
    sampled_stops = [int(stop[4]) for index, stop in stops
                     if sample_begin < index < sample_end and stop[2] == sample[1] and int(stop[5]) > 0]
    require(sampled_stops and sampled_stops[-1] > opening_batch,
            "the new sample counted ticks from its opening batch")
    one(r"cow: write pid=[13] address=0x60001000 mode=copy .*")
    one(r"cow: write pid=[13] address=0x60001000 mode=reuse .*")
    file_request = one(r"disk-file: block ticket=(\d+) pid=3 joined=false")[1]
    one(rf"disk-file: map ticket={file_request} pid=3 address=0x60002000 frame=0x[0-9a-f]+")
    transfers = [int(match[1]) for line in lines if (match := re.fullmatch(
        rf"ata-async: transfer ticket={file_request} lba=(\d+) words=256", line))]
    require(transfers == list(range(8, 16)), "wrong disk-backed fault transfer")
    swap_request = one(r"swap-in: block ticket=(\d+) pid=3 address=0x60001000 slot=0(?: root-version=\d+)? joined=false")[1]
    one(rf"swap-in: complete ticket={swap_request} pid=3 address=0x60001000 slot=0 writable=true")
    sectors = [int(match[1]) for line in lines if (match := re.fullmatch(
        rf"ata-async: transfer ticket={swap_request} lba=(\d+) words=256", line))]
    require(sectors == list(range(32, 40)), "wrong swap-in sector transfer")
    pipe_block = one(r"pipe: block pid=1 op=read")
    pipe_wake = one(r"pipe: wake pid=1 op=read result=1")
    require(lines.index(pipe_block[0]) < lines.index(pipe_wake[0]), "pipe did not block before waking")
    result = one(COMPLETE)
    processors, before, after = map(int, result.groups())
    require(processors == cpus and before > 0 and before == after, "physical pages leaked")
    return {"mode": "process", "cpus": cpus, "preemptions": preemptions,
            "cpu_ticks": cpu_ticks, "migrations": migrations,
            "syscall_instructions": syscall_instructions,
            "scheduler_sample": {"opening_sequence": opening_batch, "earlier_peer_ticks": int(thread_stop[5]),
                                 "sampled_sequence": sampled_stops[-1], "sampled_pid": int(sample[1])},
            "free_pages": after}
