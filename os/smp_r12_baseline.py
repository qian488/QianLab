"""Compare R12 IRQ swap-in against a measurement-only build of historical R11."""

import argparse
from contextlib import contextmanager
from dataclasses import replace
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import shutil
from statistics import median
import subprocess
import sys
import tempfile

import build
import fs_test
import smp_fault_timing
import smp_performance_test as perf


R11 = "136cc487db7f0a644469e644a82e8b4250b5ec6c"
ROOT = build.HERE.parent
CONFIGS = tuple(perf.Config(name, "concurrent-process", 2, "poll") for name in ("r11", "r12"))
HOLD_COUNTERS = """static ATA_LOCK_HOLD: AtomicU64 = AtomicU64::new(0);
static FAULT_LOCK_HOLD: AtomicU64 = AtomicU64::new(0);
static FIRST_SWAP_ATA_HOLD: AtomicU64 = AtomicU64::new(0);
static FIRST_SWAP_FAULT_HOLD: AtomicU64 = AtomicU64::new(0);
static FIRST_SWAP_COUNT: AtomicU64 = AtomicU64::new(0);
"""
HOLD_SCOPE = """fn hold_timestamp() -> Option<u64> {
    (SCOPED_HOLD.load(Ordering::Relaxed) && running()).then(timestamp)
}

pub(crate) struct RuntimeHold {
    start: Option<u64>,
    total: &'static AtomicU64,
}

impl RuntimeHold {
    pub(crate) fn disk() -> Self {
        Self {
            start: hold_timestamp(),
            total: &ATA_LOCK_HOLD,
        }
    }

    pub(crate) fn fault(is_page_fault: bool) -> Self {
        Self {
            start: if is_page_fault {
                hold_timestamp()
            } else {
                None
            },
            total: &FAULT_LOCK_HOLD,
        }
    }
}

impl Drop for RuntimeHold {
    fn drop(&mut self) {
        if let Some(start) = self.start.filter(|_| running()) {
            let elapsed = timestamp().saturating_sub(start);
            let previous = self.total.fetch_add(elapsed, Ordering::Relaxed);
            if SUSTAINED_HOLD.load(Ordering::Relaxed)
                && core::ptr::eq(self.total, &ATA_LOCK_HOLD)
                && FIRST_SWAP_COUNT.load(Ordering::Relaxed) == 0
            {
                let swaps = SWAPS.load(Ordering::Relaxed);
                if swaps != 0 {
                    // RUNTIME is still held, so both cumulative totals use the same boundary.
                    FIRST_SWAP_ATA_HOLD.store(previous + elapsed, Ordering::Relaxed);
                    FIRST_SWAP_FAULT_HOLD
                        .store(FAULT_LOCK_HOLD.load(Ordering::Relaxed), Ordering::Relaxed);
                    FIRST_SWAP_COUNT.store(swaps, Ordering::Relaxed);
                }
            }
        }
    }
}

"""
HOLD_REPORT = """    if SCOPED_HOLD.load(Ordering::Relaxed) {
        writeln!(
            Serial,
            "smp-perf: fault-lock ata={} page-fault={}",
            read(&ATA_LOCK_HOLD),
            read(&FAULT_LOCK_HOLD)
        )
        .ok();
    }
    if SUSTAINED_HOLD.load(Ordering::Relaxed) {
        writeln!(
            Serial,
            "smp-perf: fault-lock-first-swap ata={} page-fault={} swaps={}",
            read(&FIRST_SWAP_ATA_HOLD),
            read(&FIRST_SWAP_FAULT_HOLD),
            read(&FIRST_SWAP_COUNT)
        )
        .ok();
    }
"""
BUILD_KERNEL = """from pathlib import Path
import sys
import build

archive, target, objcopy, profile = sys.argv[1:]
build.TARGET_DIR = Path(target)
build.build(profile == "release", Path(objcopy), initramfs=Path(archive),
            smp_scheduler_lab=True, smp_performance_lab=True)
"""


def insert_once(text, anchor, addition):
    if text.count(anchor) != 1:
        raise RuntimeError(f"unexpected R11 source around {anchor!r}")
    return text.replace(anchor, addition + anchor, 1)


