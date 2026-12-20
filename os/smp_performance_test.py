"""Compare QianOS schedulers with fixed workloads and validate their guest traces."""

from collections import defaultdict
from dataclasses import dataclass
from hashlib import sha256
from html import escape
import json
from math import ceil
from pathlib import Path
import platform
import re
import shutil
import stat
from statistics import median
import subprocess

import fs_test
import smp_fault_timing


FIXTURES = Path(__file__).resolve().parent / "tests" / "smp_performance"
RESULT_FIELDS = (
    "units", "checksum", "cycles", "ticks", "waits", "rechecks", "lock-wait",
    "lock-hold", "root-wait", "ipis", "reclaims", "swaps",
)
FINISH = re.compile(
    r"^smp-(concurrent|sched|scale): complete cpus=(\d+) "
    r"(?:online-mask=(0x[0-9a-f]+) stopped-mask=(0x[0-9a-f]+) )?"
    r"pages-before=(\d+) pages-after=(\d+)\n",
    re.MULTILINE,
)
CLOCK = re.compile(r"^smp-perf: clock phase=(start|end) (?:cpu=(\d+) )?before=(\d+) remote=(\d+) after=(\d+)$")
METRICS = re.compile(r"^smp-scale: metrics migrations=(\d+)$")
LOCALITY_METRICS = re.compile(
    r"^smp-locality: metrics queued=(\d+) notifications=(\d+) coalesced=(\d+) empty=(\d+) steal-attempts=(\d+)$"
)
LOCALITY_FIELDS = ("queued", "notifications", "coalesced", "empty", "steal_attempts")
DISK_SERVICE = re.compile(r"^smp-disk: service mode=(locked|split|split-batch|split-command|split-command-reclaim|split-command-probe|split-command-frame)$", re.MULTILINE)
FUTEX_PLACEMENT = re.compile(r"^smp-locality: futex placement=(prefer-home|busy-home)$", re.MULTILINE)
FAULT_LOCK = re.compile(r"smp-perf: fault-lock ata=(\d+) page-fault=(\d+)")
FIRST_SWAP_HOLD = re.compile(r"smp-perf: fault-lock-first-swap ata=(\d+) page-fault=(\d+) swaps=(\d+)")
EVENT = re.compile(
    r"^smp-perf: event cpu=(\d+) seq=(\d+) tsc=(\d+) tick=(\d+) "
    r"kind=([a-z-]+) pid=(\d+) id=(\d+) value=(\d+)$"
)
EVENT_FIELDS = ("cpu", "seq", "tsc", "tick", "kind", "pid", "id", "value")
EVENT_KINDS = {"enter", "stop", "ready", "resume", "syscall", "batch", "root-wait", "lock", "hold", "ipi", "swap",
               "migrate", "enqueue", "reserve", "schedule", "queue-lock", "parked", "notify", "mailbox", "mailbox-full",
               "early-futex-steal", "swap-install-attempt", "swap-install-reclaim", "swap-install-reclaimed",
               "swap-install-mapped", "swap-reclaim-probe", "swap-reclaim-staged",
               "swap-ata-select", "swap-ata-loan", "swap-ata-return", "swap-completion-dispatch", "fault-prepare",
               "swap-waiter-validate", "swap-ata-direct", "file-reclaim-selected", "file-reclaim-unmapped", "file-reclaim-backing",
               *smp_fault_timing.EVENT_PHASES}
FAILURE = re.compile(
    r"^(?:exception:|kernel panic:|memory: error|smp-(?:sched|concurrent|perf|scale|locality): error)", re.MULTILINE
)


@dataclass(frozen=True)
class Config:
    name: str
    mode: str
    cpus: int
    wait: str
    ready_policy: str | None = None
    ready_lock: str | None = None
    disk_service: str | None = None
    affinity_futex: str | None = None


CONFIGS = (
    Config("r5-single", "concurrent-process", 1, "poll"),
    Config("r4-batch", "process", 2, "poll"),
    Config("r5-poll", "concurrent-process", 2, "poll"),
    Config("r5-epoch", "concurrent-process", 2, "epoch"),
)
LOCKED_SWAP_SERVICE = Config("swap-irq-locked", "concurrent-process", 2, "poll", disk_service="locked")


def configs_for(workload):
    return CONFIGS + (LOCKED_SWAP_SERVICE,) if workload["name"] == "swap" else CONFIGS


def workloads(smoke):
    cases = (
        ("compute", "operations", 32, 65_536, 16_000_000, 524_288),
        ("futex", "wakeups", 32, 8, 1_000, 12),
        ("swap", "pages", 4, 2, 32, 4),
        ("same-root", "syscalls", 32, 3, 32, 8),
    )
    for identifier, (name, unit, memory, short, full, diagnostic) in enumerate(cases):
        timed = short if smoke else full
        trace = min(timed, diagnostic)
        yield {
            "name": name, "unit": unit, "memory_mib": memory, "units": timed, "trace_units": trace,
            "defines": (f"WORKLOAD={identifier}", f"UNITS={timed}"),
            "trace_defines": (f"WORKLOAD={identifier}", f"UNITS={trace}"),
        }


def lcg(seed, count):
    """Advance the fixture LCG by exponentiating its affine transformation."""
    multiplier, increment = 1_664_525, 1_013_904_223
    mask = (1 << 32) - 1
    while count:
        if count & 1:
            seed = (multiplier * seed + increment) & mask
        increment = (increment * (multiplier + 1)) & mask
        multiplier = (multiplier * multiplier) & mask
        count >>= 1
    return seed


