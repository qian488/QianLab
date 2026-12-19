# QianLab 卡带创作手册（M4）

QianLab 卡带使用 **现代 Qian 语言** 编写，编译为统一的 `.qbc` 字节码或 `.qcart` 分享包，可在 Web Playground、离线独立播放器、CLI 与 QEMU / QianOS 1.0 裸机上逐帧一致地运行。

---

## 1. 五分钟起步：从模板开始

在 Playground 右侧「载入示例或模板」下拉框中，或独立播放器的「作品目录 → 起步模板」中，内置两套可直接改写的起步模板：

1. **[街机起步模板 · Arcade Starter](../examples/templates/arcade-starter.qian)**：演示玩家精灵移动、空格冲刺、碰撞收集金币、音效反馈、顶栏计分条与最高分存档。
2. **[网格解谜模板 · Puzzle Starter](../examples/templates/puzzle-starter.qian)**：演示一维数组 4×3 棋盘、`arr[i] = val` 原地修改、按键边沿检测、全盘胜负判定与通关次数存档。

参考完整作品：
- [《灯径 · Lantern》](../examples/lantern.qian)（M1 经典迷宫）
- [《星匣 · Star Vault》](../examples/starfall.qian)（M3 精灵、音效与检查点存档）
- [《彗阵 · Comet Dash》](../examples/comet.qian)（M4 现代 Qian 流星闪避街机，含护盾与最高分/波次存档）

---

## 2. 现代 Qian 语法速查

现代 Qian 全部降糖编译至既有 ISA 1/2 字节码，零运行期开销且完全兼容 Wasm 与 QianOS 裸机 VM：

```qian
// 1. 十六进制字面量与取模 %
let mask = buttons();
let action = (mask / 0x10) % 2 == 1;

// 2. 复合赋值与短路逻辑 && / ||
let score = 0;
if action && score < 100 {
  score += 5;
} else if score >= 100 || frame() % 10 == 0 {
  score -= 1;
}

// 3. 范围 for 循环（.. 与 ..=）、集合遍历与 break / continue
for x in 0..32 {
  if x % 2 == 0 { continue; }
  if x > 20 { break; }
  pixel(x, 0, 14);
}
let tiles = [1, 0, 1, 0];
tiles[1] = 1;            // 数组原地索引赋值（降糖为 set_at）
let sum = 0;
for v in tiles { sum += v; }

// 4. 对象属性原地更新（降糖为 set）
let player = { x: 14, hp: 3 };
player.x += 1;
player.hp -= 1;
```

---

## 3. 虚拟游戏机核心接口

| 接口 | 作用 |
| --- | --- |
| `screen(color)` | 用 0..15 号 VGA 调色板色清屏（32×20） |
| `pixel(x, y, color)` | 在 `(x, y)` 绘制单像素 |
| `sprite(x, y, rows)` | 绘制多行 16 色精灵，`.` 表示透明，`0-9`/`a-f` 表示色号 |
| `tone(freq, ms)` | 播放 `0..4000` Hz、`1..1000` ms 方波短音效 |
| `buttons()` | 读取按键位掩码：`1` 上、`2` 下、`4` 左、`8` 右、`16`（`0x10`）动作 |
| `frame()` | 读取当前逻辑帧编号（每调用一次 `present()` 递增） |
| `save(slot, val)` / `load(slot)` | 读写 16 个确定性整数存档槽（`0..15`），浏览器自动存 `localStorage`，QianOS 经 ATA redo 日志落盘 |
| `present()` | 提交本帧画面并等待下一逻辑帧（10 FPS） |

完整调色板色号与按键定义见 [虚拟游戏机规范](../spec/console.md)。

---

## 4. 调试、打包与跨端分享

1. **在 Playground 编写与调试**：选择任一起步模板修改，使用「单步」「下一帧」和底部「逐帧解释」点击任意像素反查绘制源码行。
2. **一键导出 `.qcart` 卡带**：点击 Playground 的「导出 .qcart」（或在独立播放器导入 `.qian` 后点击「下载卡带」），得到版本化的 `.qcart` JSON 文件。
3. **离线试玩与分享**：将 `.qcart` 发给试玩者；在独立播放器点击「载入游戏」即可离线编译运行（首次访问缓存后断网亦可使用全部作品目录）。 [构建独立播放器](../README.md#分发独立播放器)
4. **在 QEMU 裸机或 QianOS 1.0 上运行**：

```sh
python os/build.py run --cartridge my-game.qian
python os/build.py computer --release
```

也可先执行 `qian compile my-game.qian -o my-game.qbc` 生成字节码，再用同一份 `.qbc` 对照 CLI、Wasm 与 QEMU 三端回放。 [QEMU 操作说明](../os/README.md) · [CLI 回放契约](../spec/cli.md#卡带回放)
