# Qian Web Playground

在仓库根目录构建 Qian CLI 并启动本地服务。服务需要 Node.js 20 或更新版本。

```sh
cargo build -p qian-cli
npm start --prefix web
```

打开 <http://127.0.0.1:5173/> 进入《灯径》（Lantern）。也可直接访问 <http://127.0.0.1:5173/web/playground/> 打开旋转立方体示例。标签页初次打开时运行示例到第一帧并暂停。脚本由本机 `qian debug` 执行，页面显示虚拟游戏机或 WebGL 画面，以及 VM 指令、栈、变量和输出。

- **运行**从当前位置开始按帧执行。`present()` 结束一帧并更新画面。脚本可以省略 `present()`，此时运行至结束或发生错误。
- **暂停**停在当前命令的边界。**单步**执行一条 VM 指令。**重置**清空 VM 与画面状态，下一次运行从第一条指令开始。
- **载入文件**也支持 JSON 事件数组、`{"events":[...]}` 和 NDJSON。事件回放模式下，单步消费一条事件。运行会自动回放到结尾。

## 玩和分享《灯径》

1. 点击 **运行**，再按空格或回车开始游戏。用方向键或 WASD 移动，也可以点按画面下方的按钮。键盘操作时，焦点位于游戏画面。
2. 收集三盏灯后走到出口。通关后可用动作键重玩。
3. 点击 **暂停** 后，可以点按方向或动作按钮，再点击 **下一帧**，观察一次输入对游戏画面的影响。**单步**执行一条 VM 指令。
4. 在源代码区编辑游戏后重新运行。点击 **下载 .qian** 保存当前脚本，接收方在自己的 Playground 用 **载入文件** 打开它。

[《灯径》游戏脚本](../examples/lantern.qian) · [从一个移动像素开始创作](../docs/15-cartridge-guide.md)

## 逐帧解释

打开《灯径》时，页面会暂停在标题画面。点一下画面下方的 **动作**，再点 **下一帧** 开始游戏。点一下 **向右**，再点 **下一帧**。第 3 帧的「逐帧解释」会显示右键输入、`x` 从 `3` 变为 `4`、`walkable(4, 3)` 返回 `true`，以及在 `(4, 3)` 画出的白色像素。

