"""Build the static QianLab player and package its bundled cartridge."""

import base64
import hashlib
import json
import os
from pathlib import Path
from shutil import copy2
import subprocess


ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / "web"
TARGET = ROOT / "target"
WASM = TARGET / "wasm32-unknown-unknown" / "release" / "qian_wasm.wasm"
PLAYER = WEB / "dist" / "player"


def run(*args):
    subprocess.run(args, cwd=ROOT, check=True)


def main():
    run("cargo", "build", "--locked", "-p", "qian-wasm", "--release",
        "--target", "wasm32-unknown-unknown", "--target-dir", TARGET)
    run("cargo", "build", "--locked", "-p", "qian-cli", "--target-dir", TARGET)
    cli = TARGET / "debug" / ("qian.exe" if os.name == "nt" else "qian")
    cartridge = TARGET / "lantern.qbc"
    run(cli, "compile", ROOT / "examples" / "lantern.qian", "-o", cartridge)
    starfall = TARGET / "starfall.qbc"
    run(cli, "compile", ROOT / "examples" / "starfall.qian", "-o", starfall)

    PLAYER.mkdir(parents=True, exist_ok=True)
    for source in (WEB / "player").iterdir():
        if source.is_file():
            copy2(source, PLAYER / source.name)
    copy2(WEB / "playground" / "console.js", PLAYER / "console.js")
    copy2(WASM, PLAYER / "qian_wasm.wasm")
    copy2(cartridge, PLAYER / "lantern.qbc")
    copy2(starfall, PLAYER / "starfall.qbc")
    for stem, title, path in (
        ("lantern", "灯径 · Lantern", cartridge),
        ("starfall", "星匣 · Star Vault", starfall),
    ):
        manifest = {
            "format": "qian-cart",
            "version": 1,
            "title": title,
            "bytecode": base64.b64encode(path.read_bytes()).decode("ascii"),
        }
        (PLAYER / f"{stem}.qcart").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
    worker = PLAYER / "service-worker.js"
    template = worker.read_text(encoding="utf-8")
    token = "__PLAYER_BUILD_ID__"
    if template.count(token) != 1:
        raise SystemExit("Expected one service worker build ID placeholder")
    assets = [file.name for file in (WEB / "player").iterdir() if file.is_file()]
    assets.extend([
        "console.js",
        "qian_wasm.wasm",
        "lantern.qbc",
        "lantern.qcart",
        "starfall.qbc",
        "starfall.qcart",
    ])
    versions = {
        name: hashlib.sha256((PLAYER / name).read_bytes()).hexdigest() for name in sorted(assets)
    }
    build_id = hashlib.sha256(json.dumps(versions).encode("utf-8")).hexdigest()[:20]
    worker.write_text(template.replace(token, build_id), encoding="utf-8")
    print(f"Static player: {PLAYER}")


if __name__ == "__main__":
    main()
