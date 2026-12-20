"""Build the static QianLab player and package its bundled cartridge."""

import base64
import hashlib
import json
import os
from pathlib import Path
from shutil import copy2, copytree
import subprocess


ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / "web"
TARGET = ROOT / "target"
WASM = TARGET / "wasm32-unknown-unknown" / "release" / "qian_wasm.wasm"
PLAYER = WEB / "dist" / "player"


def run(*args):
    subprocess.run(args, cwd=ROOT, check=True)


CATALOG_ENTRIES = (
    {
        "id": "lantern",
        "title": "灯径 · Lantern",
        "description": "收集三盏灯，再穿过出口。",
        "category": "game",
        "tags": ["迷宫", "M1"],
        "source": "examples/lantern.qian",
    },
    {
        "id": "starfall",
        "title": "星匣 · Star Vault",
        "description": "操控飞船收集三枚星晶；空格随时存档，进度自动恢复。",
        "category": "game",
        "tags": ["精灵", "音效", "存档"],
        "source": "examples/starfall.qian",
    },
    {
        "id": "comet",
        "title": "彗阵 · Comet Dash",
        "description": "躲避流星雨、拾取星核并触发护盾，支持最高分与波次存档。",
        "category": "game",
        "tags": ["街机", "现代 Qian", "存档"],
        "source": "examples/comet.qian",
    },
    {
        "id": "crypt",
        "title": "幽牢 · Crypt Run",
        "description": "像素地牢探险：拾取金色圣钥解锁传送门、奥术冲击击晕巡逻哨兵，支持最高层数与得分存档。",
        "category": "game",
        "tags": ["地牢", "现代 Qian", "存档"],
        "source": "examples/crypt.qian",
    },
    {
        "id": "arcade-starter",
        "title": "街机起步模板 · Arcade Starter",
        "description": "含玩家移动、金币得分、音效与最高分存档的现代 Qian 街机骨架。",
        "category": "template",
        "tags": ["模板", "街机"],
        "source": "examples/templates/arcade-starter.qian",
    },
    {
        "id": "puzzle-starter",
        "title": "网格解谜模板 · Puzzle Starter",
        "description": "4×3 点灯谜题骨架，演示数组网格、光标边沿检测与过关存档。",
        "category": "template",
        "tags": ["模板", "解谜"],
        "source": "examples/templates/puzzle-starter.qian",
    },
)


def main():
    run("cargo", "build", "--locked", "-p", "qian-wasm", "--release",
        "--target", "wasm32-unknown-unknown", "--target-dir", TARGET)
    run("cargo", "build", "--locked", "-p", "qian-cli", "--target-dir", TARGET)
    cli = TARGET / "debug" / ("qian.exe" if os.name == "nt" else "qian")

    PLAYER.mkdir(parents=True, exist_ok=True)
    for source in (WEB / "player").iterdir():
        if source.is_file():
            copy2(source, PLAYER / source.name)
    copy2(WEB / "playground" / "console.js", PLAYER / "console.js")
    copy2(WASM, PLAYER / "qian_wasm.wasm")

    catalog_items = []
    extra_assets = ["console.js", "qian_wasm.wasm", "catalog.json"]
    for entry in CATALOG_ENTRIES:
        stem = entry["id"]
        src_path = ROOT / entry["source"]
        qbc_target = TARGET / f"{stem}.qbc"
        run(cli, "compile", src_path, "-o", qbc_target)
        copy2(qbc_target, PLAYER / f"{stem}.qbc")
        manifest = {
            "format": "qian-cart",
            "version": 1,
            "title": entry["title"],
            "bytecode": base64.b64encode(qbc_target.read_bytes()).decode("ascii"),
        }
        (PLAYER / f"{stem}.qcart").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        extra_assets.extend([f"{stem}.qbc", f"{stem}.qcart"])
        catalog_items.append({
            "id": stem,
            "title": entry["title"],
            "description": entry["description"],
            "category": entry["category"],
            "tags": entry["tags"],
            "qbc": f"./{stem}.qbc",
            "qcart": f"./{stem}.qcart",
        })

    catalog = {
        "format": "qian-catalog",
        "version": 1,
        "items": catalog_items,
    }
    (PLAYER / "catalog.json").write_text(
        json.dumps(catalog, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )

    worker = PLAYER / "service-worker.js"
    template = worker.read_text(encoding="utf-8")
    token = "__PLAYER_BUILD_ID__"
    if template.count(token) != 1:
        raise SystemExit("Expected one service worker build ID placeholder")
    assets = [file.name for file in (WEB / "player").iterdir() if file.is_file()]
    assets.extend(extra_assets)
    versions = {
        name: hashlib.sha256((PLAYER / name).read_bytes()).hexdigest() for name in sorted(assets)
    }
    build_id = hashlib.sha256(json.dumps(versions).encode("utf-8")).hexdigest()[:20]
    worker.write_text(template.replace(token, build_id), encoding="utf-8")
    kernel_lab_src = WEB / "kernel-lab"
    if kernel_lab_src.is_dir():
        copytree(kernel_lab_src, WEB / "dist" / "kernel-lab", dirs_exist_ok=True)
    os_live_src = WEB / "os-live"
    if os_live_src.is_dir():
        copytree(os_live_src, WEB / "dist" / "os-live", dirs_exist_ok=True)
        copy2(WASM, WEB / "dist" / "os-live" / "qian_wasm.wasm")
    portal_index = WEB / "portal" / "index.html"
    if portal_index.is_file():
        copy2(portal_index, WEB / "dist" / "index.html")
    print(f"Static player: {PLAYER}")


if __name__ == "__main__":
    main()
