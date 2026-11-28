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

## 运行脚本和调试

```sh
cargo run -p qian-cli -- run examples/hello.qian
cargo run -p qian-cli -- debug examples/scene.qian
```

示例输出 `hello 42`。在调试器中输入 `step` 执行一条指令，输入 `continue` 继续，输入 `break main:0` 注册指令地址断点。调试器显示操作数栈和局部变量。脚本支持数组、对象、可选类型标注和内置函数。 [CLI 契约](spec/cli.md) · [语言规范](docs/04-language-spec.md)

## 运行 Web Playground

本地服务使用 Rust CLI 执行编辑器中的完整 Qian 脚本。页面可以逐帧运行、暂停、单步和回放 CLI 导出的事件。

```text
cargo build -p qian-cli
npm start --prefix web
```

打开 [Playground](http://127.0.0.1:5173/web/playground/)，在示例菜单选择「像素轨道」查看三个方块参与的 16 帧动画。 [Web 使用说明](web/README.md)

## 启动 QEMU 裸机实验

```sh
python os/build.py run
python os/build.py smoke --count 5
```

内核从 BIOS 镜像启动，运行同源 Qian VM 并串口输出 `42`。方向键或 WASD 移动 VGA 方块，空格换色，F1 演示 CPU 异常。 [安装与操作](os/README.md) · [实现和验证状态](docs/IMPLEMENTATION_STATUS.md)

