# WebGL 渲染与可观测性

## 目标

用纯代码建立最小 3D 管线。第一版只渲染带纯色面的像素风方块，展示顶点、索引、模型矩阵、视图矩阵、投影矩阵、深度测试和自写着色器。

## 管线

```text
Render API event
  -> scene state
  -> model/view/projection matrices
  -> vertex buffer + index buffer
  -> vertex shader
  -> rasterization + depth test
  -> fragment shader
  -> canvas
```

## Render API

`cube(x, y, z, size)` 创建方块，`move(id, x, y, z)` 和 `rotate(id, x, y, z)` 更新位置与旋转。`color(id, r, g, b, a)` 设置方块颜色，`clear(r, g, b, a)` 设置背景色。`present()` 提交逻辑帧。调用由 VM 编码为渲染事件，随后交给浏览器绘制。

## 着色器约定

- 顶点着色器接收位置和颜色属性，并接收 `u_model`、`u_view`、`u_projection`。
- 片元着色器输出插值颜色。
- 编译或链接失败时保存完整日志，并把错误关联到渲染模块。

## 性能预算

- 默认场景 1,000 个立方体以内保持 60 FPS。
- 单帧事件数量默认上限 10,000。
- 逻辑帧和绘制帧解耦，暂停时不继续消耗 VM 指令预算。

## 观测面板

显示当前帧、事件数、绘制调用、VM 指令数、栈深度、堆大小和最近错误。面板数据来自结构化事件，不读取 renderer 私有对象。

## 验收

- 在 Chrome、Edge 和 Firefox 的受支持版本中显示旋转方块。
- 固定输入下，事件序列快照一致。
- WebGL 不可用时显示可读错误并给出 CLI 命令。

