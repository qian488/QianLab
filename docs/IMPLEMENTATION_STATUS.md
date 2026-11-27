# 实现状态

本文件记录从规划进入实现后的可验证状态。每个阶段以命令和产物为准。

| 阶段 | 状态 | 当前验证 |
| --- | --- | --- |
| M0 规范与基线 | complete | 文档、workspace 和目录已建立 |
| M1 VM 核心 | complete | 字节码、栈机、资源预算和编码解码已实现 |
| M2 编译器与 CLI | complete* | lexer、parser、编译器、CLI 和示例已实现 |
| M3 WebGL 与观测 | complete | 原生 WebGL、事件协议和状态面板已实现 |
| M4 集成演示 | complete* | CLI Render API 与 Playground 协议已对齐 |
| M5 QEMU 实验 | scaffolded | QEMU 脚手架已实现，需 Rust/QEMU 环境执行 Build/Smoke |

* 当前机器未安装 `cargo`/`rustc`，Rust 编译和测试尚未在本机执行。完成条件是命令在干净目录执行成功，并将输出和限制补入发布手册。

