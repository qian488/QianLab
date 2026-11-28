# Qian Web Playground

在仓库根目录构建 Qian CLI 并启动本地服务。服务需要 Node.js 20 或更新版本。

```sh
cargo build -p qian-cli
npm start --prefix web
```

打开 <http://127.0.0.1:5173/web/playground/>。标签页初次打开时运行示例到第一帧并暂停。编辑器可以输入完整的 Qian 程序，也可载入 `.qian` 文件。脚本由本机 `qian debug` 执行，页面使用原生 WebGL 绘制事件，并显示 VM 指令、栈、变量和输出。

- **运行**从当前位置开始按帧执行。`present()` 结束一帧并更新画面。脚本可以省略 `present()`，此时运行至结束或发生错误。
- **暂停**停在当前命令的边界。**单步**执行一条 VM 指令。**重置**清空 VM 与画面状态，下一次运行从第一条指令开始。
- **载入文件**也支持 JSON 事件数组、`{"events":[...]}` 和 NDJSON。事件回放模式下，单步消费一条事件。运行会自动回放到结尾。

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

渲染事件可使用 CLI `args` 形式或命名字段。对于 `cube`，`args` 的顺序是 `[x, y, z, size]`。`rotate` 与 `move` 在三个坐标前包含立方体 ID。事件 `render.present` 推进逻辑帧。

```json
[
  {"type":"render.cube","args":[0,0,0,2]},
  {"type":"render.color","id":1,"color":[0,1,1,1]},
  {"type":"render.present","args":[]}
]
```

## 验证

`npm run build --prefix web` 检查 JavaScript 语法并执行无浏览器协议测试。端到端测试运行真实 CLI 和 Chromium，覆盖执行函数、编译错误、单步、重置、暂停、恢复、多方块与导入 CLI 事件。截图回归只比较 WebGL 画布，使用固定浏览器版本和软件 WebGL，减少显卡与字体差异。

```sh
npm ci --prefix web
cargo build -p qian-cli
npm exec --prefix web -- playwright install chromium
npm run test:e2e --prefix web -- --project=chromium
```

修改渲染效果后可运行 `npm run test:e2e --prefix web -- --update-snapshots` 并检查 `test/browser/snapshots/` 中的更新。