def instrument(repo):
    performance = repo / "os/src/smp/performance.rs"
    text = performance.read_text(encoding="utf-8")
    text = insert_once(text, "static RUNNING:", """static SCOPED_HOLD: AtomicBool = AtomicBool::new(false);
static SUSTAINED_HOLD: AtomicBool = AtomicBool::new(false);
""")
    text = insert_once(text, '        b"trace" => {', """        b"timed-hold" => SCOPED_HOLD.store(true, Ordering::Relaxed),
        b"timed-hold-sustained" => {
            SCOPED_HOLD.store(true, Ordering::Relaxed);
            SUSTAINED_HOLD.store(true, Ordering::Relaxed);
        }
""")
    text = insert_once(text, "            TRACE.store(true, Ordering::Relaxed);\n",
                       "            SCOPED_HOLD.store(true, Ordering::Relaxed);\n")
    text = insert_once(text, "static ROOT_WAIT:", HOLD_COUNTERS)
    text = insert_once(text, "pub(crate) fn root_wait(", HOLD_SCOPE)
    text = insert_once(text, "    let cpus = CPUS.load(Ordering::Relaxed) as usize;\n", HOLD_REPORT)
    performance.write_text(text, encoding="utf-8", newline="\n")

    concurrent = repo / "os/src/process/concurrent.rs"
    text = concurrent.read_text(encoding="utf-8")
    text = insert_once(text, "        let range_observer =", """        #[cfg(smp_performance_lab)]
        let fault_hold = performance::RuntimeHold::fault(result.page_fault().is_some());
""")
    text = insert_once(text, "        if range_observer {", """        #[cfg(smp_performance_lab)]
        drop(fault_hold);
""")
    disk = "            processes.service_disk(&mut self.memory);\n"
    text = insert_once(text, disk, """            #[cfg(smp_performance_lab)]
            let _hold = performance::RuntimeHold::disk();
""")
    text = insert_once(text, "            while let Some((index, outcome))", """            #[cfg(smp_performance_lab)]
            drop(_hold);
""")
    concurrent.write_text(text, encoding="utf-8", newline="\n")


@contextmanager
def historical_checkout(revision):
    with tempfile.TemporaryDirectory(prefix=f"qian-{revision[:7]}-") as temporary:
        parent = Path(temporary).resolve()
        repo = parent / "source"
        subprocess.run(["git", "worktree", "add", "--detach", str(repo), revision], cwd=ROOT, check=True)
        try:
            yield repo
        finally:
            if repo.resolve().parent != parent:
                raise RuntimeError(f"unexpected historical worktree location {repo}")
            subprocess.run(["git", "worktree", "remove", "--force", str(repo)], cwd=ROOT, check=True)


def build_kernel(repo, archive, target, objcopy, profile):
    subprocess.run(
        [sys.executable, "-c", BUILD_KERNEL, str(archive), str(target), str(objcopy), profile],
        cwd=repo / "os", check=True,
    )
    return target / "smp-scheduler.img"


def build_pair(repo, case, phase, program, workload, objcopy, profile, candidate):
    current_boot = perf.build_boot(
        lambda archive: build_kernel(ROOT, archive, case / "build-r12", objcopy, profile),
        case, program, candidate, phase, workload,
    )
    archive = current_boot.with_suffix(".cpio")
    historical_boot = case / f"r11-{phase}.img"
    historical_image = build_kernel(repo, archive, repo / "os/target", objcopy, profile)
    shutil.copyfile(historical_image, historical_boot)
    return (historical_boot, current_boot), sha256(archive.read_bytes()).hexdigest()


def run_pairs(boots, case, phase, rounds, workload, profile, candidate):
    configs = (CONFIGS[0], candidate)
    for index in range(rounds):
        order = (0, 1) if index % 2 == 0 else (1, 0)
        for position, choice in enumerate(order, 1):
            config = configs[choice]
            name = f"{config.name}-{phase}-{index + 1:02}"
            print(f"QEMU R11/R12: {name}", flush=True)
            trace = phase == "trace"
            sample = perf.run_case(
                boots[choice], case, name, config, workload, profile,
                build.qemu_monitor, build.wait_for, trace=trace,
            )
            expected_service = None if choice == 0 else (candidate.disk_service or "split")
            if sample.get("disk_service") != expected_service:
                raise RuntimeError(f"{name}: unexpected ATA service mode")
            measure_holds = trace or phase in ("timed-hold", "timed-hold-sustained")
            if measure_holds and (
                not sample.get("fault_lock") or min(sample["fault_lock"].values()) <= 0
            ):
                raise RuntimeError(f"{name}: missing scoped ATA and fault lock measurements")
            if not measure_holds and "fault_lock" in sample:
                raise RuntimeError(f"{name}: unexpected aggregate hold measurements")
            if ("first_swap_hold" in sample) != (phase == "timed-hold-sustained"):
                raise RuntimeError(f"{name}: unexpected or missing first swap hold measurements")
            sample["round"] = index + 1
            sample["position"] = position
            yield config.name, sample


