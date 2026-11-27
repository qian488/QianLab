# Qian Lab 千言实验室

Qian Lab 是一个用 AI 辅助探索底层技术的渐进式实验产品。用户编写 `.qian` 脚本，脚本经过词法分析、递归下降解析和字节码编译后运行在自研虚拟机中。虚拟机的执行状态可以被浏览器中的原生 WebGL 渲染管线观察。后续实验把相同的底层概念延伸到 C 或 Rust 编写的极简内核，并在 QEMU 中启动。

## 先读什么

1. [产品简报](docs/00-product-brief.md) 说明目标、边界和成功指标。
2. [产品需求文档](docs/01-prd.md) 说明用户场景、功能优先级和 MVP 验收。
3. [路线图](docs/02-roadmap.md) 说明阶段、依赖和退出条件。
4. [系统架构](docs/03-architecture.md) 说明模块、数据流和接口。
5. [语言规范](docs/04-language-spec.md) 与 [VM 规范](docs/05-vm-spec.md) 是实现前必须冻结的契约。
6. [渲染规范](docs/06-rendering.md) 与 [QEMU 实验](docs/07-qemu-lab.md) 指导两个底层方向。
7. [测试计划](docs/09-test-plan.md) 和 [发布手册](docs/10-release-runbook.md) 用于交付。

## 目录约定

```text
docs/                 产品与技术文档
docs/templates/       实验、ADR、测试用例模板
spec/                 后续放置可机器校验的语言、ISA 和协议定义
crates/               Rust 实现，按模块拆分
web/                  WebGL 渲染器与浏览器 Playground
examples/             .qian 示例脚本
os/                   可选的 QEMU 裸机实验
```

当前仓库包含产品和开发文档，以及 M0-M2 的 Rust CLI 闭环和 M5 的独立 QEMU 裸机实验脚手架。安装 Rust 后可运行 `cargo test`，并用 `cargo run -p qian-cli -- run examples/hello.qian` 执行示例。`compile` 会生成带 `QBC0` 头部的字节码，`disasm` 输出可读指令，`repl` 提供交互式执行。

## 运行 Web Playground

M3-M4 的原生 WebGL 演示位于 [web/playground](web/playground/)，渲染器与事件协议适配位于 [web/renderer](web/renderer/)。Rust CLI 接入前，页面内置 `scene.qian` 示例并支持 JSON、NDJSON 事件文件。

```text
python -m http.server 5173 --directory .
```

打开 <http://localhost:5173/web/playground/> 查看旋转彩色立方体。更多协议字段和浏览器操作见 [web/README.md](web/README.md)。

