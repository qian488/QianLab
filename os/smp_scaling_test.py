"""Verify QianOS R7 multi-vCPU startup and per-CPU ownership evidence."""

from hashlib import sha256
import json
from pathlib import Path
import re
import shutil
import stat

import fs_test
import smp_concurrency_test


FIXTURES = Path(__file__).resolve().parent / "tests" / "smp_scaling"
ONLINE = re.compile(
    r"smp-scale: online cpu=(\d+) apic=(\d+) stack=(0x[0-9a-f]+) entry=(0x[0-9a-f]+)"
)
DISPATCH = re.compile(r"smp-concurrent: process dispatch cpu=(\d+) pid=(\d+) seq=(\d+) root=(0x[0-9a-f]+)")
STOP = re.compile(r"smp-concurrent: process stop cpu=(\d+) pid=(\d+) seq=(\d+) "
                  r"ticks=(\d+) vector=(0x[0-9a-f]+) local-queries=\d+")
COMMIT = re.compile(r"smp-concurrent: process commit cpu=(\d+) pid=(\d+) seq=(\d+) root=(0x[0-9a-f]+)")
MIGRATE = re.compile(r"smp-scale: migrate pid=(\d+) from=(\d+) to=(\d+) seq=(\d+)")
REAPED = re.compile(r"process: reap parent=1 pid=(\d+) result=(-?\d+)")
COMPLETE = re.compile(r"smp-scale: complete cpus=(\d+) online-mask=(0x[0-9a-f]+) "
                      r"stopped-mask=(0x[0-9a-f]+) pages-before=(\d+) pages-after=(\d+)")
FAILURE = re.compile(r"^(?:kernel panic:|memory: error|smp-scale: error|smp-concurrent: error)")
RANGE = re.compile(r"smp-scale: vmem shootdown cpu=0 targets=(0x[0-9a-f]+) pid=1 "
                   r"root=(0x[0-9a-f]+) address=0x601ff000 pages=2 generation=(\d+) op=unmap")