def run_timed_hold_study(boots, case, phase, rounds, workload, profile, configs, candidate):
    for config, image in zip(configs.values(), boots, strict=True):
        config["timed_hold_image_sha256"] = sha256(image.read_bytes()).hexdigest()
        config["timed_hold_samples"] = []
    for name, sample in run_pairs(boots, case, phase, rounds, workload, profile, candidate):
        configs[name]["timed_hold_samples"].append(sample)

    def compare_holds(measure):
        metrics = {}
        for label, counters in (
            ("ata", ("ata",)),
            ("page-fault", ("page-fault",)),
            ("combined", ("ata", "page-fault")),
        ):
            before, after = (
                median(measure(sample, counters) for sample in config["timed_hold_samples"])
                for config in (configs["r11"], configs["r12"])
            )
            metrics[label] = {
                "r11": before, "r12": after, "relative_change": perf.relative_change(before, after),
            }
        return metrics

    measured = {
        "rounds": rounds,
        "units": workload["units"],
        "metrics": compare_holds(
            lambda sample, counters: sum(sample["fault_lock"][counter] for counter in counters) / sample["units"]
        ),
    }
    if phase == "timed-hold-sustained":
        measured["first_swap"] = compare_holds(
            lambda sample, counters: sum(sample["first_swap_hold"][counter] for counter in counters)
        )
        measured["remaining_swaps"] = compare_holds(
            lambda sample, counters: sum(
                sample["fault_lock"][counter] - sample["first_swap_hold"][counter]
                for counter in counters
            ) / (sample["units"] - 1)
        )
    return measured


def benchmark(repo, folder, objcopy, linker, profile, smoke, timed_hold=None, disk_service="split"):
    workload = next(item for item in perf.workloads(smoke) if item["name"] == "swap")
    trace_workload = {**workload, "units": workload["trace_units"]}
    candidate = replace(CONFIGS[1], disk_service=None if disk_service == "split" else disk_service)
    warmups, rounds = (0, 1) if smoke else (2, 9)
    case = folder / "swap"
    case.mkdir(parents=True, exist_ok=True)
    fixture = perf.FIXTURES / "workload.asm"
    program = fs_test.link_program(linker, case, "init", fixture, workload["defines"])
    trace_program = fs_test.link_program(linker, case, "trace-init", fixture, workload["trace_defines"])
    timed, timed_archive = build_pair(repo, case, "timed", program, workload, objcopy, profile, candidate)
    traced, trace_archive = build_pair(repo, case, "trace", trace_program, trace_workload, objcopy, profile, candidate)
    if timed_hold:
        if timed_hold == "sustained":
            hold_phase, hold_program, hold_workload = "timed-hold-sustained", program, workload
        else:
            hold_phase, hold_program, hold_workload = "timed-hold", trace_program, trace_workload
        hold_boots, hold_archive = build_pair(
            repo, case, hold_phase, hold_program, hold_workload, objcopy, profile, candidate,
        )

    configs = {
        config.name: {
            "cpus": config.cpus,
            "mode": config.mode,
            "stop_wait": config.wait,
            "disk_service": "historical" if index == 0 else disk_service,
            "timed_image_sha256": sha256(timed[index].read_bytes()).hexdigest(),
            "trace_image_sha256": sha256(traced[index].read_bytes()).hexdigest(),
            "samples": [],
            "warmups": [],
            "traces": [],
        }
        for index, config in enumerate((CONFIGS[0], candidate))
    }
    for phase, key, boots, count, case_workload in (
        ("warmup", "warmups", timed, warmups, workload),
        ("sample", "samples", timed, rounds, workload),
        ("trace", "traces", traced, rounds, trace_workload),
    ):
        for name, sample in run_pairs(boots, case, phase, count, case_workload, profile, candidate):
            configs[name][key].append(sample)
    perf.validate_runs(workload, configs)
    perf.validate_runs(trace_workload, configs, trace=True)
    for config in configs.values():
        config["summary"] = perf.summarize(config["samples"], config["traces"])

    comparison = perf.compare_disk_service({
        "swap": {"configs": {perf.LOCKED_SWAP_SERVICE.name: configs["r11"], "r5-poll": configs["r12"]}},
    })
    comparison.update(locked_config="r11", split_config="r12", candidate_disk_service=disk_service)
    hold = comparison["metrics"]["ata_and_page_fault_lock_hold_per_page_p50"]["relative_change"]
    report = {
        "schema": 1,
        "profile": profile,
        "qemu": build.capture("qemu-system-x86_64", "--version").splitlines()[0],
        "host": platform.platform(),
        "accelerator": "tcg,thread=multi",
        "warmups": warmups,
        "rounds": rounds,
        "workloads": {"swap": {
            "init_sha256": sha256(program).hexdigest(),
            "trace_init_sha256": sha256(trace_program).hexdigest(),
            "timed_archive_sha256": timed_archive,
            "trace_archive_sha256": trace_archive,
            "memory_mib": workload["memory_mib"],
            "unit": workload["unit"],
            "units": workload["units"],
            "trace_units": trace_workload["units"],
            "configs": configs,
        }},
        "historical_comparison": comparison,
        "meets_50_percent_hold_reduction": None if smoke else hold <= -0.50,
    }
    if timed_hold:
        report["workloads"]["swap"]["timed_hold_archive_sha256"] = hold_archive
        report["timed_hold_comparison"] = run_timed_hold_study(
            hold_boots, case, hold_phase, rounds, hold_workload, profile, configs, candidate,
        )
        report["timed_hold_comparison"]["workload"] = timed_hold
    return report


