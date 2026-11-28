# QEMU 裸机实验

QEMU 以 BIOS 模式从 `os/target/os.img` 启动 x86-64 Rust 内核。启动后，Qian VM 执行 `demo.qian` 的字节码并将计算结果写入串口。VGA 画面显示一个可由键盘控制的方块。

## 安装依赖

将 Python 3.10+、NASM、Rust stable 和 `qemu-system-x86_64` 加入 `PATH`。Ubuntu 可以安装 `nasm` 和 `qemu-system-x86`。Windows 可用 `winget install --id NASM.NASM --exact` 和 `winget install --id SoftwareFreedomConservancy.QEMU --exact`，然后根据安装位置补充 `PATH`。

```sh
rustup target add x86_64-unknown-none
rustup component add llvm-tools
```

## 构建与运行

从仓库根目录执行。

```sh
python os/build.py check
python os/build.py build
python os/build.py run
python os/build.py smoke --count 5
```

`check` 检查构建依赖，`run` 和 `smoke` 还会检查 QEMU。加入 `--release` 可使用优化后的内核构建。Windows PowerShell 可继续使用 `powershell -File os/build.ps1 -Action Smoke -Count 5`，其他动作也沿用同一入口。

聚焦 QEMU 窗口后，用方向键或 WASD 移动方块，按空格更换颜色。F1 会触发无效指令异常，串口显示异常向量和指令地址，CPU 随即停机。关闭窗口即可结束 QEMU 会话。

```text
Hello OS
qian-kernel-lab: booted
qian-vm: result 42
framebuffer: 320x200 ready
keyboard: arrows or WASD move, space changes color
interrupt: timer tick
```

## 启动与设备

- `boot.asm` 通过 BIOS 扩展磁盘服务将内核装入物理地址 `0x10000`，设置 VGA 320×200 画面，构建前 2 MiB 的恒等映射并进入 64 位模式。
- `kernel.ld` 固定入口和内存布局。入口汇编初始化 BSS 后进入 Rust，内核设置 COM1、中断描述符表、8259 中断控制器、PIT 定时器与 PS/2 键盘中断。
- `build.rs` 用项目的 Qian 编译器编译 `demo.qian`，内核用同源 VM 解码并解释嵌入的字节码。演示脚本随镜像构建并在开机时运行一次，内核为本次运行预留 64 KiB 堆。

实验环境为 QEMU PC、SeaBIOS 和传统 VGA/PS/2 设备。

## 自动验证

GitHub Actions 的 `qemu-check` 作业执行同一套 smoke 命令。每次冷启动校验两行启动信息、Qian 输出 `42` 和定时器中断。随后用 QEMU 控制接口发送右方向键、空格、A 键及 F1，并检查串口位置与颜色记录、画面中的像素变化和无效指令异常。

串口和 QEMU 错误日志、按键前后的 PPM 截图都写入 `os/target/smoke/`。CI 会保存该目录为工作流附件。
