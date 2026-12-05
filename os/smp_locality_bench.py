"""Compare ready affinity and queue locking on QianOS."""

import json
from statistics import median

from smp_performance_test import Config, FIXTURES, percentiles, run_matrix, workloads
from smp_scaling_bench import suites as scaling_suites


def configuration(cpus, policy, lock=None):
    name = "-".join(part for part in (str(cpus), policy, lock) if part is not None)
    return Config(name, "balanced-process", cpus, "poll", policy, lock)


FOUR_CORE = (
    configuration(4, "static"),
    configuration(4, "steal"),
    configuration(4, "affinity", "shared"),
    configuration(4, "affinity", "per-cpu"),
)
SMALL_TOPOLOGIES = tuple(
    config for cpus in (1, 2)
    for config in (configuration(cpus, "static"), configuration(cpus, "affinity", "per-cpu"))
)
BASELINE, STEAL, SHARED, CANDIDATE = (config.name for config in FOUR_CORE)


def suites(smoke):
    for workload, _ in scaling_suites(smoke):
        configs = FOUR_CORE if workload.get("skewed") else FOUR_CORE + SMALL_TOPOLOGIES
        yield workload, configs

    mixed = {
        **next(item for item in workloads(smoke) if item["name"] == "futex"),
        "name": "mixed",
        "unit": "futex handoffs",
        "scaling": True,
        "fixture": FIXTURES / "mixed_locality.asm",
        "units": 8 if smoke else 500,
        "trace_units": 8,
        "compute_units": 2_000_000 if smoke else 32_000_000,
        "trace_compute_units": 2_000_000,
    }
    mixed["defines"] = (f"UNITS={mixed['units']}", f"COMPUTE_UNITS={mixed['compute_units']}")
    mixed["trace_defines"] = (
        f"UNITS={mixed['trace_units']}",
        f"COMPUTE_UNITS={mixed['trace_compute_units']}",
    )
    yield mixed, FOUR_CORE + SMALL_TOPOLOGIES


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, smoke=False):
    profile = "release" if release else "debug"
    folder = target_dir / "smp-locality" / profile
    report = run_matrix(image, profile, folder, qemu_monitor, wait_for, linker, smoke, suites(smoke))
    folder /= "smoke" if smoke else ""
    report["adoption"] = adoption(report, smoke)
    (folder / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    write_report(folder / "report.md", report)
    print(f"QEMU SMP locality: {folder / 'report.md'}")


def latency_pair(baseline, candidate, required_rounds):
    pairs = list(zip(baseline["traces"], candidate["traces"], strict=True))
    comparable = [
        (before["wake_latency"]["samples"], after["wake_latency"]["samples"])
        for before, after in pairs
        if before["clock"]["unit"] == after["clock"]["unit"] == "tsc"
        and before["wake_latency"] is not None and after["wake_latency"] is not None
    ]
    if len(comparable) < required_rounds:
        return None, None
    before = percentiles([sample for left, _ in comparable for sample in left])
    after = percentiles([sample for _, right in comparable for sample in right])
    return before["p95"], after["p95"]


def adoption(report, smoke):
    workloads = report["workloads"]
    gates = []

    def gate(name, actual, baseline, factor, lower_bound):
        target = None if baseline is None else baseline * factor
        if actual is None or target is None:
            passed = None
        else:
            passed = actual >= target if lower_bound else actual <= target
        gates.append({"name": name, "actual": actual, "target": target,
                      "comparison": ">=" if lower_bound else "<=", "passed": passed})

    def median_value(workload, policy, key):
        value = workloads[workload]["configs"][policy]["summary"].get(key)
        return None if value is None else value["p50"]

    for workload, baseline, factor in (
        ("compute-skew", STEAL, 0.90), ("compute-skew", BASELINE, 1.80),
        ("futex", BASELINE, 0.95), ("compute", BASELINE, 0.95), ("swap", BASELINE, 0.95),
    ):
        key = "units_per_million_tsc"
        gate(f"{workload} throughput vs {baseline}", median_value(workload, CANDIDATE, key),
             median_value(workload, baseline, key), factor, True)

    for workload in ("futex", "mixed"):
        configs = workloads[workload]["configs"]
        baseline, candidate = latency_pair(configs[BASELINE], configs[CANDIDATE], report["rounds"])
        gate(f"{workload} ready-to-run p95 vs {BASELINE}", candidate, baseline, 1.10, False)

    gate("futex IPI count vs static", median_value("futex", CANDIDATE, "ipis"),
         median_value("futex", BASELINE, "ipis"), 2, False)
    gate("futex migration count vs steal", median_value("futex", CANDIDATE, "migrations"),
         median_value("futex", STEAL, "migrations"), 0.25, False)
    gate("mixed compute throughput vs steal", median_value("mixed", CANDIDATE, "compute_per_million_tsc"),
         median_value("mixed", STEAL, "compute_per_million_tsc"), 0.90, True)

    configs = workloads["mixed"]["configs"]
    traces = [configs[policy]["traces"] for policy in (SHARED, CANDIDATE)]
    shared_wait, candidate_wait = (
        median(sample["lock-wait"] / sample["units"] for sample in samples) for samples in traces
    )
    gates.append({"name": "mixed runtime-lock wait per handoff vs affinity shared",
                  "actual": candidate_wait, "target": shared_wait,
                  "comparison": "<", "passed": candidate_wait < shared_wait})
    if smoke:
        decision = "smoke"
    elif any(gate["passed"] is False for gate in gates):
        decision = "keep-explicit"
    elif any(gate["passed"] is None for gate in gates):
        decision = "inconclusive"
    else:
        decision = "eligible"
    return {"decision": decision, "gates": gates}


def write_report(path, report):
    lines = [
        "# QianOS SMP locality",
        "",
        f"{report['qemu']} · {report['host']} · {report['accelerator']} · {report['profile']}",
        "",
        f"Each configuration retained {report['rounds']} measured runs and {report['rounds']} diagnostic runs.",
        "Throughput uses the whole measured window. Mixed compute and futex rates use that same interval.",
        "Latency and lock timings come from diagnostic runs. Blocked-task latency starts when a blocked task "
        "becomes ready and ends at its next user entry. The queue latency uses enqueue and matching user-entry "
        "events from affinity policies. TSC values are guest ticks. Uncalibrated samples use 10 ms PIT ticks.",
        "Lock timings are per-run totals in guest TSC ticks. The snapshot cost includes acquiring reader "
        "queue locks and copying entries.",
    ]
    for name, workload in report["workloads"].items():
        lines.extend((
            "",
            f"## {name}",
            "",
            f"Each measured run completes {workload['units']:,} {workload['unit']}.",
        ))
        if "compute_units" in workload:
            lines.append(f"It also completes {workload['compute_units']:,} integer operations.")
        lines.extend((
            "",
            "| Configuration | Units per million TSC p50 | Mixed compute rate p50 | "
            "Blocked-task ready to user entry p50 / p95 / max | Enqueue to user entry p50 / p95 / max | "
            "Runtime wait / hold p50 | Queue snapshot cost p50 | IPIs / migrations p50 |",
            "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
        ))
        for name, config in workload["configs"].items():
            summary = config["summary"]
            compute_rate = summary.get("compute_per_million_tsc", {}).get("p50")
            wake = format_diagnostic_latency(config["traces"], "wake_latency")
            queue = format_diagnostic_latency(config["traces"], "queue_latency")
            lines.append(
                f"| [{name}]({config['timeline']}) | {display(summary['units_per_million_tsc']['p50'])} | "
                f"{display(compute_rate)} | {wake} | {queue} | "
                f"{display((summary['lock-wait'] or {}).get('p50'))} / "
                f"{display((summary['lock-hold'] or {}).get('p50'))} | "
                f"{display(summary['queue_lock_wait']['p50'])} | "
                f"{display(summary['ipis']['p50'])} / {display(summary['migrations']['p50'])} |"
            )
        locality = [(name, config["summary"]["locality"]) for name, config in workload["configs"].items()
                    if "locality" in config["summary"]]
        if locality:
            lines.extend(("", "| Configuration | Queued | Notifications | Coalesced | Empty wakes | Steal attempts |",
                          "| --- | ---: | ---: | ---: | ---: | ---: |"))
            for name, counters in locality:
                values = [display(stat["p50"]) for stat in counters.values()]
                lines.append(f"| {name} | {' | '.join(values)} |")

    decision = report["adoption"]
    lines.extend(("", "## Four-core adoption", ""))
    lines.append({
        "smoke": "Smoke results cover execution and report generation. Adoption uses the full matrix.",
        "eligible": "The four-core per-CPU affinity configuration met all measured conditions.",
        "inconclusive": "The four-core adoption evidence is incomplete.",
        "keep-explicit": "Affinity remains an explicit option because one or more adoption conditions failed.",
    }[decision["decision"]])
    lines.extend(("", "| Condition | Actual | Required | Status |", "| --- | ---: | ---: | --- |"))
    for gate in decision["gates"]:
        status = "pass" if gate["passed"] else "fail" if gate["passed"] is False else "insufficient data"
        lines.append(f"| {gate['name']} | {display(gate['actual'])} | "
                     f"{gate['comparison']} {display(gate['target'])} | {status} |")
    lines.extend(("", "[Raw samples and event streams](summary.json)", ""))
    path.write_text("\n".join(lines), encoding="utf-8")


def format_diagnostic_latency(traces, key):
    parts = []
    for unit in ("tsc", "pit"):
        samples = [
            value for trace in traces if (latency := trace.get(key)) and latency["unit"] == unit
            for value in latency["samples"]
        ]
        if samples:
            bounds = percentiles(samples)
            parts.append(f"{bounds['p50']:g} / {bounds['p95']:g} / {max(samples):g} {unit} ({len(samples)} samples)")
    return "<br>".join(parts) or "—"


def display(value):
    return "—" if value is None else f"{value:.5g}"
