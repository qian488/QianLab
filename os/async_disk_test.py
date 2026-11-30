"""Check secondary IDE IRQ15, request timeout, and PCI IDE bus master DMA."""

from pathlib import Path
import re
import stat

import fs_test


FIXTURE = Path(__file__).resolve().parent / "tests" / "storage" / "async.asm"


def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder = target_dir / "async-disk" / ("release" if release else "debug")
    folder.mkdir(parents=True, exist_ok=True)
    disk = folder / "data.img"
    disk.write_bytes(bytes((lba + 3 * i) & 255 for lba in range(64) for i in range(512)))

    def run(name, programs):
        entries = [("bin", stat.S_IFDIR | 0o755, b"")]
        for program, defines in programs.items():
            executable = fs_test.link_program(linker, folder, f"{name}-{program}", FIXTURE, defines)
            entries.append((f"bin/{program}", stat.S_IFREG | 0o755, executable))
        archive = fs_test.write_entries(folder / f"{name}.cpio", entries)
        with qemu_monitor(image(archive), folder / f"{name}.log", folder / f"{name}.stderr.log",
                          deterministic=True, data_drive=disk) as (_, process, logs):
            def completed():
                lines = logs().splitlines()
                for line in lines:
                    if line.startswith(("fs: error", "kernel panic:", "exception:")):
                        raise RuntimeError(line)
                return lines if any(re.fullmatch(r"fs: complete status=\d+ output=\S+ pages=\d+", line)
                                    for line in lines) else None

            lines = wait_for(completed, process, f"waiting for test {name}")
        pages = next((line.split("pages=")[-1] for line in lines if line.startswith("fs: boot ")), None)
        if f"fs: complete status=0 output=none pages={pages}" not in lines:
            raise RuntimeError(f"{name} did not pass or leaked frames\n" + "\n".join(lines))
        return lines

    baseline = run("pio-dma", {"init": ()})
    ordered(baseline, r"ata: read lba=4 requested=8 result=4096",
            r"ata-async: issue ticket=1 lba=4 mode=pio", r"ata-async: blocked ticket=1 pid=1",
            r"ata-async: wake ticket=1 pid=1 result=4096", r"ata-dma: pci .+",
            r"ata-async: issue ticket=2 lba=4 mode=dma", r"ata-async: irq ticket=2 status=0x[0-9a-f]+",
            r"ata-dma: complete ata=0x[0-9a-f]+ bus=0x[0-9a-f]+ words=0 guards=5a/5a",
            r"ata-async: wake ticket=2 pid=1 result=4096",
            r"ata-async: issue ticket=3 lba=1 mode=early", r"ata-async: irq ticket=3 status=0x[0-9a-f]+",
            r"ata-async: blocked ticket=3 pid=1", r"ata-async: wake ticket=3 pid=1 result=512")
    transfers = [line for line in baseline if line.startswith("ata-async: transfer ticket=1 ")]
    if transfers != [f"ata-async: transfer ticket=1 lba={lba} words=256" for lba in range(4, 12)]:
        raise RuntimeError(f"incorrect PIO data transfer: {transfers}")
    descriptors = [tuple(map_from_hex(match.groups())) for line in baseline if
                   (match := re.fullmatch(r"ata-dma: prdt index=(\d+) address=(0x[0-9a-f]+) "
                                         r"length=(\d+) flags=(0x[0-9a-f]+)", line))]
    if len(descriptors) != 2:
        raise RuntimeError(f"unexpected PRDT entries: {descriptors}")
    start = descriptors[0][1]
    if start % 65536 != 65536 - 256 or descriptors != [
        (0, start, 256, 0), (1, start + 256, 4096 - 256, 0x8000)
    ]:
        raise RuntimeError(f"incorrect PRDT boundary split: {descriptors}")

    for timeout in (0, 1):
        lines = run("timeout" if timeout else "queued", {
            "init": ("MODE=1", f"TIMEOUT={timeout}"),
            "first": ("MODE=1", "READER=1", f"TIMEOUT={timeout}"),
            "second": ("MODE=1", "READER=2"),
            "worker": ("MODE=1", "READER=3"),
        })
        common = (
            rf"ata-async: issue ticket=1 lba=1 mode={'suppress' if timeout else 'deferred'}",
            r"ata-async: blocked ticket=1 pid=2", r"ata-async: queued ticket=2 pid=3",
            r"ata-async: blocked ticket=2 pid=3", r"process: exit pid=4 status=0",
        )
        if timeout:
            ordered(lines, *common, r"ata-async: timeout ticket=1",
                    r"ata-async: reset ticket=1 status=0x[0-9a-f]+",
                    r"ata-async: wake ticket=1 pid=2 result=-5",
                    r"ata-async: issue ticket=2 lba=2 mode=pio",
                    r"ata-async: stale ticket=1 active=2", r"ata-async: wake ticket=2 pid=3 result=512")
        else:
            ordered(lines, *common, r"ata-async: release ticket=1",
                    r"ata-async: wake ticket=1 pid=2 result=512",
                    r"ata-async: issue ticket=2 lba=2 mode=pio", r"ata-async: wake ticket=2 pid=3 result=512")

        wakes = [line for line in lines if line.startswith("ata-async: wake ")]
        if len(wakes) != 2:
            raise RuntimeError(f"an I/O request completed more than once: {wakes}")

    print("QEMU secondary IDE: IRQ15, queued recovery, and bus master DMA verified")


def ordered(lines, *patterns):
    cursor = 0
    for pattern in patterns:
        for index in range(cursor, len(lines)):
            if re.fullmatch(pattern, lines[index]):
                cursor = index + 1
                break
        else:
            raise RuntimeError(f"missing or out-of-order event {pattern}\n" + "\n".join(lines))


def map_from_hex(fields):
    return (int(value, 0) for value in fields)
