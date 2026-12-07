"""Compare historical R7 scheduling and R12 affinity on the shared mixed workload."""

import argparse
from contextlib import nullcontext
from dataclasses import replace
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess

import build
from smp_locality_bench import latency_pair, suites
from smp_performance_test import Config, FIXTURES, event_time, percentiles, run_matrix
from smp_r12_baseline import ROOT, build_kernel, historical_checkout


R7 = "66de4ed38818c318197c399aa6f4613e78f36123"
STATIC = Config("r7-static", "balanced-process", 4, "poll", "static")
STEAL = Config("r7-steal", "balanced-process", 4, "poll", "steal")
AFFINITY = Config("r12-affinity", "balanced-process", 4, "poll", "affinity", "per-cpu")
CONFIGS = (STATIC, STEAL, AFFINITY)
PREFER_HOME = replace(AFFINITY, name="prefer-home", affinity_futex="prefer-home")
BUSY_HOME = replace(AFFINITY, name="busy-home", affinity_futex="busy-home")
PLACEMENTS = (PREFER_HOME, BUSY_HOME)
BLOCKING_CONFIGS = (*CONFIGS, BUSY_HOME)
RECEIVERS = (2, 3, 4, 5)


def verify_blocking_wakes(report, rounds_per_direction):
    for name, config in report["workloads"]["mixed"]["configs"].items():
        samples = {pid: [] for pid in RECEIVERS}
        for index, trace in enumerate(config["traces"], 1):
            events = trace["events"]
            ready = {(event["pid"], event["value"]): event for event in events if event["kind"] == "ready"}
            entries = {(event["cpu"], event["pid"], event["id"]): event
                       for event in events if event["kind"] == "enter"}
            counts = dict.fromkeys(RECEIVERS, 0)
            resumed = set()
            clock = trace["clock"]
            for resume in (event for event in events if event["kind"] == "resume"):
                pid = resume["pid"]
                key = (pid, resume["value"])
                start = ready.get(key)
                entry = entries.get((resume["cpu"], pid, resume["id"]))
                if pid not in counts or start is None or entry is None or key in resumed:
                    raise RuntimeError(f"{name} diagnostic {index}: unexpected blocked resume for PID {pid}")
                resumed.add(key)
                counts[pid] += 1
                if clock["unit"] == "tsc":
                    samples[pid].append(max(0, event_time(entry, clock) - event_time(start, clock)))
            if ready.keys() != resumed or any(count != rounds_per_direction for count in counts.values()):
                raise RuntimeError(f"{name} diagnostic {index}: expected {rounds_per_direction} wakes for each "
                                   f"PID {RECEIVERS}, got {counts}")
            trace["blocking_wakes_by_pid"] = counts
        config["blocking_wakes_by_pid"] = {
            pid: {"tsc_samples": len(values), "tsc": percentiles(values)} for pid, values in samples.items()
        }


def compare(report, smoke, *, candidate=AFFINITY):
    configs = report["workloads"]["mixed"]["configs"]
    static, steal, affinity = (configs[config.name] for config in (STATIC, STEAL, candidate))
    comparable = sum(
        before["clock"]["unit"] == after["clock"]["unit"] == "tsc"
        and before["wake_latency"] is not None and after["wake_latency"] is not None
        for before, after in zip(static["traces"], affinity["traces"], strict=True)
    )
    static_p95, affinity_p95 = latency_pair(static, affinity, 1)
    steal_rate, affinity_rate = (
        config["summary"]["compute_per_million_tsc"]["p50"] for config in (steal, affinity)
    )
    throughput_ratio = affinity_rate / steal_rate
    latency_ratio = affinity_p95 / static_p95 if static_p95 else None
    return {
        "compute": {
            "baseline": steal_rate,
            "r12": affinity_rate,
            "ratio": throughput_ratio,
            "minimum_ratio": 0.90,
            "passed": None if smoke else throughput_ratio >= 0.90,
        },
        "futex": {
            "baseline": static_p95,
            "r12": affinity_p95,
            "ratio": latency_ratio,
            "maximum_ratio": 1.25,
            "comparable_tsc_rounds": comparable,
            "passed": (
                None if smoke or comparable != report["rounds"] or latency_ratio is None
                else latency_ratio <= 1.25
            ),
        },
    }


def compare_futex_placement(report):
    configs = report["workloads"]["mixed"]["configs"]
    control, candidate = (configs[config.name] for config in PLACEMENTS)
    placement = {}
    for config in (control, candidate):
        mode = config["affinity_futex"]
        early_steals = sum(event["kind"] == "early-futex-steal"
                           for trace in config["traces"] for event in trace["events"])
        if mode == PREFER_HOME.affinity_futex and early_steals:
            raise RuntimeError("prefer-home recorded an early futex steal")
        placement[mode] = {
            "compute_per_million_tsc_p50": config["summary"]["compute_per_million_tsc"]["p50"],
            "early_futex_steals": early_steals,
            "migrations_p50": config["summary"]["migrations"]["p50"],
        }
    before, after = latency_pair(control, candidate, 1)
    placement[PREFER_HOME.name]["futex_p95_tsc"] = before
    placement[BUSY_HOME.name]["futex_p95_tsc"] = after
    comparable = sum(
        before["clock"]["unit"] == after["clock"]["unit"] == "tsc"
        and before["wake_latency"] is not None and after["wake_latency"] is not None
        for before, after in zip(control["traces"], candidate["traces"], strict=True)
    )
    return {"comparable_tsc_rounds": comparable, "modes": placement}


