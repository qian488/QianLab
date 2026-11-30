"""Run the advanced kernel mechanisms as one deterministic QEMU lab."""

from pathlib import Path


def verify(image, release, target_dir, qemu_monitor, wait_for):
    folder = target_dir / "advanced" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    with qemu_monitor(image, folder / "serial.log", folder / "qemu.stderr.log",
                      deterministic=True) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            if any(line.startswith(("kernel panic:", "memory: error", "exception:"))
                   for line in lines):
                raise RuntimeError("advanced experiment reported a fatal guest event")
            return lines if any(line.startswith("advanced: all experiments passed")
                                for line in lines) else None

        lines = wait_for(completed, process, "waiting for the advanced QianOS experiments")
    expected = ("thread:", "syscall:", "pte-ad:", "tlb:", "file-cache:", "swap:",
                "file-fault:", "advanced:")
    seen = [line.split(" ", 1)[0] for line in lines if ":" in line]
    missing = [prefix for prefix in expected if prefix not in seen]
    if missing:
        raise RuntimeError(f"advanced experiment did not report {', '.join(missing)}")
    print("QEMU advanced lab verified threads/TLS, SYSCALL, PTE bits, TLB, cache, swap and file faults")
