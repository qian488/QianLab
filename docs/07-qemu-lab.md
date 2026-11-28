# QEMU 裸机实验

## 实验定位

QEMU 路线用于学习真实 CPU 启动、链接、内存布局和设备 I/O。它与 Qian VM 独立演进，通过文档和实验日志建立概念映射。

## 推荐阶梯

1. 交叉编译一个无标准库入口。
2. 准备链接脚本和启动汇编。
3. 初始化栈并从串口输出 `Hello OS`。
4. 增加异常处理和简单的帧缓冲或键盘输入。
5. 将一个极小的事件循环移植到内核实验。

## 默认工具链

M5 当前固定使用 Rust `no_std`、`bootloader 0.9.29` 和 `x86_64-unknown-none` target。QEMU 镜像由 `cargo-bootimage` 生成，实验入口集中在 [os/README.md](../os/README.md) 和 `os/build.ps1`。若平台限制导致链路不稳定，再通过 ADR 切换到 C 和显式链接脚本。每次切换必须保留可复现命令。

## 实验命令约定

```powershell
rustup target add x86_64-unknown-none
rustup override set nightly
cargo install bootimage
pwsh -File os/build.ps1 -Action Check
pwsh -File os/build.ps1 -Action Build
qemu-system-x86_64 -drive format=raw,file=os/target/os.img -serial stdio -monitor none
```

`os/build.ps1 -Action Run` 是等价的交互入口，`-Action Smoke -Count 5` 会启动五次独立 QEMU 进程并匹配串口中的 `Hello OS`。`-Action Check` 检查构建工具和 Rust target，Run 或 Smoke 在缺少 QEMU 时报告具体安装命令。

## 与 VM 的关系

QEMU 内核不直接执行 Qian 字节码。两者共享栈、调用帧、内存安全和 I/O 等教学主题。未来若要在内核中嵌入 Qian VM，先定义新的宿主接口和资源模型。

## 验收

- 连续五次冷启动都从串口输出完整文本。
- 镜像构建不依赖开发者机器上的隐式文件，产物固定为 `os/target/os.img`。
- 启动失败时能区分工具链、编译、链接、镜像和 QEMU 参数错误。


## Continuous integration evidence

The `qemu-check` workflow installs the nightly Rust toolchain, the
`x86_64-unknown-none` target, `cargo-bootimage`, and `qemu-system-x86`. It
then runs formatting, dependency checks, image construction, and five QEMU
cold starts. The serial log from every start must contain both expected boot
lines. A successful workflow run is the project's reproducible QEMU evidence.

On Windows, the same sequence is available through `os/build.ps1`. When a
local dependency is missing, `-Action Check` prints the installation command
for each missing tool and exits with status 2. This allows an offline machine
to diagnose its setup without attempting a partial image build.