def benchmark(historical, folder, profile, objcopy, linker, smoke, *, require_blocking=False,
              compare_placement=False):
    workload = next(workload for workload, _ in suites(smoke) if workload["name"] == "mixed")
    require_blocking = require_blocking or compare_placement
    if require_blocking:
        # Each exchange traces two guaranteed waits and can also retry wakes.
        trace_units = 4
        workload.update(fixture=FIXTURES / "mixed_blocking.asm", trace_units=trace_units,
                        trace_defines=(f"UNITS={trace_units}", f"COMPUTE_UNITS={workload['trace_compute_units']}"))
    builds = {
        "balanced-process-poll-static": historical,
        "balanced-process-poll-steal": historical,
        "balanced-process-poll-affinity-per-cpu": ROOT,
        "balanced-process-poll-affinity-per-cpu-prefer-home": ROOT,
        "balanced-process-poll-affinity-per-cpu-busy-home": ROOT,
    }
    hashes = {}

    def build_image(archive):
        policy = archive.stem.rsplit("-", 1)[0]
        repo = builds[policy]
        target = folder / ("build-r7" if repo == historical else "build-r12")
        image = build_kernel(repo, archive, target, objcopy, profile)
        hashes[archive.stem] = {
            "archive_sha256": sha256(archive.read_bytes()).hexdigest(),
            "image_sha256": sha256(image.read_bytes()).hexdigest(),
        }
        return image

    configurations = CONFIGS
    if compare_placement:
        configurations = PLACEMENTS
    elif require_blocking:
        configurations = BLOCKING_CONFIGS
    report = run_matrix(
        build_image, profile, folder, build.qemu_monitor, build.wait_for, linker, smoke,
        ((workload, configurations),),
    )
    report["builds"] = hashes
    report["require_blocking"] = require_blocking
    if require_blocking:
        verify_blocking_wakes(report, workload["trace_units"])
    if compare_placement:
        report["futex_placement"] = compare_futex_placement(report)
    else:
        report["historical_comparison"] = compare(report, smoke)
        if require_blocking:
            report["busy_home_historical_comparison"] = compare(report, smoke, candidate=BUSY_HOME)
    return report


def display(value):
    return "—" if value is None else f"{value:.5g}"


def status(gate, smoke):
    if smoke:
        return "smoke"
    if gate["passed"] is None:
        return "insufficient data"
    return "pass" if gate["passed"] else "fail"


def gate_table(comparison, candidate, smoke):
    compute, futex = comparison["compute"], comparison["futex"]
    return [
        f"| Condition | Historical R7 | {candidate} | R12/R7 | Required | Status |",
        "| --- | ---: | ---: | ---: | ---: | --- |",
        f"| Compute rate p50 vs steal | {display(compute['baseline'])} | {display(compute['r12'])} | "
        f"{display(compute['ratio'])} | ≥ {compute['minimum_ratio']:.2f} | {status(compute, smoke)} |",
        f"| Futex ready-to-user p95 vs static | {display(futex['baseline'])} | {display(futex['r12'])} | "
        f"{display(futex['ratio'])} | ≤ {futex['maximum_ratio']:.2f} | {status(futex, smoke)} |",
    ]


def write_report(folder, report, smoke):
    workload = report["workloads"]["mixed"]
    comparison = report["historical_comparison"]
    futex = comparison["futex"]
    blocking = report.get("require_blocking", False)
    exchanges = "two-way futex exchanges" if blocking else "futex handoffs"
    lines = [
        "# R7 and R12 mixed workload",
        "",
        f"{report['qemu']} · {report['accelerator']} · {report['profile']}",
        "",
        f"The historical kernel is `{R7}`. The R12 kernel starts from `{report['r12']['head']}`.",
        "The guest ELF is shared across policies within each phase. The initramfs policy entries "
        "select R7 static, R7 steal, or R12 per-CPU affinity. All runs use four vCPUs and 32 MiB RAM.",
        f"Each configuration retained {report['rounds']} timed runs completing {workload['units']} {exchanges} "
        f"and {workload['compute_units']} integer operations per run. It also retained "
        f"{report['rounds']} diagnostic runs completing {workload['trace_units']} {exchanges} per run.",
        "The compute rate divides completed operations by the full measured window in million guest TSC units. "
        "Futex p95 spans the time from Ready through the next user entry, using paired diagnostic runs "
        f"with guest TSC calibration for both kernels ({futex['comparable_tsc_rounds']}/{report['rounds']} pairs).",
        "",
        *gate_table(comparison, "R12 affinity", smoke),
    ]
    if busy_home := report.get("busy_home_historical_comparison"):
        pairs = busy_home["futex"]["comparable_tsc_rounds"]
        lines.extend((
            "",
            "## R12 busy-home against R7",
            "",
            f"The `busy-home` policy follows the same work count and compares futex latency using "
            f"{pairs}/{report['rounds']} diagnostic run pairs with validated guest TSC alignment.",
            "",
            *gate_table(busy_home, "R12 busy-home", smoke),
        ))
    if blocking:
        lines.extend((
            "",
            "Each direction waits on a zero-valued futex. The peer retries until it wakes the queued waiter. "
            "All four endpoints must contribute exactly the same number of Ready-to-user samples. "
            "The five child address spaces stay alive through the mixed workload.",
            "",
            "| Configuration | Woken PID | TSC samples | Ready-to-user p95 (TSC) |",
            "| --- | ---: | ---: | ---: |",
        ))
        for name, config in workload["configs"].items():
            for pid, metrics in config["blocking_wakes_by_pid"].items():
                p95 = metrics["tsc"]["p95"] if metrics["tsc"] else None
                lines.append(f"| {name} | {pid} | {metrics['tsc_samples']} | {display(p95)} |")
    lines.extend(("", "[Build identities, raw samples and event streams](summary.json)", ""))
    (folder / "report.md").write_text("\n".join(lines), encoding="utf-8")