STARTUP_TIMEOUT = "memory: error AP startup timed out"
RANGE_TIMEOUT = "smp-concurrent: error range shootdown acknowledgement timed out"


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker,
           cpu_counts=(1, 2, 3, 4)):
    profile = "release" if release else "debug"
    folder = target_dir / "smp-scaling" / profile
    folder.mkdir(parents=True, exist_ok=True)
    program = fs_test.link_program(linker, folder, "boot", FIXTURES / "boot.asm")
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    entries = [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, b"balanced-process"),
    ]
    results = {}
    cases = [("startup", "static", False, cpu_counts)]
    if 4 in cpu_counts:
        cases.extend([("skew-static", "static", True, (4,)), ("skew-steal", "steal", True, (4,))])
    for case, policy, skewed, counts in cases:
        case_entries = [*entries, ("etc/smp-ready-policy", regular, policy.encode("ascii"))]
        if skewed:
            case_entries.append(("etc/smp-test-placement", regular, b"cpu1"))
        archive = fs_test.write_entries(folder / f"{case}.cpio", case_entries)
        boot = folder / f"{case}.img"
        shutil.copyfile(image(archive), boot)
        boot_hash = sha256(boot.read_bytes()).hexdigest()
        for cpus in counts:
            name = f"{case}-{cpus}cpu"
            for attempt in range(1, 5):
                run = name if attempt == 1 else f"{name}-attempt{attempt}"
                lines = run_boot(boot, folder, run, cpus, qemu_monitor, wait_for)
                trace = verify_trace(cpus, lines, run, policy=policy, skewed=skewed)
                if policy == "static" or trace["ap_to_ap_resumptions"]:
                    results[name] = {"boot_sha256": boot_hash, "serial": str(folder / f"{run}.log"),
                                     "policy": policy, "attempts": attempt, **trace}
                    break
            else:
                trace_checks(lines, name)(False, "no AP resumed a task that previously ran on another AP")
    if 4 in cpu_counts:
        static = [("etc/smp-ready-policy", regular, b"static")]
        name = "startup-missing-ap-4cpu"
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            *entries, *static, ("etc/smp-test-missing-ap", regular, b"3"),
        ])
        boot = folder / f"{name}.img"
        shutil.copyfile(image(archive), boot)
        lines = run_boot(boot, folder, name, 4, qemu_monitor, wait_for, error=STARTUP_TIMEOUT)
        require = trace_checks(lines, name)
        require(lines.count("smp: missing apic=3 online=0x7") == 1 and lines[-1] == STARTUP_TIMEOUT
                and not any(DISPATCH.fullmatch(line) or COMPLETE.fullmatch(line) for line in lines),
                "startup must identify missing AP 3 before dispatching any task")
        results[name] = {"cpus": 4, "missing_apic": 3, "online_mask": 7, **artifacts(boot, folder, name)}

        name = "futex-stress-4cpu"
        futex_program = fs_test.link_program(
            linker, folder, name, smp_concurrency_test.FIXTURES / "futex.asm",
            (f"ROUNDS={smp_concurrency_test.FUTEX_ROUNDS}",),
        )
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            entries[0], ("bin/init", regular | 0o111, futex_program), *entries[2:], *static,
        ])
        boot = folder / f"{name}.img"
        shutil.copyfile(image(archive), boot)
        lines = run_boot(boot, folder, name, 4, qemu_monitor, wait_for, timeout=60)
        require = trace_checks(lines, name)
        results[name] = {**verify_boot(4, lines, require), **smp_concurrency_test.verify_futex_trace(lines, require),
                         **artifacts(boot, folder, name)}

        range_program = fs_test.link_program(linker, folder, "range", FIXTURES / "range.asm")
        for mode in ("release", "timeout"):
            name = f"vmem-{mode}-4cpu"
            archive = fs_test.write_entries(folder / f"{name}.cpio", [
                entries[0], ("bin/init", regular | 0o111, range_program), *entries[2:], *static,
                ("etc/live-vmem-test", regular, b""),
                ("etc/smp-test-shootdown", regular, mode.encode("ascii")),
            ])
            boot = folder / f"{name}.img"
            shutil.copyfile(image(archive), boot)
            for attempt in range(1, 5):
                run = name if attempt == 1 else f"{name}-attempt{attempt}"
                lines = run_boot(boot, folder, run, 4, qemu_monitor, wait_for, error=RANGE_TIMEOUT)
                ranges = [match for line in lines if (match := RANGE.fullmatch(line))]
                has_previous = any(re.fullmatch(
                    r"smp-scale: vmem complete cpu=0 targets=0xe pid=1 .* op=protect retired=0", line
                ) for line in lines)
                if any(match[1] == "0xe" for match in ranges) and has_previous:
                    results[name] = {**verify_range(lines, run, mode), **artifacts(boot, folder, run),
                                     "attempts": attempt}
                    break
                trace_checks(lines, run)(any(COMPLETE.fullmatch(line) for line in lines)
                                         or (mode == "timeout" and RANGE_TIMEOUT in lines),
                                         "range probe failed before its expected three-target dispatch")
            else:
                trace_checks(lines, name)(False, "no attempt captured all three range targets")
    summary = {
        "schema": 1,
        "profile": profile,
        "cpu_counts": list(cpu_counts),
        "results": results,
    }
    (folder / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(f"QEMU R7 scaling: verified {len(results)} cases across {len(cpu_counts)} CPU topologies")
    return results


def artifacts(boot, folder, name):
    return {"boot_sha256": sha256(boot.read_bytes()).hexdigest(), "serial": str(folder / f"{name}.log")}


def run_boot(boot, folder, name, cpus, qemu_monitor, wait_for, *, error=None, timeout=30):
    serial = folder / f"{name}.log"
    stderr = folder / f"{name}.stderr.log"
    with qemu_monitor(boot, serial, stderr, memory_mib=4, cpus=cpus, threaded_tcg=cpus > 1,
                      explicit_topology=True) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            for line in lines:
                if FAILURE.match(line) and line != error:
                    raise RuntimeError(f"{name}: {line}\n" + "\n".join(lines[-80:]))
            return lines if error in lines or any(COMPLETE.fullmatch(line) for line in lines) else None

        return wait_for(completed, process, f"running {name}", timeout=timeout)


def trace_checks(lines, name):
    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{name}: {detail}\n" + "\n".join(lines[-100:]))

    return require


def verify_boot(cpus, lines, require):
    online = [match for line in lines if (match := ONLINE.fullmatch(line))]
    expected = set(range(cpus))
    require(len(online) == cpus, "each CPU must publish exactly one online record")
    ids = {(int(match[1]), int(match[2])) for match in online}
    stacks = {match[3] for match in online}
    entries = {match[4] for match in online}
    require(ids == {(cpu, cpu) for cpu in expected}, "CPU and APIC IDs must match")
    require(len(stacks) == len(entries) == cpus and "0x0" not in stacks | entries,
            "startup stacks and entry states must be distinct")

    completion = [match for line in lines if (match := COMPLETE.fullmatch(line))]
    require(len(completion) == 1, "missing unique completion record")
    reported, online_mask, stopped_mask, before, after = completion[0].groups()
    require(int(reported) == cpus and int(online_mask, 16) == int(stopped_mask, 16) == (1 << cpus) - 1,
            "online and stopped masks must cover the requested topology")
    require(int(before) > 0 and before == after, "physical pages changed")
    return {
        "cpus": cpus,
        "online_mask": int(online_mask, 16),
        "stopped_mask": int(stopped_mask, 16),
        "online_cpus": sorted(expected),
        "online_stacks": sorted(stacks),
        "entry_states": sorted(entries),
        "free_pages": int(after),
    }


def verify_trace(cpus, lines, name, *, policy, skewed):
    require = trace_checks(lines, name)
    boot = verify_boot(cpus, lines, require)
    trace = process_trace(cpus, lines, require)
    require(set(trace["roots"]) == {1, 2, 3, 4} and len(set(trace["roots"].values())) == 4
            and trace["dispatch_cpus"][1] == [0],
            "all four processes need separate roots and PID 1 must stay on CPU 0")
    require(trace["reaped"] == [(2, 41), (3, 42), (4, 43)], "workers did not verify their saved context")
    timer_expected = [0, 1] if skewed and policy == "static" else list(range(cpus))
    require(trace["preempted_cpus"] == trace["syscall_cpus"] == timer_expected,
            "missing timer preemption or user syscall")
    require(trace["peak_overlapping_slices"] == len(timer_expected),
            "did not observe overlapping slices on the expected cores")
    if policy == "static":
        require(not trace["migrations"], "static policy unexpectedly moved a task")
        require(all(trace["dispatch_cpus"][pid] == [1 if skewed else (pid - 1) % cpus] for pid in range(2, 5)),
                "static policy dispatched outside the assigned CPU")
    else:
        require(len(trace["migrations"]) >= 2, "did not observe two task migrations")
    del trace["roots"], trace["reaped"]
    return {**boot, **trace}


def process_trace(cpus, lines, require):
    expected = set(range(cpus))
    active = {}
    pending = {}
    dispatches = {}
    stopped = {}
    committed = set()
    migrations = []
    ap_resumptions = []
    last_stop = {}
    roots = {}
    history = {}
    preemptions = set()
    syscall_cpus = set()
    overlap = 0
    reaped = []
    for line in lines:
        if match := DISPATCH.fullmatch(line):
            cpu, pid, sequence = map(int, match.groups()[:3])
            root = match[4]
            require(cpu in expected and cpu not in active and pid not in active.values() and pid not in pending,
                    f"duplicate or invalid task ownership in {line}")
            require(sequence not in dispatches and roots.get(pid, root) == root,
                    f"repeated sequence or changed root in {line}")
            active[cpu] = pid
            dispatches[sequence] = (cpu, pid, root)
            roots[pid] = root
            history.setdefault(pid, set()).add(cpu)
            overlap = max(overlap, len(active))
        elif match := STOP.fullmatch(line):
            cpu, pid, sequence, ticks = map(int, match.groups()[:4])
            require(dispatches.get(sequence, ())[:2] == (cpu, pid) and active.pop(cpu, None) == pid,
                    f"stop does not match a running task in {line}")
            require(sequence not in stopped, f"repeated stop in {line}")
            stopped[sequence] = (cpu, pid)
            pending[pid] = sequence
            last_stop[pid] = cpu
            if ticks > 0 and match[5] == "0xf2":
                preemptions.add(cpu)
            if match[5] == "0x81":
                syscall_cpus.add(cpu)
        elif match := COMMIT.fullmatch(line):
            cpu, pid, sequence = map(int, match.groups()[:3])
            require(stopped.get(sequence) == (cpu, pid) and dispatches[sequence][2] == match[4]
                    and pending.pop(pid, None) == sequence, f"commit does not match a stopped task in {line}")
            committed.add(sequence)
        elif match := MIGRATE.fullmatch(line):
            pid, source, target, sequence = map(int, match.groups())
            move = {"pid": pid, "source": source, "target": target, "sequence": sequence}
            migrations.append(move)
            if source != 0 and target != 0 and last_stop.get(pid) == source:
                ap_resumptions.append(move)
        elif match := REAPED.fullmatch(line):
            reaped.append(tuple(map(int, match.groups())))
    require(not active and not pending and set(dispatches) == set(stopped) == committed,
            "incomplete dispatch, stop, or commit sequence")
    require(all(item["source"] != item["target"] and item["source"] in expected
                and dispatches.get(item["sequence"], ())[:2] == (item["target"], item["pid"])
                for item in migrations), "migration did not match its destination dispatch")
    return {
        "roots": roots,
        "reaped": reaped,
        "dispatch_cpus": {pid: sorted(cpus) for pid, cpus in history.items()},
        "preempted_cpus": sorted(preemptions),
        "syscall_cpus": sorted(syscall_cpus),
        "peak_overlapping_slices": overlap,
        "migrations": migrations,
        "ap_to_ap_resumptions": ap_resumptions,
    }


def verify_range(lines, name, mode):
    require = trace_checks(lines, name)

    def one(pattern):
        matches = [(index, match) for index, line in enumerate(lines)
                   if (match := re.fullmatch(pattern, line))]
        require(len(matches) == 1, f"expected one {pattern}")
        return matches[0]

    published, request = one(RANGE)
    targets, root, generation = request.groups()
    require(targets == "0xe", "expected all three APs as range targets")
    held, probe = one(rf"smp-scale: vmem held generation={generation} target=3 frame=(0x[0-9a-f]+) "
                      r"retired=4 previous=(\d+) deliveries=2")
    previous = int(probe[2])
    require(0 < previous < int(generation), "did not retain an acknowledgement from an earlier transaction")
    earlier, _ = one(rf"smp-scale: vmem complete cpu=0 targets=0xe pid=1 root={root} address=0x601ff000 "
                     rf"pages=2 generation={previous} op=protect retired=0")
    require(earlier < published < held, "range publication and allocation probe were out of order")
    summary = {"cpus": 4, "targets": int(targets, 16), "generation": int(generation),
               "shared_root": root, "held_probe_frame": probe[1], "retired_frames": 4,
               "earlier_acknowledgement": previous, "deferred_deliveries": 2}
    identity = rf"pid=1 root={root} address=0x601ff000 pages=2 generation={generation} op=unmap"
    if mode == "timeout":
        timed_out, _ = one(rf"smp-range: timeout generation={generation} targets=0xe missing=0x8")
        failure, _ = one(RANGE_TIMEOUT)
        require(held < timed_out < failure, "missing confirmation was reported out of order")
        require(not any(line.startswith(("smp-concurrent: vmem ack ", "smp-scale: vmem complete ",
                                        "smp-scale: complete", "vmem: unmap pid=1 address=0x601ff000"))
                        for line in lines[published:]), "timed-out request released retired frames or reported completion")
        return {**summary, "missing_mask": 8}

    acknowledgements = {}
    ack_positions = []
    for target in (1, 2, 3):
        ack, recorded = one(rf"smp-concurrent: vmem ack cpu=0 target={target} {identity} ack=(invlpg|cr3)")
        acknowledgements[target] = recorded[1]
        ack_positions.append(ack)
    require(acknowledgements[3] == "cr3" and "invlpg" in acknowledgements.values(),
            "expected a target that invalidated the range and a released target that switched roots")
    reclaimed, frames = one(r"vmem: unmap pid=1 address=0x601ff000 length=0x2000 resident=2 "
                            r"pages-before=(\d+) pages-after=(\d+)")
    done, _ = one(rf"smp-scale: vmem complete cpu=0 targets=0xe {identity} retired=4")
    require(held < min(ack_positions) <= max(ack_positions) < reclaimed < done
            and int(frames[2]) - int(frames[1]) == 4, "range reclamation violated acknowledgement order")
    for cpu in (1, 2, 3):
        fault, _ = one(rf"smp-concurrent: process page-fault cpu={cpu} pid={cpu + 1} "
                       r"address=0x60200000 error=0x4")
        require(done < fault, "target fault preceded range completion")
        one(rf"process: reap parent=1 pid={cpu + 1} result=-5")
    one("process: exit pid=1 status=0")
    return {**verify_boot(4, lines, require), **summary, "acknowledgements": acknowledgements}
