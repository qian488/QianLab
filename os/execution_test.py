"""Compare syscall dispatch and wakeups, preempted TLS threads, and fork COW."""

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
                lines = logs().split("\n")[:-1]
                if any(line.startswith(("kernel panic:", "fs: error")) for line in lines):
                    raise RuntimeError("\n".join(lines))
                return lines if any(line.startswith("fs: complete ") for line in lines) else None
            lines = wait_for(complete, process, f"running the {name} execution fixture")
        report = "\n".join(lines)
        done = re.search(r"fs: complete status=0 output=(\d+) pages=(\d+)", report)
        boot = re.search(r"fs: boot path=/bin/init pages=(\d+)", report)
        checkpoints = (
            r"poll: block pid=1 nfds=0 deadline=(\d+)",
            r"poll: wake pid=1 result=0 tick=\1",
            r"cow: write pid=2 .*",
            r"futex: block pid=1 object=(\d+) offset=0x0 value=0 deadline=\d+",
            r"futex: ready pid=1 object=\2 offset=0x0",
            r"futex: wake pid=2 object=\2 offset=0x0 limit=1 woken=1 tick=\d+",
            r"process: reap parent=1 pid=2 result=7",
            r"thread: create parent=1 pid=3 .*",
            r"user: write_byte=0x(43|50)",
            r"user: write_byte=0x44",
            r"user: write_byte=0x52",
            r"process: reap parent=1 pid=3 result=9",
            r"vmem: protect root=(0x[0-9a-f]+) address=0x60600000 length=0x1000 prot=1",
            r"vmem: protect root=\4 address=0x60600000 length=0x1000 prot=3",
            r"exception: vector=14 error=0x7 rip=0x[0-9a-f]+ cr2=0x60600000",
            r"cow: write pid=4 address=0x60600000 mode=copy .*",
            r"process: reap parent=1 pid=4 result=11",
            r"vmem: protect root=0x[0-9a-f]+ address=0x60600000 length=0x1000 prot=1",
            r"exception: vector=14 error=0x7 rip=0x[0-9a-f]+ cr2=0x60600000",
            r"process: fault pid=5 vector=14",
            r"process: reap parent=1 pid=5 result=-5",
        )
        ordered = re.search(r"\n(?:[^\n]*\n)*?".join(f"^{event}$" for event in checkpoints),
                            report, re.MULTILINE)
        thread_markers = re.findall(r"^user: write_byte=0x(43|50|44|52)$", report, re.MULTILINE)
        if (not done or not boot or boot[1] != done[2] or int(done[1]) == 0 or not ordered
                or sorted(thread_markers[:2]) != ["43", "50"]
                or thread_markers[2:] != ["44", "52"]):
            raise RuntimeError(report)
        print(f"QEMU {name}: peer wakeup, thread order, and COW permissions verified, "
              f"1024 empty calls took {done[1]} guest TSC units")
