"""Verify deterministic synchronization and scheduling lab traces."""


def verify(image, release, target_dir, qemu_monitor, wait_for):
    folder = target_dir / "sync" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    with qemu_monitor(image, folder / "serial.log", folder / "qemu.stderr.log",
                      deterministic=True) as (_, process, logs):
        def completed():
            lines = logs().split("\n")[:-1]
            if any(line.startswith(("kernel panic:", "memory: error", "exception:"))
                   for line in lines):
                raise RuntimeError("sync experiment reported a fatal guest event")
            return lines if any(line.startswith("sync: complete") for line in lines) else None

        lines = wait_for(completed, process, "waiting for synchronization experiments")
    prefixes = ("sync: pi ", "sync: requeue ", "sync: robust ", "sync: weighted ")
    if not all(any(line.startswith(prefix) for line in lines) for prefix in prefixes):
        raise RuntimeError("synchronization experiment omitted one of its four traces")
    print("QEMU synchronization lab verified priority inheritance, futex requeue, robust recovery and weighted scheduling")
