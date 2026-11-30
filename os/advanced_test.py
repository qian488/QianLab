"""Run the advanced kernel mechanisms as one deterministic QEMU lab."""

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
            return lines if any(line.startswith("advanced: pte-ad complete")
                                for line in lines) else None

        lines = wait_for(completed, process, "waiting for the advanced QianOS experiments")
    expected = "pte-ad: idle=0x0 read=0x20 write=0x60 clear=ok"
    if lines.count(expected) != 2:
        raise RuntimeError(f"Unexpected A/D trace: {lines}")
    print("QEMU verified hardware accessed and dirty bits in two passes")
