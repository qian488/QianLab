# QianLab 虚拟游戏机路线图

QianLab 的作品是用 `.qian` 编写的卡带。作者在 Playground 里修改程序和观察 VM，试玩者可以导入卡带，裸机实验则用同一套 VM 把画面输出到 VGA。每个里程碑交付一款能展示新能力的作品。

| 里程碑 | 交付 | 验收 |
| --- | --- | --- |
| 1 · 首张卡带 | 32×20 像素屏、16 色调色板、五个按键位、逻辑帧和原创迷宫《灯径》 | 在浏览器通关。把编辑后的卡带下载并重新载入。使用相同按键序列，浏览器、CLI 和 QEMU 的 40 帧画面哈希逐帧一致。 |
| 2 · 离线试玩和分发 | WebAssembly 编译器和 VM、独立试玩页、版本化卡带和离线缓存 | 使用静态文件打开卡带。完成首次缓存后断网刷新，运行《灯径》并载入本地卡带。检查版本错误提示和完整通关回放。 |
| 3 · 创作能力 | 增加像素精灵工具、短音效和卡带存档，提供第二款示例 | 第二款作品使用音效反馈和存档。浏览器与 QEMU 在重放同一组输入和存档时恢复同一局面。 |
| 4 · 创作反馈 | 发布创作手册和两个起步模板，试做作品目录 | 新作者能从模板独立完成一张卡带，分享给其他人试玩。 |

当前已完成全部四个里程碑（M1–M4）：
- **M3**：新增 `sprite(x, y, rows)` 像素精灵、`tone(freq, duration)` 短音效与 16 槽位 `save(slot, value)`/`load(slot)` 确定性存档，提供第二款示例 [《星匣 · Star Vault》](../examples/starfall.qian)；
- **M4**：升级现代 Qian 语言（`%`、`&&`/`||`、`+=`–`%=`、`else if`、`0x` 十六进制、`for .. in a..b` / `a..=b` / `arr`、`break`/`continue`、`arr[i] = v`、`obj.k = v`），交付第三款街机示例 [《彗阵 · Comet Dash》](../examples/comet.qian)、两套起步模板（[arcade-starter.qian](../examples/templates/arcade-starter.qian) 与 [puzzle-starter.qian](../examples/templates/puzzle-starter.qian)）、独立播放器离线作品目录（`catalog.json`）、Playground 一键 `.qcart` 导出与完整创作手册。 [游戏机规范](../spec/console.md) · [卡带创作手册](15-cartridge-guide.md)

## 首两期的验证命令

```sh
rustup target add wasm32-unknown-unknown
python tools/build_player.py
node --test crates/qian-wasm/tests/abi.mjs
npm run build --prefix web
npm run test:e2e --prefix web -- --project=chromium
npm run test:player --prefix web
python tests/console-parity.py target/debug/qian
```

Windows 下回放命令使用 `target/debug/qian.exe`。浏览器测试的依赖见 [Playground 使用说明](../web/README.md)，裸机测试的依赖见 [QEMU 使用说明](../os/README.md)。