def expected_work(workload):
    count = workload["units"]
    if workload["name"] == "mixed":
        handed_off = count * (count + 1) + 1024 * count
        return 2 * count, (lcg(17, workload["compute_units"]) << 32) | handed_off
    if workload.get("workers") == 4:
        return 4 * count, sum(lcg(seed, count) for seed in range(1, 5))
    match workload["name"]:
        case "compute":
            return 2 * count, (lcg(1, count) << 32) | lcg(2, count)
        case "futex":
            return count, count * (count + 1) // 2
        case "swap":
            return count, ((522_240 * count) << 32) | lcg(2, 262_144 * count)
        case "same-root":
            return count, (count << 32) | lcg(2, 32_768 * count)
        case _:
            raise AssertionError("unknown benchmark workload")


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, smoke=False):
    profile = "release" if release else "debug"
    folder = target_dir / "smp-performance" / profile
    report = run_matrix(image, profile, folder, qemu_monitor, wait_for, linker, smoke,
                        ((workload, configs_for(workload)) for workload in workloads(smoke)))
    report["epoch_adoption"] = compare_wait_modes(report["workloads"], smoke)
    report["disk_service_comparison"] = compare_disk_service(report["workloads"])
    folder /= "smoke" if smoke else ""
    (folder / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    write_report(folder / "report.md", report)
    print(f"QEMU SMP performance: {folder / 'report.md'}")


def run_matrix(image, profile, folder, qemu_monitor, wait_for, linker, smoke, suites):
    if smoke:
        folder /= "smoke"
    folder.mkdir(parents=True, exist_ok=True)
    warmups, rounds = (0, 1) if smoke else (2, 9)
    qemu_version = subprocess.check_output(["qemu-system-x86_64", "--version"], text=True).splitlines()[0]
    report = {
        "schema": 1,
        "profile": profile,
        "qemu": qemu_version,
        "host": platform.platform(),
        "accelerator": "tcg,thread=multi",
        "warmups": warmups,
        "rounds": rounds,
        "workloads": {},
    }
    for workload, configurations in suites:
        case = folder / workload["name"]
        case.mkdir(exist_ok=True)
        fixture = workload.get("fixture", FIXTURES / "workload.asm")
        program = fs_test.link_program(linker, case, "init", fixture, workload["defines"])
        entry = {
            "init_sha256": sha256(program).hexdigest(),
            "memory_mib": workload["memory_mib"],
            "unit": workload["unit"],
            "units": expected_work(workload)[0],
            "trace_units": expected_work({**workload, "units": workload["trace_units"]})[0],
            "configs": {},
        }
        print(f"QEMU SMP performance: {workload['name']}", flush=True)
        prepared = {}
        timed = {}
        for config in configurations:
            key = (config.mode, config.wait, config.ready_policy, config.ready_lock,
                   config.disk_service, config.affinity_futex)
            if key not in prepared:
                prepared[key] = build_boot(image, case, program, config, "timed", workload)
            timed[config.name] = prepared[key]
            entry["configs"][config.name] = {
                "cpus": config.cpus,
                "mode": config.mode,
                "stop_wait": config.wait,
                "ready_policy": config.ready_policy,
                "ready_lock": config.ready_lock,
                "disk_service": None if config.mode == "process" else config.disk_service or "split",
                "affinity_futex": config.affinity_futex,
                "samples": [],
                "warmups": [],
            }
        for run in range(warmups + rounds):
            order = run % len(configurations)
            phase = "warmup" if run < warmups else "sample"
            sample_index = run + 1 if run < warmups else run - warmups + 1
            for position, config in enumerate(configurations[order:] + configurations[:order]):
                name = f"{config.name}-{phase}-{sample_index:02}"
                sample = run_case(timed[config.name], case, name, config, workload, profile,
                                  qemu_monitor, wait_for, trace=False)
                sample["round"] = sample_index
                sample["position"] = position + 1
                entry["configs"][config.name][f"{phase}s"].append(sample)
        validate_runs(workload, entry["configs"])
        trace_workload = {**workload, "defines": workload["trace_defines"], "units": workload["trace_units"]}
        if "compute_units" in workload:
            trace_workload["compute_units"] = workload["trace_compute_units"]
            entry["compute_units"] = workload["compute_units"]
            entry["trace_compute_units"] = workload["trace_compute_units"]
        trace_program = fs_test.link_program(linker, case, "trace-init", fixture, trace_workload["defines"])
        entry["trace_init_sha256"] = sha256(trace_program).hexdigest()
        prepared.clear()
        diagnostics = {}
        for config in configurations:
            key = (config.mode, config.wait, config.ready_policy, config.ready_lock,
                   config.disk_service, config.affinity_futex)
            if key not in prepared:
                prepared[key] = build_boot(image, case, trace_program, config, "trace", trace_workload)
            diagnostics[config.name] = prepared[key]
            entry["configs"][config.name]["traces"] = []
        for run in range(rounds):
            order = run % len(configurations)
            for config in configurations[order:] + configurations[:order]:
                name = f"{config.name}-trace-{run + 1:02}"
                diagnostic = run_case(diagnostics[config.name], case, name, config, trace_workload,
                                      profile, qemu_monitor, wait_for, trace=True)
                entry["configs"][config.name]["traces"].append(diagnostic)
        for config in configurations:
            results = entry["configs"][config.name]
            results["summary"] = summarize(results["samples"], results["traces"])
            timeline = case / f"{config.name}-timeline.html"
            write_timeline(timeline, workload["name"], config, results["traces"][0])
            results["timeline"] = timeline.relative_to(folder).as_posix()
        validate_runs(trace_workload, entry["configs"], trace=True)
        report["workloads"][workload["name"]] = entry
    return report


def build_boot(image, folder, program, config, phase, workload):
    settings = (config.mode, config.wait, config.ready_policy, config.ready_lock,
                config.disk_service, config.affinity_futex, phase)
    name = "-".join(setting for setting in settings if setting)
    directory = stat.S_IFDIR | 0o755
    regular = stat.S_IFREG | 0o644
    entries = [
        ("bin", directory, b""),
        ("bin/init", regular | 0o111, program),
        ("etc", directory, b""),
        ("etc/smp-scheduler-mode", regular, config.mode.encode("ascii")),
        ("etc/smp-performance", regular, phase.encode("ascii")),
        ("etc/smp-stop-wait", regular, config.wait.encode("ascii")),
    ]
    if config.ready_policy is not None:
        entries.append(("etc/smp-ready-policy", regular, config.ready_policy.encode("ascii")))
    if config.ready_lock is not None:
        entries.append(("etc/smp-ready-lock", regular, config.ready_lock.encode("ascii")))
    if config.disk_service is not None:
        entries.append(("etc/smp-disk-service", regular, config.disk_service.encode("ascii")))
    if config.affinity_futex is not None:
        entries.append(("etc/smp-affinity-futex", regular, config.affinity_futex.encode("ascii")))
    if workload.get("skewed"):
        entries.append(("etc/smp-test-placement", regular, b"cpu1"))
    if workload["name"] == "swap":
        entries.extend((
            ("etc/swap-in-mode", regular, b"irq"),
            ("etc/clean-page", regular, b"\x79"),
        ))
    archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
    boot = folder / f"{name}.img"
    shutil.copyfile(image(archive), boot)
    return boot


def run_case(boot, folder, name, config, workload, profile, qemu_monitor, wait_for, *, trace):
    options = {}
    if workload["name"] == "swap":
        disk = folder / f"{name}-data.img"
        disk.write_bytes(bytes(64 * 512))
        options = {
            "data_drive": {"driver": "file", "filename": str(disk), "cache": {"no-flush": True}},
            "persistent_data": True,
        }
    if workload.get("scaling"):
        options["explicit_topology"] = True
    serial = folder / f"{name}.log"
    with qemu_monitor(
        boot, serial, folder / f"{name}.stderr.log", cpus=config.cpus, threaded_tcg=True,
        memory_mib=workload["memory_mib"], record_profile=profile, **options
    ) as (_, process, logs):
        def completed():
            data = logs()
            if FAILURE.search(data):
                raise RuntimeError(f"{name}: guest failed\n{data[-5000:]}")
            return data if FINISH.search(data) and "smp-perf: complete\n" in data else None

        data = wait_for(completed, process, f"running {name}", timeout=120)
    result = parse_guest(data, config, workload, trace, name)
    if workload["name"] == "swap" and trace and result.get("disk_service"):
        timing = result.get("swap_fault_timing")
        if not timing or timing["complete_requests"] < result["units"]:
            raise RuntimeError(f"{name}: incomplete IRQ swap-in request timings in {serial}")
    if workload["name"] == "swap" and config.name in (LOCKED_SWAP_SERVICE.name, "r5-poll"):
        expected = config.disk_service or "split"
        if result.get("disk_service") != expected:
            raise RuntimeError(f"{name}: expected ATA service mode {expected} in {serial}")
        fault_lock = result.get("fault_lock")
        if trace and (not fault_lock or min(fault_lock.values()) <= 0):
            raise RuntimeError(f"{name}: ATA service and page fault lock measurements must both be positive in {serial}")
    result["log"] = f"{folder.name}/{serial.name}"
    result["run"] = f"{folder.name}/{serial.with_suffix('.run.json').name}"
    return result


def parse_guest(data, config, workload, trace, name):
    def require(condition, detail):
        if not condition:
            raise RuntimeError(f"{name}: {detail}\n{data[-5000:]}")

    reports = []
    fault_lock = None
    first_swap_hold = None
    events = []
    clocks = defaultdict(lambda: defaultdict(list))
    migration_totals = []
    locality_metrics = []
    for line in data.splitlines():
        if line.startswith("smp-perf: result "):
            fields = re.findall(r"([a-z-]+)=(0x[0-9a-f]+|\d+)", line)
            require(tuple(key for key, _ in fields) == RESULT_FIELDS, "unexpected result fields")
            reports.append({key: int(value, 0) for key, value in fields})
        elif match := FAULT_LOCK.fullmatch(line):
            require(fault_lock is None, "duplicated fault lock measurements")
            ata, page_fault = map(int, match.groups())
            fault_lock = {"ata": ata, "page-fault": page_fault}
        elif match := FIRST_SWAP_HOLD.fullmatch(line):
            require(first_swap_hold is None, "duplicated first swap hold measurements")
            ata, page_fault, swaps = map(int, match.groups())
            first_swap_hold = {"ata": ata, "page-fault": page_fault, "swaps": swaps}
        elif match := CLOCK.fullmatch(line):
            phase, cpu, before, remote, after = match.groups()
            require((cpu is not None) == (config.mode == "balanced-process"), "unexpected clock record format")
            clocks[int(cpu or 1)][phase].append([int(before), int(remote), int(after)])
        elif match := METRICS.fullmatch(line):
            migration_totals.append(int(match[1]))
        elif match := LOCALITY_METRICS.fullmatch(line):
            locality_metrics.append(dict(zip(LOCALITY_FIELDS, map(int, match.groups()), strict=True)))
        elif match := EVENT.fullmatch(line):
            cpu, seq, tsc, tick, kind, pid, dispatch, value = match.groups()
            event = (int(cpu), int(seq), int(tsc), int(tick), kind, int(pid), int(dispatch), int(value))
            require(trace and int(cpu) < config.cpus and kind in EVENT_KINDS, f"unexpected event {line}")
            events.append(dict(zip(EVENT_FIELDS, event, strict=True)))
        elif line.startswith(("smp-perf: event ", "smp-perf: clock ", "smp-perf: fault-lock")):
            require(False, f"malformed benchmark record {line}")
    completions = [match.groups() for match in FINISH.finditer(data)]
    require(len(reports) == len(completions) == data.count("smp-perf: complete\n") == 1,
            "expected one benchmark and one process completion")
    mode, reported_cpus, online, stopped, reported_before, reported_after = completions[0]
    cpus, before, after = map(int, (reported_cpus, reported_before, reported_after))
    require(cpus == config.cpus and before == after and before > 0, "physical page baseline changed")
    result = reports[0]
    if fault_lock is not None:
        scoped_hold = sum(fault_lock.values())
        # The scheduler's total lock counter is enabled only in trace mode.
        require(not trace or scoped_hold <= result["lock-hold"],
                "fault lock measurements exceed total runtime lock hold")
        require(config.mode != "process" or scoped_hold == 0, "batched scheduler recorded runtime lock hold")
        result["fault_lock"] = fault_lock
    if first_swap_hold is not None:
        require(not trace and workload["name"] == "swap" and config.mode == "concurrent-process",
                "unexpected first swap hold measurements")
        require(first_swap_hold["swaps"] == 1 and result["swaps"] == result["units"] > 1,
                "first swap boundary does not split the completed swaps")
        require(fault_lock is not None
                and all(0 < first_swap_hold[scope] < fault_lock[scope] for scope in fault_lock),
                "first swap hold measurements do not split the scoped totals")
        result["first_swap_hold"] = first_swap_hold
    disk_services = DISK_SERVICE.findall(data)
    if disk_services:
        expected = [] if config.mode == "process" else [config.disk_service or "split"]
        require(disk_services == expected, "ATA service mode does not match the benchmark configuration")
        result["disk_service"] = disk_services[0]
    if config.affinity_futex is not None:
        require(config.ready_policy == "affinity" and FUTEX_PLACEMENT.findall(data) == [config.affinity_futex],
                "futex placement does not match the benchmark configuration")
        result["affinity_futex"] = config.affinity_futex
    require(len(locality_metrics) <= 1, "duplicated locality metrics")
    if locality_metrics:
        result["locality"] = locality_metrics[0]
    if "compute_units" in workload:
        result["compute_units"] = workload["compute_units"]
    if config.mode == "balanced-process":
        expected_mask = (1 << config.cpus) - 1
        require(mode == "scale" and online and stopped and
                int(online, 16) == int(stopped, 16) == expected_mask,
                "incorrect four-core completion or CPU masks")
        require(len(migration_totals) == 1, "expected one migration counter")
        result["migrations"] = migration_totals[0]
        if config.ready_policy == "static":
            require(result["migrations"] == 0, "a task migrated under static placement")
        if trace:
            migrations = [event for event in events if event["kind"] == "migrate"]
            require(len(migrations) == result["migrations"], "migration counter disagrees with trace")
            require(all(0 <= event["value"] < cpus and event["value"] != event["cpu"] for event in migrations),
                    "invalid migration source")
    else:
        require(mode == ("sched" if config.mode == "process" else "concurrent")
                and online is None and stopped is None and not migration_totals,
                "unexpected completion for the selected scheduler")
    require((result["units"], result["checksum"]) == expected_work(workload), "wrong work count or checksum")
    require(result["cycles"] > 0, "empty measured interval")
    if workload["name"] == "swap":
        require(result["swaps"] >= result["units"] and result["reclaims"] > 0,
                "swap workload did not exercise swap-in and reclaim")
    result["free_pages"] = after
    require(set(clocks) == set(range(1, cpus)), "clock calibration did not cover each AP")
    for phases in clocks.values():
        require(set(phases) == {"start", "end"} and all(len(samples) == 32 for samples in phases.values()),
                "expected 32 clock brackets in each phase")
        require(all(0 < before <= after and remote > 0 for samples in phases.values()
                    for before, remote, after in samples), "invalid clock bracket")
    clock = align_clocks(clocks)
    result["clock"] = clock
    if trace:
        require(events, "empty diagnostic trace")
        result["events"] = events
        result.update(analyze_trace(events, clock, config, workload, require))
    return result


def align_clocks(clocks):
    brackets = {"brackets_by_cpu": dict(clocks)}
    if len(clocks) <= 1:
        brackets["brackets"] = clocks.get(1, {})
    offsets = [0]
    uncertainties = [0]
    for cpu in sorted(clocks):
        phases = clocks[cpu]
        lower = max(before - remote for samples in phases.values() for before, remote, _ in samples)
        upper = min(after - remote for samples in phases.values() for _, remote, after in samples)
        if lower > upper:
            return {"unit": "pit", "offset": None, "uncertainty": None, **brackets}
        offset = (lower + upper) // 2
        offsets.append(offset)
        uncertainties.append(upper - offset)
    return {"unit": "tsc", "offset": offsets[-1], "uncertainty": uncertainties[-1],
            "offsets": offsets, "uncertainties": uncertainties, **brackets}


def event_time(event, clock):
    if clock["unit"] == "pit":
        return event["tick"]
    return event["tsc"] + clock["offsets"][event["cpu"]]


def analyze_trace(events, clock, config, workload, require):
    active = {}
    intervals = []
    per_cpu = defaultdict(list)
    entries = defaultdict(list)
    entry_by_dispatch = {}
    enqueued = {}
    scheduled = {}
    batch_stops = defaultdict(list)
    ready = {}
    resumes = {}
    calls = []
    lane_started = set()
    stops_by_pid = defaultdict(list)
    swaps = []
    for event in events:
        per_cpu[event["cpu"]].append(event)
        key = (event["cpu"], event["pid"], event["id"])
        if event["kind"] == "enter":
            require(key not in active, f"duplicate slice entry {key}")
            lane_started.add(event["cpu"])
            active[key] = event
            entry_by_dispatch[key] = event
            entries[event["pid"]].append(event)
        elif event["kind"] == "stop":
            first = active.pop(key, None)
            if first is None:
                # The measurement begins at a trap boundary. Its preceding
                # entry can lie outside the marker window.
                require(event["cpu"] not in lane_started, f"stop without entry {key}")
                lane_started.add(event["cpu"])
                continue
            require(first["tsc"] <= event["tsc"], f"slice stopped before entry {key}")
            stops_by_pid[event["pid"]].append(event)
            intervals.append({
                "cpu": event["cpu"], "pid": event["pid"], "dispatch": event["id"],
                "start": event_time(first, clock), "end": event_time(event, clock),
            })
            if config.mode == "process":
                batch_stops[event["id"]].append(event)
        elif event["kind"] in {"ready", "resume"}:
            collection = ready if event["kind"] == "ready" else resumes
            wake = (event["pid"], event["value"])
            require(wake not in collection, f"duplicate {event['kind']} for {wake}")
            collection[wake] = event
        elif event["kind"] in {"enqueue", "schedule"}:
            collection = enqueued if event["kind"] == "enqueue" else scheduled
            ready_key = (event["pid"], event["id"])
            require(ready_key not in collection, f"duplicate {event['kind']} for {ready_key}")
            collection[ready_key] = event
        elif event["kind"] == "swap":
            swaps.append(event)
        elif workload["name"] == "same-root" and event["kind"] == "syscall" and event["pid"] == 1 and event["value"] == 25:
            calls.append(event)
    require(not active, f"unpaired slices {sorted(active)}")
    require(intervals and (workload.get("scaling") or len(per_cpu) == config.cpus),
            "trace did not cover the expected CPU lanes")
    for cpu, lane in per_cpu.items():
        require(all(left["seq"] + 1 == right["seq"] and left["tsc"] <= right["tsc"]
                    for left, right in zip(lane, lane[1:])), f"nonconsecutive events on CPU {cpu}")
    for event in events:
        if event["kind"] == "migrate":
            key = (event["cpu"], event["pid"], event["id"])
            entry = entry_by_dispatch.get(key)
            require(entry is not None and event["seq"] < entry["seq"],
                    f"migration {key} has no following slice entry")
    queue_delays = []
    for ready_key in enqueued.keys() & scheduled.keys():
        dispatch = scheduled[ready_key]
        entry = entry_by_dispatch.get((dispatch["cpu"], dispatch["pid"], dispatch["value"]))
        require(entry is not None and dispatch["seq"] < entry["seq"],
                f"ready generation {ready_key} has no matching user entry")
        queue_delays.append(latency(enqueued[ready_key], entry, clock, require))

    paired = ready.keys() & resumes.keys()
    wakes = []
    swap_wait = []
    swap_ready = set()
    swap_entries = []
    for swap in swaps:
        matching = [key for key in paired if key[0] == swap["pid"]
                    and ready[key]["id"] == swap["id"] and ready[key]["cpu"] == swap["cpu"]
                    and ready[key]["seq"] > swap["seq"]]
        require(matching, f"no Ready and resume for swap ticket {swap['id']}")
        key = min(matching, key=lambda match: ready[match]["seq"])
        swap_ready.add(key)
        stopped = [stop for stop in stops_by_pid[swap["pid"]] if stop["id"] < resumes[key]["id"]]
        require(stopped, f"no measured stop for swap ticket {swap['id']}")
        stop = max(stopped, key=lambda event: event["id"])
        swap_wait.append(latency(stop, ready[key], clock, require))
    for key in sorted(paired):
        resume = resumes[key]
        entry = entry_by_dispatch.get((resume["cpu"], resume["pid"], resume["id"]))
        require(entry is not None and entry["seq"] < resume["seq"], f"wake {key} has no preceding slice entry")
        if key in swap_ready:
            swap_entries.append((ready[key]["id"], entry))
        if workload["name"] != "swap" or key in swap_ready:
            wakes.append(latency(ready[key], entry, clock, require))
    call_return = []
    if calls:
        by_dispatch = sorted(entries[1], key=lambda event: event["id"])
        for call in calls:
            first = next((entry for entry in by_dispatch if entry["id"] > call["id"]), None)
            require(first is not None, f"syscall dispatch {call['id']} did not return to user")
            call_return.append(latency(call, first, clock, require))
    if workload["name"] == "futex":
        require(len(wakes) >= workload["units"], "missing completed futex wake samples")
    futex = None
    if workload["name"] in {"futex", "mixed"}:
        wake_calls = sum(event["kind"] == "syscall" and event["value"] == 18 for event in events)
        require(wake_calls >= len(wakes), "futex wake count exceeds measured wake calls")
        futex = {"wake_calls": wake_calls, "blocked_and_resumed": len(wakes),
                 "wake_calls_without_waiter": wake_calls - len(wakes)}
    if workload["name"] == "swap":
        require(len(wakes) == len(swap_wait) >= workload["units"], "missing completed swap samples")
    if workload["name"] == "same-root":
        require(len(call_return) == workload["units"], "missing same-root syscall return samples")
    batch_waits = []
    for stops in batch_stops.values():
        if len(stops) == 2:
            require(stops[0]["cpu"] != stops[1]["cpu"], "batch reused a CPU lane")
            first, last = sorted(stops, key=lambda event: event_time(event, clock))
            batch_waits.append({
                "cpu": first["cpu"], "dispatch": first["id"], "start": event_time(first, clock),
                "end": event_time(last, clock),
            })
    fault_timing = smp_fault_timing.analyze(events, swap_entries, clock, event_time, latency, require)
    return {
        "slice_intervals": intervals,
        "batch_wait_intervals": batch_waits,
        "batch_latency": distribution([wait["end"] - wait["start"] for wait in batch_waits], clock["unit"]),
        "wake_latency": distribution(wakes, clock["unit"]),
        "queue_latency": distribution(queue_delays, clock["unit"]),
        "syscall_latency": distribution(call_return, clock["unit"]),
        "swap_blocked_latency": distribution(swap_wait, clock["unit"]),
        "user_slices": summarize_slice_overlap(intervals, clock["unit"], config, require),
        "futex": futex,
        "longest_ready_wait": max(wakes, default=None),
        "queue_lock_wait": sum(event["value"] for event in events if event["kind"] == "queue-lock"),
        "unpaired_wake_events": len(ready.keys() ^ resumes.keys()),
        **({"swap_fault_timing": fault_timing} if fault_timing else {}),
    }


def summarize_slice_overlap(intervals, unit, config, require):
    lanes = [sorted((event for event in intervals if event["cpu"] == cpu), key=lambda event: event["start"])
             for cpu in range(config.cpus)]
    per_cpu = []
    for lane in lanes:
        require(all(left["end"] <= right["start"] for left, right in zip(lane, lane[1:])),
                "overlapping task slices on one CPU")
        per_cpu.append({
            "slices": len(lane),
            "duration": sum(interval["end"] - interval["start"] for interval in lane),
        })
    changes = defaultdict(int)
    for interval in intervals:
        changes[interval["start"]] += 1
        changes[interval["end"]] -= 1
    occupancy = [0] * (config.cpus + 1)
    previous = min(changes)
    running = 0
    for timestamp, delta in sorted(changes.items()):
        occupancy[running] += timestamp - previous
        running += delta
        previous = timestamp
    return {"unit": unit, "per_cpu": per_cpu, "overlap": sum(occupancy[2:]),
            "occupancy": occupancy}


def latency(start, end, clock, require):
    delta = event_time(end, clock) - event_time(start, clock)
    uncertainty = 0
    if clock["unit"] == "tsc" and start["cpu"] != end["cpu"]:
        uncertainty = clock["uncertainties"][start["cpu"]] + clock["uncertainties"][end["cpu"]]
    require(delta >= -uncertainty, f"{end['kind']} precedes {start['kind']} beyond clock uncertainty")
    return max(0, delta)


def distribution(samples, unit):
    return {**percentiles(samples), "unit": unit, "samples": samples} if samples else None


def percentiles(samples):
    if not samples:
        return None
    ordered = sorted(samples)
    return {"p50": median(ordered), "p95": ordered[ceil(0.95 * len(ordered)) - 1]}


def validate_runs(workload, configs, *, trace=False):
    expected = expected_work(workload)
    for key, config in configs.items():
        results = config["traces"] if trace else [*config["warmups"], *config["samples"]]
        if any((result["units"], result["checksum"]) != expected for result in results):
            raise RuntimeError(f"{workload['name']}: {key} disagreed with the shared workload outcome")

def combine_latencies(traces, field):
    distributions = {}
    for unit in ("tsc", "pit"):
        timings = [value for trace in traces if (result := trace[field]) is not None
                   and result["unit"] == unit for value in result["samples"]]
        if timings:
            distributions[unit] = {**percentiles(timings), "count": len(timings)}
    return distributions


def summarize(samples, traces):
    trace_metrics = ("lock-wait", "lock-hold", "root-wait")
    overlap = {}
    all_cpu_overlap = {}
    longest_ready_wait = {}
    for unit in ("tsc", "pit"):
        slices = [trace["user_slices"] for trace in traces if trace["user_slices"]["unit"] == unit]
        if slices:
            overlap[unit] = {**percentiles([sample["overlap"] for sample in slices]), "count": len(slices)}
            all_cpu_overlap[unit] = {**percentiles([sample["occupancy"][-1] for sample in slices]),
                                     "count": len(slices)}
        waits = [trace["longest_ready_wait"] for trace in traces
                 if trace["clock"]["unit"] == unit and trace["longest_ready_wait"] is not None]
        if waits:
            longest_ready_wait[unit] = max(waits)
    fault_timing = smp_fault_timing.summarize(traces)
    return {
        "units_per_million_tsc": percentiles([item["units"] * 1_000_000 / item["cycles"] for item in samples]),
        "per_run_rechecks_per_wait": percentiles([item["rechecks"] / item["waits"] for item in samples if item["waits"]]),
        "per_episode_rechecks": percentiles([event["id"] for trace in traces for event in trace["events"]
                                            if event["kind"] == "root-wait"]),
        **{field: percentiles([item[field] for item in traces if item[field]])
           for field in trace_metrics},
        **{field: percentiles([item[field] for item in samples]) for field in RESULT_FIELDS[2:]
           if field not in trace_metrics},
        "wake_latency": combine_latencies(traces, "wake_latency"),
        "queue_latency": combine_latencies(traces, "queue_latency"),
        "longest_ready_wait": longest_ready_wait,
        "syscall_latency": combine_latencies(traces, "syscall_latency"),
        "swap_blocked_latency": combine_latencies(traces, "swap_blocked_latency"),
        **({"swap_fault_timing": fault_timing} if fault_timing else {}),
        "batch_latency": combine_latencies(traces, "batch_latency"),
        "user_slice_overlap": overlap,
        "all_cpu_user_slice_overlap": all_cpu_overlap,
        "queue_lock_wait": percentiles([trace["queue_lock_wait"] for trace in traces]),
        **({"migrations": percentiles([item["migrations"] for item in samples])}
           if "migrations" in samples[0] else {}),
        **({"compute_per_million_tsc": percentiles(
            [item["compute_units"] * 1_000_000 / item["cycles"] for item in samples])}
           if "compute_units" in samples[0] else {}),
        **({"locality": {field: percentiles([item["locality"][field] for item in samples])
                         for field in LOCALITY_FIELDS}} if "locality" in samples[0] else {}),
        "futex": {field: sum(trace["futex"][field] for trace in traces)
                  for field in traces[0]["futex"]} if traces[0]["futex"] is not None else None,
    }


def relative_change(baseline, candidate):
    if baseline is None or candidate is None or baseline == 0:
        return None
    return candidate / baseline - 1


def compare_disk_service(workloads):
    locked_name, split_name = LOCKED_SWAP_SERVICE.name, "r5-poll"
    configs = workloads.get("swap", {}).get("configs", {})
    if locked_name not in configs or split_name not in configs:
        return None
    locked, split = configs[locked_name], configs[split_name]

    def metric(locked_value, split_value):
        return {"locked": locked_value, "split": split_value,
                "relative_change": relative_change(locked_value, split_value)}

    def lock_per_page(config, field):
        return median(trace[field] / trace["units"] for trace in config["traces"])

    def fault_lock_per_page(config, *fields):
        traces = config["traces"]
        if any("fault_lock" not in trace for trace in traces):
            return None
        return median(sum(trace["fault_lock"][field] for field in fields) / trace["units"] for trace in traces)

    blocked_latencies = ([], [])
    comparable_rounds = 0
    for locked_trace, split_trace in zip(locked["traces"], split["traces"], strict=True):
        pair = (locked_trace["swap_blocked_latency"], split_trace["swap_blocked_latency"])
        if all(latency and latency["unit"] == "tsc" for latency in pair):
            comparable_rounds += 1
            for samples, latency in zip(blocked_latencies, pair, strict=True):
                samples.extend(latency["samples"])
    p95 = [percentiles(samples)["p95"] if samples else None for samples in blocked_latencies]

    return {
        "locked_config": locked_name,
        "split_config": split_name,
        "trace_rounds": len(locked["traces"]),
        "comparable_tsc_rounds": comparable_rounds,
        "metrics": {
            "throughput_p50": metric(locked["summary"]["units_per_million_tsc"]["p50"],
                                     split["summary"]["units_per_million_tsc"]["p50"]),
            "lock_hold_per_page_p50": metric(lock_per_page(locked, "lock-hold"), lock_per_page(split, "lock-hold")),
            "lock_wait_per_page_p50": metric(lock_per_page(locked, "lock-wait"), lock_per_page(split, "lock-wait")),
            "ata_lock_hold_per_page_p50": metric(fault_lock_per_page(locked, "ata"),
                                                 fault_lock_per_page(split, "ata")),
            "page_fault_lock_hold_per_page_p50": metric(fault_lock_per_page(locked, "page-fault"),
                                                        fault_lock_per_page(split, "page-fault")),
            "ata_and_page_fault_lock_hold_per_page_p50": metric(fault_lock_per_page(locked, "ata", "page-fault"),
                                                                fault_lock_per_page(split, "ata", "page-fault")),
            "swap_blocked_tsc_p95": metric(*p95),
        },
    }


def compare_wait_modes(workloads, smoke):
    comparisons = {}
    for name, workload in workloads.items():
        polling = workload["configs"]["r5-poll"]["summary"]
        epoch = workload["configs"]["r5-epoch"]["summary"]
        change = {}
        for field in ("units_per_million_tsc", "per_episode_rechecks"):
            left = polling[field]["p50"] if polling[field] is not None else None
            right = epoch[field]["p50"] if epoch[field] is not None else None
            change[field] = relative_change(left, right)
        latency = "syscall_latency" if name == "same-root" else "wake_latency"
        left = polling[latency].get("tsc")
        right = epoch[latency].get("tsc")
        change["latency_p95"] = relative_change(left["p95"], right["p95"]) if left and right else None
        comparisons[name] = change
    contention = comparisons["same-root"]
    changes = [case["units_per_million_tsc"] for case in comparisons.values()]
    latency_changes = [comparisons[name]["latency_p95"] for name in ("futex", "swap", "same-root")]
    rechecks = contention["per_episode_rechecks"]
    improves = contention["units_per_million_tsc"] >= 0.05 or (
        contention["latency_p95"] is not None and contention["latency_p95"] <= -0.05
    )
    enough_data = not smoke and all(change is not None for change in [rechecks, *latency_changes])
    adopted = None
    if enough_data:
        adopted = rechecks <= -0.90 and improves and min(changes) >= -0.05 and max(latency_changes) <= 0.05
    return {"meets_thresholds": adopted, "measured_changes": comparisons}


def write_report(path, report):
    lines = [
        "# QianOS SMP performance",
        "",
        f"{report['qemu']} · {report['host']} · {report['accelerator']} · {report['profile']}",
        "",
        f"Each configuration has {report['rounds']} timed and diagnostic runs. "
        f"The {report['warmups']} recorded warmups are excluded from the percentiles.",
        "",
        "Throughput uses the timed guest interval. Latency, lock wait, same-root wait, and per-episode rechecks "
        "come from diagnostic runs. Futex and swap latency measures from Ready to user entry. "
        "Same-root latency measures PID 1's return after set_tls. TSC values are guest counter units. "
        "PIT samples use 10 ms ticks and are reported separately where clock calibration requires them. "
        "Both R5 variants publish stop epochs, so the comparison holds publication cost constant. "
        "Diagnostic locking and waiting intervals can overlap and include tracing overhead.",
    ]
    for name, workload in report["workloads"].items():
        lines.extend((
            "",
            f"## {name}",
            "",
            f"Each timed run completes {workload['units']:,} {workload['unit']}.",
            "",
            "| Configuration | Units per million TSC p50 | Latency p50 / p95 | Lock wait p50 | Root wait p50 "
            "| Root rechecks p50 | IPIs p50 |",
            "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
        ))
        for config, data in workload["configs"].items():
            summary = data["summary"]
            latency = "syscall_latency" if name == "same-root" else "wake_latency"
            latency_display = ", ".join(
                f"{metrics['p50']:g} / {metrics['p95']:g} {unit} ({metrics['count']})"
                for unit, metrics in summary[latency].items()
            ) or "—"
            wait_display = [str(summary[field]["p50"]) if summary[field] is not None else "—"
                            for field in ("lock-wait", "root-wait", "per_episode_rechecks")]
            lines.append(f"| [{config}]({data['timeline']}) | {summary['units_per_million_tsc']['p50']:.5g} "
                         f"| {latency_display} | {' | '.join(wait_display)} | {summary['ipis']['p50']:g} |")
        polling = workload["configs"]["r5-poll"]["summary"]["units_per_million_tsc"]["p50"]
        epoch = workload["configs"]["r5-epoch"]["summary"]["units_per_million_tsc"]["p50"]
        lines.extend(("", f"Epoch wait median throughput change relative to polling is {(epoch / polling - 1):+.1%}."))
        change = report["epoch_adoption"]["measured_changes"][name]
        batch = workload["configs"]["r4-batch"]["summary"]["batch_latency"]
        if batch:
            details = ", ".join(f"{item['p50']:g} / {item['p95']:g} {unit} ({item['count']})"
                                for unit, item in batch.items())
            lines.append(f"R4 early-stop wait p50 / p95 is {details}.")
        if change["per_episode_rechecks"] is not None:
            lines.append(f"Median rechecks per same-root wait changed {change['per_episode_rechecks']:+.1%}.")
        if change["latency_p95"] is not None:
            lines.append(f"Guest TSC p95 latency changed {change['latency_p95']:+.1%}.")
        lines.extend(("", "| Configuration | User-slice overlap p50 | Swap blocked p50 / p95 |",
                      "| --- | ---: | ---: |"))
        for config, data in workload["configs"].items():
            summary = data["summary"]
            overlap = ", ".join(f"{item['p50']:g} {unit} ({item['count']})"
                                for unit, item in summary["user_slice_overlap"].items())
            blocked = ", ".join(f"{item['p50']:g} / {item['p95']:g} {unit} ({item['count']})"
                                for unit, item in summary["swap_blocked_latency"].items()) or "—"
            lines.append(f"| {config} | {overlap} | {blocked} |")
        if name == "swap":
            lines.extend(("", "Swap blocked latency spans the task's fault stop through publication of Ready."))
            lines.extend(smp_fault_timing.report_rows(workload["configs"]))
        if name == "futex":
            lines.extend(("", "| Configuration | Diagnostic wake calls | Blocked and resumed | Wakes without waiter |",
                          "| --- | ---: | ---: | ---: |"))
            for config, data in workload["configs"].items():
                counts = data["summary"]["futex"]
                lines.append(f"| {config} | {counts['wake_calls']} | {counts['blocked_and_resumed']} "
                             f"| {counts['wake_calls_without_waiter']} |")
    if comparison := report.get("disk_service_comparison"):
        lines.extend((
            "",
            "## ATA service under IRQ swap-in",
            "",
            f"{comparison['locked_config']} and {comparison['split_config']} run the same kernel and guest fixture "
            "with two vCPUs and IRQ swap-in. Only the placement of ATA service relative to the runtime lock differs.",
            "Runtime lock hold and wait cover the measured scheduler workload. The scoped hold measures ATA "
            "service intervals under `RUNTIME`, including read completion publication, and page fault completion "
            "under `RUNTIME`. The combined value counts both scopes per restored page in each diagnostic run "
            "before taking the median. The latency comparison uses "
            f"{comparison['comparable_tsc_rounds']} of {comparison['trace_rounds']} diagnostic rounds "
            "with TSC samples available for both modes.",
            "",
            "| Metric | Locked | Split | Change |",
            "| --- | ---: | ---: | ---: |",
        ))
        for field, label in (
            ("throughput_p50", "Pages per million TSC units p50"),
            ("lock_hold_per_page_p50", "Runtime lock hold per page p50 (TSC)"),
            ("lock_wait_per_page_p50", "Runtime lock wait per page p50 (TSC)"),
            ("ata_lock_hold_per_page_p50", "ATA service lock hold per page p50 (TSC)"),
            ("page_fault_lock_hold_per_page_p50", "Page fault completion lock hold per page p50 (TSC)"),
            ("ata_and_page_fault_lock_hold_per_page_p50", "Combined ATA and page fault lock hold per page p50 (TSC)"),
            ("swap_blocked_tsc_p95", "Swap blocked p95 (TSC)"),
        ):
            metric = comparison["metrics"].get(field)
            if metric is None:
                continue
            locked, split = (f"{metric[mode]:.5g}" if metric[mode] is not None else "—"
                             for mode in ("locked", "split"))
            delta = metric["relative_change"]
            change = f"{delta:+.1%}" if delta is not None else "—"
            lines.append(f"| {label} | {locked} | {split} | {change} |")
    decision = report["epoch_adoption"]["meets_thresholds"]
    if decision is None:
        decision = "Adoption thresholds require the full matrix and comparable TSC latency samples."
    elif decision:
        decision = "Epoch waiting met the adoption thresholds in this run."
    else:
        decision = "Epoch waiting fell short of the adoption thresholds in this run."
    lines.extend(("", "## Epoch wait decision", "", decision))
    lines.extend(("", "[Raw samples and event streams](summary.json)", ""))
    path.write_text("\n".join(lines), encoding="utf-8")


def write_timeline(path, workload, config, sample):
    clock = sample["clock"]
    events = sample["events"]
    origin = min(event_time(event, clock) for event in events)
    end = max(event_time(event, clock) for event in events)
    span = max(1, end - origin)
    unit = "PIT ticks" if clock["unit"] == "pit" else "guest TSC units"
    title = escape(f"{workload} · {config.name}")
    rows = []
    for cpu in range(config.cpus):
        bars = []
        for interval in sample["slice_intervals"]:
            if interval["cpu"] != cpu:
                continue
            left = (interval["start"] - origin) * 100 / span
            width = (interval["end"] - interval["start"]) * 100 / span
            detail = f"PID {interval['pid']}, dispatch {interval['dispatch']}, {interval['end'] - interval['start']:,} {unit}"
            bars.append(f'<span class="slice" style="left:{left:.6f}%;width:{width:.6f}%" title="{detail}"></span>')
        for interval in sample["batch_wait_intervals"]:
            if interval["cpu"] != cpu:
                continue
            left = (interval["start"] - origin) * 100 / span
            width = (interval["end"] - interval["start"]) * 100 / span
            detail = f"Batch {interval['dispatch']} early-stop wait, {interval['end'] - interval['start']:,} {unit}"
            bars.append(f'<span class="slice batch" style="left:{left:.6f}%;width:{width:.6f}%" title="{detail}"></span>')
        for event in events:
            if event["cpu"] != cpu or event["kind"] in {"enter", "stop"}:
                continue
            left = (event_time(event, clock) - origin) * 100 / span
            detail = f"{event['kind']}, PID {event['pid']}, ID {event['id']}, value {event['value']}"
            bars.append(f'<span class="mark {event["kind"]}" style="left:{left:.6f}%" title="{detail}"></span>')
        lane = "".join(bars)
        rows.append(f'<div class="row"><strong>CPU {cpu}</strong><div class="lane">{lane}</div></div>')
    data = []
    for event in sorted(events, key=lambda item: (event_time(item, clock), item["cpu"], item["seq"])):
        cells = (event_time(event, clock) - origin, event["cpu"], event["seq"], event["kind"],
                 event["pid"], event["id"], event["value"])
        data.append("<tr>" + "".join(f"<td>{value}</td>" for value in cells) + "</tr>")
    diagram = "\n".join(rows)
    table = "\n".join(data)
    path.write_text(f"""<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<style>
body {{ font: 16px Inter, system-ui, sans-serif; color: #182333; margin: 3rem auto; max-width: 75rem; padding: 0 1rem; }}
h1 {{ font-size: 1.9rem; margin-bottom: .5rem; }}
.row, .axis {{ display: grid; grid-template-columns: 5rem 1fr; align-items: center; gap: 1rem; margin: .6rem 0; }}
.lane {{ position: relative; background: #edf1f5; height: 2.6rem; overflow: hidden; }}
.slice {{ position: absolute; top: .35rem; height: 1.1rem; background: #2462a5; min-width: 1px; }}
.mark {{ position: absolute; bottom: .35rem; height: .55rem; width: .24rem; background: #5c6876; }}
.ready {{ background: #236349; }} .root-wait {{ background: #a34525; }}
.lock, .hold {{ background: #79601b; }} .batch {{ background: #783faa; }}
.migrate {{ background: #111827; }}
.labels {{ display: flex; justify-content: space-between; font-family: "IBM Plex Mono", monospace; }}
details {{ margin-top: 2rem; }} table {{ width: 100%; border-collapse: collapse; margin-top: 1rem; }}
td, th {{ text-align: left; padding: .3rem .5rem; border-bottom: 1px solid #d5dde5; }}
td {{ font-family: "IBM Plex Mono", monospace; }}
</style>
<h1>{title}</h1>
<p>Blue bars show user execution. Purple bars show R4 batch waits. Green marks show ready tasks,
orange marks show same-root waits, gold marks show lock activity, and dark marks show migrations.</p>
{diagram}
<div class="axis"><span></span><div class="labels"><span>0</span><span>{end - origin:,} {unit}</span></div></div>
<details><summary>Recorded events ({len(events)})</summary>
<table><thead><tr><th>Time</th><th>CPU</th><th>Sequence</th><th>Event</th><th>PID</th><th>ID</th><th>Value</th></tr></thead>
<tbody>{table}</tbody></table></details>
</html>
""", encoding="utf-8")
