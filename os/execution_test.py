"""Compare both syscall entry paths, preempted TLS threads, and fork COW."""

from pathlib import Path
import re
import stat

import fs_test

FIXTURE = Path(__file__).resolve().parent / "tests" / "execution" / "program.asm"


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "execution" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    for fast, name in enumerate(("interrupt", "syscall")):
        binary = fs_test.link_program(linker, folder, name, FIXTURE, defines=(f"FAST={fast}",))
        archive = fs_test.write_entries(folder / f"{name}.cpio", [
            ("bin", stat.S_IFDIR | 0o755, b""),
            ("bin/init", stat.S_IFREG | 0o755, binary),
        ])
        with qemu_monitor(image(archive), folder / f"{name}.log",
                          folder / f"{name}.stderr.log", deterministic=True) as (_, process, logs):
            def complete():
                lines = logs().splitlines()
                if any(line.startswith(("kernel panic:", "fs: error")) for line in lines):
                    raise RuntimeError("\n".join(lines))
                return lines if any(line.startswith("fs: complete ") for line in lines) else None
            lines = wait_for(complete, process, f"running the {name} execution fixture")
        report = "\n".join(lines)
        done = re.search(r"fs: complete status=0 output=(\d+) pages=(\d+)", report)
        boot = re.search(r"fs: boot path=/bin/init pages=(\d+)", report)
        checkpoints = ("poll: block pid=1", "poll: wake pid=1 result=0",
                       "cow: write pid=2", "thread: create parent=1 pid=3",
                       "process: reap parent=1 pid=3 result=9")
        if not done or not boot or boot[1] != done[2] or int(done[1]) == 0 or any(
                checkpoint not in report for checkpoint in checkpoints):
            raise RuntimeError(report)
        print(f"QEMU {name}: 1024 empty calls took {done[1]} guest TSC units")
