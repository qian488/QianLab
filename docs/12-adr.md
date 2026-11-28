# 架构决策记录索引

## ADR-001 语言实现语言

默认选择 Rust。它能同时覆盖 VM、编译器和 QEMU 实验，并提供内存安全约束。若学习目标更强调手工内存管理，再通过独立 ADR 引入 C 实验，不改变产品接口。

## ADR-002 解释器与字节码顺序

先实现字节码 VM，再实现 AST 到字节码编译。这样可以先验证执行模型和调试协议，编译器只需满足已经冻结的 VM 契约。

## ADR-003 浏览器渲染技术

M3 使用原生 WebGL 作为教学主路径。Three.js 可以作为对照或工具层，但不能隐藏顶点、矩阵和着色器步骤。

## ADR-004 QEMU 与统一 ISA

QEMU 内核通过 `no_std` 复用 Qian VM。宿主编译器在构建镜像时生成脚本字节码，裸机启动后通过同一 VM 解释执行。引导扇区由 NASM 构建，内核使用 stable Rust。 [冷启动实验记录](experiments/qemu-boot.md)

## ADR 模板

```markdown
# ADR-NNN 标题

## 状态
proposed | accepted | superseded

## 背景

## 决策

## 影响

## 验证

## 日期与参与者
```

