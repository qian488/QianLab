# 实现与验证状态

| 范围 | 实现 | Windows 本地验证 |
| --- | --- | --- |
| 编译器与 CLI | 数组、对象、可选类型标注、标准库、源位置诊断 | 工作区测试、Clippy、格式检查和原有示例 |
| 虚拟机与调试 | ISA 1 兼容、ISA 2 集合指令、执行预算、单步、断点、栈和局部变量快照 | 指令与资源边界测试、调试会话端到端测试、no_std 构建与测试 |
| Web Playground | 真实 CLI 会话、NDJSON 回放、多个方块及像素动画 | 8 项协议测试和 6 项 Chromium 测试，含 WebGL 画布截图回归 |
| QEMU 裸机 | BIOS 启动、串口、定时器及键盘中断、VGA、异常处理、同源 VM | Debug 和 Release 各五次冷启动，串口、按键、截图像素和异常均通过 |

浏览器自动化覆盖 Chromium 的软件 WebGL。跨平台 CI 和发布入口见 [测试计划](09-test-plan.md) 和 [发布手册](10-release-runbook.md)。QEMU 操作与本地日志位置见 [裸机实验说明](../os/README.md)。
