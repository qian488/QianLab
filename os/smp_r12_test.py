"""Run the multi-CPU page-fault stress fixtures and retain their evidence."""

from functools import partial
import json
from pathlib import Path


COMMAND_CASES = ("fault-handoff", "swap-cleanup", "disk-file", "held-disk", "swap-replay")


def read_cleanup_inventory(serial):
    from smp_concurrency_test import verify_cleanup_inventory

    with Path(serial).open(encoding="utf-8") as lines:
        return verify_cleanup_inventory(lines, f"R12 {serial}")


def read_cleanup_inventories(folder, runs):
    logs = sorted(Path(run["serial"]) for run in runs)
    return {str(log.relative_to(folder)): read_cleanup_inventory(log) for log in logs}


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker, smoke=False):
    import smp_archive_file_test
    import smp_cow_stress_test
    import smp_disk_file_test
    import smp_fault_exec_test
    import smp_fault_handoff_test
    import smp_shmem_fault_test
    from smp_concurrency_test import run_case

    folder = target_dir / "smp-r12" / ("release" if release else "debug")
    if smoke:
        folder /= "smoke"
    folder.mkdir(parents=True, exist_ok=True)
    print("QEMU R12: swap-exec", flush=True)
    exec_folder = folder / "swap-exec"
    exec_folder.mkdir(exist_ok=True)
    results = {"swap-exec": smp_fault_exec_test.verify(
        image, exec_folder, qemu_monitor, wait_for, linker, run_case=run_case
    )}
    print("QEMU R12: disk-file", flush=True)
    disk_file_folder = folder / "disk-file"
    disk_file_folder.mkdir(exist_ok=True)
    results["disk-file"] = smp_disk_file_test.verify(
        image, disk_file_folder, qemu_monitor, wait_for, linker, run_case=run_case
    )
    print("QEMU R12: archive-file", flush=True)
    archive_folder = folder / "archive-file"
    archive_folder.mkdir(exist_ok=True)
    results["archive-file"] = smp_archive_file_test.verify(
        image, archive_folder, qemu_monitor, wait_for, linker, run_case=run_case
    )
    print("QEMU R12: shmem-fault", flush=True)
    shmem_folder = folder / "shmem-fault"
    shmem_folder.mkdir(exist_ok=True)
    results["shmem-fault"] = smp_shmem_fault_test.verify(
        image, shmem_folder, qemu_monitor, wait_for, linker, run_case=run_case
    )
    for name, case in (("fault-handoff", smp_fault_handoff_test), ("cow-protection", smp_cow_stress_test)):
        print(f"QEMU R12: {name}", flush=True)
        case_folder = folder / name
        case_folder.mkdir(exist_ok=True)
        results[name] = case.verify(image, case_folder, qemu_monitor, wait_for, linker, smoke=smoke)
    runs = [result for name, result in results.items() if name != "disk-file"]
    runs.extend(results["disk-file"].values())
    inventories = read_cleanup_inventories(folder, runs)
    archive_log = Path(results["archive-file"]["serial"])
    if inventories[str(archive_log.relative_to(folder))]["resident_cache_before"] != 2:
        raise RuntimeError("R12 archive-file: expected two resident cache pages at cleanup")
    results["cleanup_inventory"] = inventories
    if smoke:
        results["split-command"] = verify_split_command(image, folder / "split-command", qemu_monitor,
                                                        wait_for, linker=linker)
    summary = folder / "summary.json"
    summary.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print(f"QEMU R12: {summary}")


def verify_split_command(image, folder, qemu_monitor, wait_for, *, linker, cases=COMMAND_CASES, full=False):
    import smp_disk_file_test
    import smp_fault_cleanup_test
    import smp_fault_handoff_test
    import smp_held_disk_test
    import smp_swap_replay_test
    from smp_concurrency_test import run_case

    fixtures = {
        "fault-handoff": partial(smp_fault_handoff_test.verify, smoke=not full),
        "swap-cleanup": partial(smp_fault_cleanup_test.verify, run_case=run_case),
        "disk-file": partial(smp_disk_file_test.verify, run_case=run_case),
        "held-disk": partial(smp_held_disk_test.verify, run_case=run_case),
        "swap-replay": partial(smp_swap_replay_test.verify, run_case=run_case),
    }
    results = {}
    for case in cases:
        print(f"QEMU R12 split-command: {case}", flush=True)
        case_folder = folder / case
        case_folder.mkdir(parents=True, exist_ok=True)
        result = fixtures[case](image, case_folder, qemu_monitor, wait_for, linker, disk_service="split-command")
        if case == "disk-file":
            result["cleanup_inventory"] = read_cleanup_inventories(case_folder, result.values())
        else:
            result["cleanup_inventory"] = read_cleanup_inventory(result["serial"])
        if case == "swap-cleanup":
            inventory = result["cleanup_inventory"]
            if any(inventory[field] != 1 for field in (
                "wait_records_before", "swap_slots_before", "swap_pins_before",
            )):
                raise RuntimeError("R12 swap-cleanup: expected one waiting request with a pinned swap slot")
        results[case] = result
    (folder / "summary.json").write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    return results


def main():
    import argparse
    import os

    import build

    parser = argparse.ArgumentParser(description="Run selected R12 correctness cases with split-command ATA service.")
    parser.add_argument("--release", action="store_true", help="build the optimized kernel")
    parser.add_argument("--case", action="append", choices=COMMAND_CASES, help="case to run, repeat to select several")
    parser.add_argument("--full", action="store_true", help="run 100,000 rounds when fault-handoff is selected")
    args = parser.parse_args()

    profile = "release" if args.release else "debug"
    folder = build.TARGET_DIR / "smp-r12" / profile / "split-command"
    if args.full:
        folder /= "full"
    objcopy = build.check(require_qemu=True)
    linker = objcopy.with_name("rust-lld.exe" if os.name == "nt" else "rust-lld")
    if not linker.is_file():
        raise RuntimeError(f"Rust ELF linker not found: {linker}")

    def image(archive):
        return build.build(args.release, objcopy, initramfs=archive, smp_scheduler_lab=True)

    monitor = partial(build.qemu_monitor, record_profile=profile)
    verify_split_command(image, folder, monitor, build.wait_for, linker=linker,
                         cases=dict.fromkeys(args.case) if args.case else COMMAND_CASES, full=args.full)
    print(f"QEMU R12 split-command: {folder / 'summary.json'}")


if __name__ == "__main__":
    main()
