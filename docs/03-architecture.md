# 系统架构

## 模块边界

```text
crates/qian-frontend   lexer、parser、AST、源位置
crates/qian-compiler   AST -> bytecode
crates/qvm-core        指令、栈、堆、调用帧、资源预算
crates/qian-cli        run、compile、disasm、repl、debug
web/renderer            WebGL 管线和 Render API 适配
web/playground          编辑器、运行控制、状态面板
os/                     QEMU 裸机实验，独立于 Qian VM
spec/                   语言、ISA、字节码和协议契约
```

## 数据流

1. CLI 或 Playground 读取 UTF-8 源文件。
2. frontend 产生带文件、行、列的 AST。
3. compiler 生成带版本号的 Qian Bytecode。
4. qvm-core 执行字节码，并发出 trace、诊断和 Render API 事件。
5. CLI 消费文本或 JSON 事件。Playground 通过 Web Worker 消费同一事件格式。
6. renderer 把场景事件转成 WebGL 缓冲和着色器输入。

## 稳定接口

### 字节码

- 有魔数、格式版本、指令集版本和入口函数。
- 常量表、函数表和调试源映射分别编码。
- 未知版本必须拒绝执行，并指出支持范围。

### 事件

```json
{
  "type": "render.cube",
  "frame": 12,
  "position": [0, 0, 0],
  "rotation": [0, 0.4, 0],
  "color": [0.2, 0.7, 1.0, 1.0]
}
```

事件是可序列化的值。渲染器不读取 VM 内部指针，也不执行任意脚本。

## 安全边界

- VM 默认限制最大指令数、调用深度、堆大小和事件数量。
- 所有内存读写检查地址和长度。
- Playground 在 Worker 中执行脚本，主线程只接收结构化事件。
- QEMU 实验使用独立目录和固定启动参数。

## 错误模型

错误分为解析错误、编译错误、运行时错误、资源错误、渲染错误和环境错误。每类错误必须携带稳定代码、源位置或模块位置、用户可执行的修复提示。

