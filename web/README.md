# Qian Web Playground

这是 M3-M4 的最小浏览器演示。页面使用原生 WebGL 绘制彩色立方体，消费 `qian.events/v1` 的结构化事件。Rust CLI 尚未接入时，页面内置 `playground/scene.qian` 和等价事件数组作为兼容示例。

## 启动

在仓库根目录执行：

```text
python -m http.server 5173 --directory .
```

然后打开 <http://localhost:5173/web/playground/>。浏览器需要支持 WebGL。页面也可以通过“载入事件”读取 `.qian`、JSON 数组、`{"events":[...]}` 或 NDJSON 文件。

## 事件协议

事件是一个数组，或者带 `events` 数组的对象。事件可以使用字段形式，也可以直接使用 CLI `qian run --json` 输出的 `args` 形式。最小字段与架构文档一致：

```json
[
  {"type":"render.clear","frame":0,"color":[0.025,0.035,0.07,1]},
  {"type":"render.cube","frame":1,"id":1,"position":[0,0,0],"rotation":[0.2,0.35,0.05],"color":[0.22,0.72,1,1],"size":2.4},
  {"type":"vm.step","frame":1,"instructions":4,"stackDepth":0,"heapBytes":0}
]
```

渲染器处理 `render.clear`、`render.cube`、`render.rotate`、`render.color`，状态面板会展示 `vm.step` 的指令数、栈深度和堆大小。事件日志只显示最近 30 条事件。

## 无浏览器验证

协议适配器可以在 Node.js 中独立验证，不需要 WebGL 或浏览器。测试覆盖 CLI `qian run --json` 产生的 `args` 事件、字段事件和短类型别名：

```text
npm test --prefix web
```

构建检查会先执行两个 JavaScript 文件的语法检查，再运行协议测试：

```text
npm run build --prefix web
```

`web/renderer/index.js` 导出的 `normalizeRenderEvent` 是 CLI `args` 表示到渲染器字段表示的唯一适配入口。浏览器冒烟验证仍需按上面的启动方式打开 Playground，并确认立方体可见且事件进度递增。

