# 系统架构

## 模块边界

```text
crates/qian-frontend   lexer、parser、AST、类型检查、字节码编译
crates/qian-vm         指令、栈、堆、调用帧、资源预算
crates/qian-cli        run、compile、disasm、repl、debug
web/renderer            WebGL 管线和 Render API 适配
web/playground          编辑器、运行控制、状态面板
os/                     QEMU 裸机实验，通过 no_std 复用 Qian VM
spec/                   语言、ISA、字节码和协议契约
```

## 数据流

1. CLI 或 Playground 读取 UTF-8 源文件。
2. frontend 产生带文件、行、列的 AST。
3. compiler 生成带版本号的 Qian Bytecode。
4. qian-vm 执行字节码，产出脚本输出、调试状态和 Render API 事件。
5. 本地 Node 服务驱动 Qian CLI 调试会话，Playground 消费返回的 NDJSON。
6. renderer 把场景事件转成 WebGL 缓冲和着色器输入。

## 稳定接口

### 字节码

- 有魔数、格式版本、指令集版本和入口函数。
- 函数表记录参数、局部槽位和指令。常量嵌入对应指令。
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

- VM 限制指令数、调用深度和单值大小。
- Playground 服务只监听本机回环地址，并限制脚本大小、调试会话数和命令输出。
- QEMU 实验使用独立目录和固定启动参数。

## 错误模型

错误分为解析错误、编译错误、运行时错误、资源错误、渲染错误和环境错误。每类错误必须携带稳定代码、源位置或模块位置、用户可执行的修复提示。