def write_report(folder, report):
    comparison = report["historical_comparison"]
    workload = report["workloads"]["swap"]
    disk_service = workload["configs"]["r12"]["disk_service"]
    lines = [
        "# R11 and R12 IRQ swap-in",
        "",
        f"{report['qemu']} · {report['accelerator']} · {report['profile']}",
        "",
        f"Historical R11 `{R11}` uses the [measurement patch](r11-instrumentation.diff). "
        f"R12 runs in `{disk_service}` mode from the current worktree.",
        f"Both kernels use two vCPUs, {workload['memory_mib']} MiB RAM, and the same "
        f"IRQ swap-in initramfs for each measurement phase. Each kernel ran {report['rounds']} "
        f"timed samples at {workload['units']} pages and {report['rounds']} diagnostic samples "
        f"at {workload['trace_units']} pages.",
        "The scoped totals include ATA scheduler servicing and page-fault completion inside "
        "`RUNTIME`. They measure guest TSC in this workload.",
        "",
        f"| Metric | Historical R11 | R12 {disk_service} | Change |",
        "| --- | ---: | ---: | ---: |",
    ]
    labels = {
        "throughput_p50": "Pages per million TSC units p50",
        "lock_hold_per_page_p50": "Runtime lock hold per page p50 (TSC)",
        "lock_wait_per_page_p50": "Runtime lock wait per page p50 (TSC)",
        "ata_lock_hold_per_page_p50": "ATA service lock hold per page p50 (TSC)",
        "page_fault_lock_hold_per_page_p50": "Page-fault lock hold per page p50 (TSC)",
        "ata_and_page_fault_lock_hold_per_page_p50": "Combined scoped lock hold per page p50 (TSC)",
        "swap_blocked_tsc_p95": "Swap blocked p95 (TSC)",
    }
    for metric, label in labels.items():
        values = comparison["metrics"][metric]
        baseline, candidate = (
            f"{values[key]:.5g}" if values[key] is not None else "—" for key in ("locked", "split")
        )
        delta = values["relative_change"]
        change = f"{delta:+.1%}" if delta is not None else "—"
        lines.append(f"| {label} | {baseline} | {candidate} | {change} |")
    decision = report["meets_50_percent_hold_reduction"]
    if decision is None:
        outcome = "The 50% reduction target is evaluated using the full benchmark."
    elif decision:
        outcome = "The combined scoped lock-hold reduction met the 50% target in this workload."
    else:
        outcome = "The combined scoped lock-hold reduction fell short of the 50% target in this workload."
    lines.extend(("", outcome))
    if measured := report.get("timed_hold_comparison"):
        hold_workload = f"the {mode} guest ELF" if (mode := measured.get("workload")) else "the guest ELF"
        lines.extend((
            "",
            "## Aggregate holds with trace events disabled",
            "",
            f"Each kernel ran {measured['rounds']} samples at {measured['units']} pages per run "
            f"with {hold_workload} and aggregate ATA and page-fault counters.",
            "Values are medians of guest TSC units held per page. The acceptance result above uses "
            "the original diagnostic trace series.",
            "",
            f"| Scope | Historical R11 | R12 {disk_service} | Change |",
            "| --- | ---: | ---: | ---: |",
        ))
        for scope, label in (("ata", "ATA service"), ("page-fault", "Page-fault completion"),
                             ("combined", "Combined")):
            values = measured["metrics"][scope]
            lines.append(f"| {label} | {values['r11']:.5g} | {values['r12']:.5g} | "
                         f"{values['relative_change']:+.1%} |")
        if measured.get("first_swap"):
            lines.extend((
                "",
                "The first interval ends when the ATA hold that published the first swap exits. "
                "It includes scoped work since the measurement began. Remaining values are per page.",
                "",
                f"| Interval | Scope | Historical R11 | R12 {disk_service} | Change |",
                "| --- | --- | ---: | ---: | ---: |",
            ))
            for interval, label in (("first_swap", "Through first swap"), ("remaining_swaps", "After first swap")):
                for scope, scope_label in (("ata", "ATA service"), ("page-fault", "Page-fault completion"),
                                           ("combined", "Combined")):
                    values = measured[interval][scope]
                    lines.append(f"| {label} | {scope_label} | {values['r11']:.5g} | {values['r12']:.5g} | "
                                 f"{values['relative_change']:+.1%} |")
    lines.extend(smp_fault_timing.report_rows(workload["configs"]))
    lines.extend(smp_fault_timing.first_later_report_rows(workload["configs"]))
    lines.extend(("", "[Commit identities, image hashes, samples and traces](summary.json)", ""))
    (folder / "report.md").write_text("\n".join(lines), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", action="store_true", help="build optimized kernels")
    parser.add_argument("--smoke", action="store_true", help="run one short timed and diagnostic pair")
    parser.add_argument("--timed-hold", nargs="?", choices=("diagnostic", "sustained"), const="diagnostic",
                        help="measure aggregate holds without trace events using the diagnostic or timed workload")
    parser.add_argument("--disk-service", choices=("split", "split-batch", "split-command", "split-command-reclaim", "split-command-probe", "split-command-frame"), default="split",
                        help="ATA service mode for the R12 kernel")
    parser.add_argument("--output", type=Path, help="directory for logs, boot images, and reports")
    args = parser.parse_args()
    profile = "release" if args.release else "debug"
    default = build.TARGET_DIR / "smp-r12-baseline" / profile
    if args.disk_service != "split":
        default /= args.disk_service
    run_name = "smoke" if args.smoke else "full"
    if args.timed_hold == "sustained":
        run_name += "-sustained"
    default /= run_name
    folder = (args.output or default).resolve()
    folder.mkdir(parents=True, exist_ok=True)
    objcopy = build.check(require_qemu=True)
    linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
    if not linker.is_file():
        raise RuntimeError(f"Rust ELF linker not found: {linker}")
    revision = build.capture("git", "rev-parse", "HEAD")
    current_diff = subprocess.check_output(["git", "diff", "--binary", "HEAD", "--"], cwd=ROOT)
    with historical_checkout(R11) as historical:
        instrument(historical)
        patch = subprocess.check_output(["git", "diff", "--"], cwd=historical)
        (folder / "r11-instrumentation.diff").write_bytes(patch)
        report = benchmark(historical, folder, objcopy, linker, profile, args.smoke,
                           args.timed_hold, args.disk_service)
    report["r11"] = {"revision": R11, "instrumentation_sha256": sha256(patch).hexdigest()}
    report["r12"] = {"head": revision, "tracked_diff_sha256": sha256(current_diff).hexdigest()}
    (folder / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    write_report(folder, report)
    print(f"QEMU R11/R12: {folder / 'report.md'}")


if __name__ == "__main__":
    main()
