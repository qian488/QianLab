"""Measure QianOS four-core scaling and the cost of moving ready tasks."""

import json

from smp_performance_test import Config, FIXTURES, run_matrix, workloads


STATIC_FOUR = Config("r7-four-static", "balanced-process", 4, "poll", "static")
STEAL_FOUR = Config("r7-four-steal", "balanced-process", 4, "poll", "steal")
CONFIGURATIONS = (
    Config("r6-two", "concurrent-process", 2, "poll"),
    Config("r7-two-static", "balanced-process", 2, "poll", "static"),
    STATIC_FOUR,
    STEAL_FOUR,
)


def suites(smoke):
    inputs = {workload["name"]: workload for workload in workloads(smoke)}
    compute = {
        **inputs["compute"],
        "scaling": True,
        "workers": 4,
        "fixture": FIXTURES / "compute_four.asm",
        "units": 2_000_000 if smoke else 8_000_000,
        "trace_units": 2_000_000,
    }
    compute["defines"] = (f"UNITS={compute['units']}",)
    compute["trace_defines"] = (f"UNITS={compute['trace_units']}",)
    yield compute, CONFIGURATIONS
    yield {**compute, "name": "compute-skew", "skewed": True}, (STATIC_FOUR, STEAL_FOUR)
    for name in ("futex", "swap"):
        yield {**inputs[name], "scaling": True}, CONFIGURATIONS


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, smoke=False):
    profile = "release" if release else "debug"
    folder = target_dir / "smp-scaling-bench" / profile
    report = run_matrix(image, profile, folder, qemu_monitor, wait_for, linker, smoke, suites(smoke))
    folder /= "smoke" if smoke else ""
    report["scaling"] = {
        "balanced_four_over_two": compare(report, "compute", "r7-two-static", "r7-four-static"),
        "skewed_steal_over_static": compare(report, "compute-skew", "r7-four-static", "r7-four-steal"),
    }
    (folder / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    write_report(folder / "report.md", report)
    print(f"QEMU SMP scaling: {folder / 'report.md'}")


def compare(report, workload, baseline, candidate):
    configurations = report["workloads"][workload]["configs"]
    before = configurations[baseline]["summary"]["units_per_million_tsc"]["p50"]
    after = configurations[candidate]["summary"]["units_per_million_tsc"]["p50"]
    return after / before


def format_latency(by_unit):
    return "; ".join(f"{bounds['p50']:g} / {bounds['p95']:g} {unit} ({bounds['count']} samples)"
                     for unit, bounds in by_unit.items()) or "—"


def write_report(path, report):
    lines = [
        "# QianOS SMP scaling",
        "",
        f"{report['qemu']} · {report['host']} · {report['accelerator']} · {report['profile']}",
        "",
        f"Each configuration retains {report['rounds']} timed and diagnostic runs. "
        f"The {report['warmups']} recorded warmups are excluded from the percentiles.",
        "TSC values are guest counter units. PIT samples use 10 ms ticks. "
        "Lock and user-slice measures come from diagnostic runs. "
        "All-CPU overlap measures time spent executing userspace simultaneously on every vCPU.",
        "",
        f"Balanced compute throughput reached {report['scaling']['balanced_four_over_two']:.2f}× "
        "at four CPUs versus two.",
        f"Skewed compute throughput reached {report['scaling']['skewed_steal_over_static']:.2f}× "
        "with ready-task stealing versus static placement.",
    ]
    for name, workload in report["workloads"].items():
        lines.extend((
            "",
            f"## {name}",
            "",
            f"Each timed run completes {workload['units']:,} {workload['unit']}.",
            "",
            "| Configuration | Units per million TSC p50 | Ready to user p50 / p95 | "
            "Lock wait p50 (TSC) | Migrations p50 | IPIs p50 | All-CPU overlap p50 |",
            "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
        ))
        for configuration, data in workload["configs"].items():
            summary = data["summary"]
            throughput = summary["units_per_million_tsc"]["p50"]
            lock_wait = summary["lock-wait"]
            migrations = summary.get("migrations")
            overlap = ", ".join(f"{stats['p50']:g} {unit}"
                                for unit, stats in summary["all_cpu_user_slice_overlap"].items())
            lines.append(
                f"| [{configuration}]({data['timeline']}) | {throughput:.5g} | "
                f"{format_latency(summary['wake_latency'])} | "
                f"{lock_wait['p50'] if lock_wait else 0:g} | "
                f"{migrations['p50'] if migrations else 0:g} | {summary['ipis']['p50']:g} | {overlap} |"
            )
    lines.extend(("", "[Raw samples and event streams](summary.json)", ""))
    path.write_text("\n".join(lines), encoding="utf-8")