- 点行号查看源码上下文。展开该行可以看到执行过的 VM 指令和栈变化，也可以切换到「按执行顺序」查看循环里的每次执行。
- 点绘制记录里的像素坐标，在画面上定位。暂停时也可以直接点游戏画面里的像素，查看本帧最后一次给它着色的源码。选择最近的帧可以查看当时的画面和执行记录，点击 **返回实时画面** 回到当前运行位置。
- 编辑脚本、切换示例或重置会开始新的记录。每次最多保留 24 条记录。较长的一次执行达到记录上限时，界面会提示截断。 [调试事件字段](../spec/cli.md#调试会话)

## 独立播放器、QianOS Live 工作站与内核可视化实验台

构建后的 `web/dist/` 包含三入口静态门户（`index.html`）：
- **QianOS Live 交互式工作站**（<http://127.0.0.1:5173/web/os-live/> 或 `web/dist/os-live/`）：在浏览器内直接提供可拖拽、可切换 Z-Order 焦点的 800×600 图形桌面、交互式 `/bin/sh` 终端与源码编辑器，并直接调用真实 Rust `qian_wasm.wasm`（`qian-frontend` + `qian-vm`）现场将 `.qian` 编译为 QBC 字节码并在 32×20 桌面卡带窗口中渲染运行（注：未采用 `v86`，因 `v86` 仅模拟 32 位 x86，而 QianOS 为纯 64 位 x86-64 长模式内核）。
- **独立卡带播放器**（`web/dist/player/`）：可从静态 HTTPS 或 localhost 打开，WebAssembly 在浏览器内编译和执行游戏，支持 `.qian`、`.qbc` 和 `.qcart`，并附带离线作品目录与 PWA 断网游玩。 [构建命令](../README.md#2-零后端静态门户wasm-离线游戏机--kernel-lab-20) · [卡带格式](../spec/console.md#卡带清单)

访问 <http://127.0.0.1:5173/web/kernel-lab/>（或静态包 `web/dist/kernel-lab/`）可打开 **QianOS Kernel Lab 交互式内核可视化实验台**。页面内置由 `python os/export_kernel_traces.py` 从真实 QEMU Release 日志与磁盘快照导出的 10 组交互演示：
1. **多核 SMP 与锁拆分泳道**：回放 R15 双核锁外存储、R22 双核 HTTP+QianFS 并发、R11/R12 TLB Shootdown IPI/ACK 与同根 COW 竞态，并支持点击「导入 QEMU 日志」实时加载任意本地 `os/target/*/*.log`；
2. **虚拟内存 · COW · 换页实验台**：单步演示 3 MiB 压力回收与 Swap、fork COW 复制/复用，以及 FIFO vs Clock 策略在 `ABCDEBFB` 序列上的硬件 `A` 位差异；
3. **QianFS 磁盘热力图与崩溃恢复**：可视化 256 扇区磁盘布局（含 R17 一级间接块高亮）、超级块/日志头 CRC32 校验与 6 阶段断电回放/残缺丢弃，点击任意扇区检视十六进制内容；
4. **VirtIO-Blk Split-Virtqueue DMA 环路**：交互步进 3 节点描述符链、Available/Used Ring 指针推进与冷重启读回；
5. **VirtIO-Net 与网络协议栈**：逐层解剖真实 QEMU 抓包的 Ethernet / ARP / IPv4 / ICMP / UDP 封包；
6. **QianOS 2.0 全栈端到端流水线**：追踪两轮冷启动（在线拉取 ELF/卡带落盘 → 拔除网卡离线原生执行与 VM 渲染）；
7. **TCP 状态机与 HTTP/1.0 客户端**：单步演示 RFC 793 三次握手（`CLOSED → SYN_SENT → ESTABLISHED → CLOSED`）、多 MSS `PSH|ACK` 按序重组与 HTTP 200 下载运行闭环；
8. **QianOS HTTP 服务端**：支持切换 R21 单核静态服务与 R22 双核 SMP 并发 `/api/status`、`/api/files` JSON API 模式，展示完整服务端状态机（`LISTEN → SYN_RCVD → ESTABLISHED → FIN_WAIT_1 → FIN_WAIT_2 → CLOSED`）与 1,440 B 多 MSS 发送进度条；
9. **交互式故障注入与算法沙盒（R27）**：内置 256 页 Order 0–8 Buddy + 256B Slab 可点击分裂/合并沙盒、QianFS 4 阶段断电撕裂与 TCP MSS 丢包/乱序 Dup-ACK 注入实验，以及自定义访问序列的 FIFO vs Clock vs LRU 三列实时对比；
10. **R11–R26 TSC 火焰图与实时 QEMU 遥测桥（R27）**：可视化 R11→R13 持锁降幅 `-97.0%` 与 R26 `qian native --opt` 实测 `3.25×` RDTSC 加速比，汇总 R23–R26 真实 Release 轨迹，并通过 `EventSource("/api/qemu/stream")` 实时接收服务器 SSE 串口遥测流（支持真实轨迹回放流与本地 QEMU 实时直连）。

## 动手修改像素轨道

在示例菜单选择**像素轨道**。`cube` 按创建顺序编号，蓝色方块为 `1`，黄色方块为 `2`，紫色方块为 `3`。函数 `draw_frame` 使用 `move(2, x, y, 0)` 移动黄色方块，并把紫色方块放在相反位置。`rotate(1, 0, angle, 0)` 让中心方块绕 Y 轴旋转，角度以弧度表示。

1. 点击运行查看 16 帧的方形轨迹。末帧执行完毕后，输出区显示 `orbit complete`。
2. 把 `move(3, -x, -y, 0)` 中的 `-y` 改为 `y`，查看两个像素如何沿同一高度移动。
3. 重置并单步执行，展开「操作数栈和局部变量」查看值如何随指令变化。

示例源码位于 [`playground/pixel-orbit.qian`](playground/pixel-orbit.qian)。

## 事件回放

直接导出 CLI 场景，再在浏览器中载入 `scene.ndjson`。Windows PowerShell 5.1 可用 `Set-Content -Encoding utf8` 将管道文本写入 UTF-8 文件。

```sh
cargo run -q -p qian-cli -- run examples/scene.qian --json > scene.ndjson
```

WebGL 渲染事件可使用 CLI `args` 形式或命名字段。对于 `cube`，`args` 的顺序是 `[x, y, z, size]`。`rotate` 与 `move` 在三个坐标前包含立方体 ID。游戏机使用 `render.screen` 的 `[color]` 填充整屏，以及 `render.pixel` 的 `[x, y, color]` 更新像素。收到这两种事件时，Playground 切换至 32×20 游戏画面，并在 `render.present` 提交画面时推进逻辑帧。

```json
[
  {"type":"render.cube","args":[0,0,0,2]},
  {"type":"render.color","id":1,"color":[0,1,1,1]},
  {"type":"render.present","args":[]}
]
```

## 验证

`npm run build --prefix web` 检查 JavaScript 语法并执行无浏览器协议测试。端到端测试运行真实 CLI 和 Chromium，覆盖游戏输入、逐帧显示、脚本下载与导入，以及 WebGL 场景和 VM 调试。《灯径》的通关测试逐帧比较浏览器画面和 CLI 回放的像素哈希。WebGL 截图使用固定浏览器版本和软件 WebGL，减少显卡与字体差异。

```sh
npm ci --prefix web
cargo build -p qian-cli
npm exec --prefix web -- playwright install chromium
npm run test:e2e --prefix web -- --project=chromium
npm run test:player --prefix web
```

独立播放器的测试使用 Python 静态服务。运行 `test:player` 前先执行 `python tools/build_player.py`。

修改渲染效果后可运行 `npm run test:e2e --prefix web -- --update-snapshots` 并检查 `test/browser/snapshots/` 中的更新。
