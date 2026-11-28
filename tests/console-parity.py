"""Compare the Lantern cartridge across the desktop VM and the QEMU host."""

import argparse
from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
MASKS = [0, 16] + [8] * 7 + [2] * 7 + [8] * 12 + [2] * 6 + [8] * 6


def frame_lines(*command):
    output = subprocess.check_output(command, cwd=ROOT, text=True, encoding="utf-8")
    return [line for line in output.splitlines() if line.startswith("console: frame=")]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path, help="path to the Qian CLI executable")
    cli = str(parser.parse_args().cli.resolve(strict=True))
    masks = ",".join(map(str, MASKS))
    with tempfile.TemporaryDirectory(prefix="qian-parity-") as directory:
        cartridge = str(Path(directory) / "lantern.qbc")
        subprocess.run(
            [cli, "compile", "examples/lantern.qian", "-o", cartridge], cwd=ROOT, check=True
        )
        desktop = frame_lines(cli, "replay", cartridge, masks)
        bare_metal = frame_lines(
            sys.executable, "os/build.py", "replay", "--release",
            "--cartridge", cartridge, "--buttons", masks,
        )
    if len(desktop) != len(MASKS) or len(bare_metal) != len(MASKS):
        raise SystemExit(f"Expected {len(MASKS)} frames, desktop={len(desktop)}, QEMU={len(bare_metal)}")
    for frame, (expected, actual) in enumerate(zip(desktop, bare_metal), 1):
        if expected != actual:
            raise SystemExit(f"Frame {frame} differs\n  desktop: {expected}\n  QEMU:    {actual}")
    print(f"Desktop and QEMU matched all {len(MASKS)} Lantern frames")
    print(desktop[-1])


if __name__ == "__main__":
    main()
