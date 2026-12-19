"""Compare Lantern and Star Vault cartridges across CLI, Wasm (browser runtime), and QEMU."""

import argparse
from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
LANTERN_MASKS = [0, 16] + [8] * 7 + [2] * 7 + [8] * 12 + [2] * 6 + [8] * 6
# Part 1: move right to collect Star 0 at (10, 10), move up 2 steps, press Action (16) to save.
STARFALL_PART1 = [0] + [8] * 6 + [1] * 2 + [16]
# Part 2 (restored from Part 1 save): move up to collect Star 1 at (10, 5), then right 4 steps.
STARFALL_PART2 = [0] + [1] * 3 + [8] * 4
# Comet Dash (Modern Qian M4 showcase): move right/left, activate shield (16), collect/survive.
COMET_MASKS = [0, 8, 8, 16, 0, 4, 4, 0, 8, 0, 0, 0, 8, 0, 4, 0]


def console_lines(*command):
    output = subprocess.check_output(command, cwd=ROOT, text=True, encoding="utf-8")
    frames = [line for line in output.splitlines() if line.startswith("console: frame=")]
    saves = [line for line in output.splitlines() if line.startswith("console: save=")]
    return frames, (saves[-1] if saves else None)


def wasm_replay(cartridge_path, masks, save_csv=None):
    wasm_path = ROOT / "target" / "wasm32-unknown-unknown" / "release" / "qian_wasm.wasm"
    if not wasm_path.is_file():
        return None
    script = r"""
import { readFileSync } from "node:fs";
const [wasmPath, qbcPath, masksArg, saveArg] = process.argv.slice(1);
const mod = await WebAssembly.compile(readFileSync(wasmPath));
const { exports: api } = await WebAssembly.instantiate(mod);
const enc = new TextEncoder();
const dec = new TextDecoder();
const read = (p, n) => new Uint8Array(api.memory.buffer, p, n);
const writeInput = (bytes) => {
  const ptr = api.qian_input_reserve(bytes.length);
  read(ptr, bytes.length).set(bytes);
};
writeInput(readFileSync(qbcPath));
api.qian_load_bytecode();
if (saveArg) {
  writeInput(enc.encode(saveArg));
  api.qian_load_save();
}
const masks = masksArg.split(",").map(Number);
for (let i = 0; i < masks.length; i += 1) {
  const mask = masks[i];
  api.qian_frame(mask);
  const res = JSON.parse(dec.decode(read(api.qian_result_ptr(), api.qian_result_len())));
  if (res.status !== "presented") {
    throw new Error(`Wasm frame ${i + 1} unexpected status: ${JSON.stringify(res)}`);
  }
  const pixels = read(api.qian_pixels_ptr(), 640);
  let hash = 0x811c9dc5;
  for (const c of pixels) hash = Math.imul(hash ^ c, 0x01000193) >>> 0;
  console.log(`console: frame=${i + 1} buttons=${mask} hash=${hash.toString(16).padStart(8, "0")}`);
}
const save = dec.decode(read(api.qian_save_ptr(), api.qian_save_len()));
if (saveArg || (save && !/^0(,0)*$/.test(save))) {
  console.log(`console: save=${save}`);
}
"""
    return console_lines(
        "node", "--input-type=module", "-e", script,
        str(wasm_path), str(cartridge_path), ",".join(map(str, masks)), save_csv or "",
    )


def verify_run(name, cli, cartridge, masks, save_csv=None):
    mask_str = ",".join(map(str, masks))
    cli_cmd = [cli, "replay", cartridge, mask_str]
    qemu_cmd = [
        sys.executable, "os/build.py", "replay", "--release",
        "--cartridge", cartridge, "--buttons", mask_str,
    ]
    if save_csv is not None:
        cli_cmd.extend(["--save", save_csv])
        qemu_cmd.extend(["--save", save_csv])

    desktop_frames, desktop_save = console_lines(*cli_cmd)
    qemu_frames, qemu_save = console_lines(*qemu_cmd)
    wasm_result = wasm_replay(cartridge, masks, save_csv)

    if len(desktop_frames) != len(masks) or len(qemu_frames) != len(masks):
        raise SystemExit(
            f"{name}: expected {len(masks)} frames, desktop={len(desktop_frames)}, QEMU={len(qemu_frames)}"
        )
    for frame, (expected, actual) in enumerate(zip(desktop_frames, qemu_frames), 1):
        if expected != actual:
            raise SystemExit(f"{name} frame {frame} differs\n  desktop: {expected}\n  QEMU:    {actual}")
    if desktop_save != qemu_save:
        raise SystemExit(f"{name} save differs\n  desktop: {desktop_save}\n  QEMU:    {qemu_save}")

    hosts = "Desktop and QEMU"
    if wasm_result is not None:
        wasm_frames, wasm_save = wasm_result
        if wasm_frames != desktop_frames or wasm_save != desktop_save:
            raise SystemExit(
                f"{name}: Wasm runtime differed from desktop\n"
                f"  desktop save: {desktop_save}\n  wasm save:    {wasm_save}"
            )
        hosts = "Desktop, Wasm, and QEMU"

    print(f"{hosts} matched all {len(masks)} {name} frames")
    print(desktop_frames[-1])
    if desktop_save:
        print(desktop_save)
    return desktop_save


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path, help="path to the Qian CLI executable")
    cli = str(parser.parse_args().cli.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="qian-parity-") as directory:
        lantern = str(Path(directory) / "lantern.qbc")
        subprocess.run(
            [cli, "compile", "examples/lantern.qian", "-o", lantern], cwd=ROOT, check=True
        )
        verify_run("Lantern", cli, lantern, LANTERN_MASKS)

        starfall = str(Path(directory) / "starfall.qbc")
        subprocess.run(
            [cli, "compile", "examples/starfall.qian", "-o", starfall], cwd=ROOT, check=True
        )
        saved_line = verify_run("Star Vault (part 1)", cli, starfall, STARFALL_PART1)
        if not saved_line or not saved_line.startswith("console: save=1,"):
            raise SystemExit(f"Star Vault part 1 did not persist expected save slots: {saved_line}")
        saved_csv = saved_line.split("=", 1)[1]
        saved_line2 = verify_run("Star Vault (restored part 2)", cli, starfall, STARFALL_PART2, saved_csv)
        if not saved_line2 or saved_line2 == saved_line:
            raise SystemExit(f"Star Vault part 2 did not advance save state: {saved_line2}")

        comet = str(Path(directory) / "comet.qbc")
        subprocess.run(
            [cli, "compile", "examples/comet.qian", "-o", comet], cwd=ROOT, check=True
        )
        comet_save = verify_run("Comet Dash (Modern Qian)", cli, comet, COMET_MASKS)
        if not comet_save or comet_save.startswith("console: save=0,0,"):
            raise SystemExit(f"Comet Dash did not record expected score/wave save slots: {comet_save}")


if __name__ == "__main__":
    main()