def write_placement_report(folder, report):
    workload = report["workloads"]["mixed"]
    placement = report["futex_placement"]
    lines = [
        "# QianOS futex wake placement",
        "",
        f"{report['qemu']} · {report['accelerator']} · {report['profile']}",
        "",
        f"Both policies use the same QianOS source tree at `{report['r12']['head']}`, the same guest ELF, "
        "four vCPUs and 32 MiB RAM. The initramfs selects futex wake placement.",
        "`busy-home` allows an idle peer to take a newly woken untimed futex waiter while a different address "
        "space occupies its home CPU. Each diagnostic boot verifies the same wake count for PIDs 2–5.",
        f"Each of {report['rounds']} timed runs completes {workload['units']} exchanges and "
        f"{workload['compute_units']} integer operations. Each diagnostic run completes {workload['trace_units']} exchanges.",
        f"The latency p95 uses {placement['comparable_tsc_rounds']}/{report['rounds']} diagnostic run pairs "
        "with validated guest TSC alignment. Early steals count remote "
        "dispatches observed while the task was still in the two-tick affinity window and its home was still occupied.",
        "",
        "| Policy | Compute per million TSC p50 | Futex Ready-to-user p95 (TSC) | Migrations p50 | Early futex steals in traces |",
        "| --- | ---: | ---: | ---: | ---: |",
    ]
    for name, row in placement["modes"].items():
        lines.append(f"| {name} | {display(row['compute_per_million_tsc_p50'])} | {display(row['futex_p95_tsc'])} | "
                     f"{display(row['migrations_p50'])} | {row['early_futex_steals']} |")
    lines.extend(("", "[Build identities, raw samples and event streams](summary.json)", ""))
    (folder / "report.md").write_text("\n".join(lines), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", action="store_true", help="build optimized kernels")
    parser.add_argument("--smoke", action="store_true", help="run a short sample for each policy")
    parser.add_argument("--require-blocking", action="store_true", help="require an actual waiter in both directions")
    parser.add_argument("--compare-futex-placement", action="store_true",
                        help="compare both affinity modes in the current build with actual futex waits")
    parser.add_argument("--output", type=Path, help="directory for logs, boot images, and reports")
    args = parser.parse_args()
    profile = "release" if args.release else "debug"
    require_blocking = args.require_blocking or args.compare_futex_placement
    experiment = "smp-r12-mixed-blocking-busy-home" if require_blocking else "smp-r12-mixed-baseline"
    if args.compare_futex_placement:
        experiment = "smp-r12-futex-placement"
    default = build.TARGET_DIR / experiment / profile
    folder = (args.output or default).resolve()
    objcopy = build.check(require_qemu=True)
    linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
    if not linker.is_file():
        raise RuntimeError(f"Rust ELF linker not found: {linker}")
    revision = build.capture("git", "rev-parse", "HEAD")
    current_diff = subprocess.check_output(["git", "diff", "--binary", "HEAD", "--"], cwd=ROOT)
    checkout = nullcontext() if args.compare_futex_placement else historical_checkout(R7)
    with checkout as historical:
        report = benchmark(historical, folder, profile, objcopy, linker, args.smoke,
                           require_blocking=require_blocking, compare_placement=args.compare_futex_placement)
    if not args.compare_futex_placement:
        report["r7"] = {"revision": R7}
    report["r12"] = {"head": revision, "tracked_diff_sha256": sha256(current_diff).hexdigest()}
    output = folder / "smoke" if args.smoke else folder
    (output / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if args.compare_futex_placement:
        write_placement_report(output, report)
    else:
        write_report(output, report, args.smoke)
    print(f"QEMU R7/R12: {output / 'report.md'}")


if __name__ == "__main__":
    main()
