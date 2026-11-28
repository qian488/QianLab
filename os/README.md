# M5 QEMU 裸机实验

`os/` 是独立于 Qian VM 的最小 Rust `no_std` 内核。它使用 `bootloader 0.9.29` 创建 BIOS 可启动镜像，在 COM1 串口打印两行文本后停在 `hlt` 循环中。

## 固定环境

- Rust stable 或 nightly，包含 `x86_64-unknown-none` target。
- `cargo-bootimage`，通过 `cargo install bootimage` 安装。
- QEMU，且 `qemu-system-x86_64` 在 `PATH` 中。
- PowerShell 5.1 或 PowerShell 7。

工具版本可以这样记录，便于复现实验结果：

```powershell
rustc --version
cargo --version
rustup target list --installed
qemu-system-x86_64 --version
```

`bootloader 0.9.29` 使用 `build-std`，构建镜像时需要 nightly。命令行环境可先执行 `rustup override set nightly`，CI 会通过 `RUSTUP_TOOLCHAIN=nightly` 固定子进程工具链。

## 命令

从仓库根目录执行：

```powershell
# 检查构建工具和 Rust target。缺少依赖时会打印安装命令并以 2 退出。
pwsh -File os/build.ps1 -Action Check

# 生成 os/target/os.img
pwsh -File os/build.ps1 -Action Build

# 启动 QEMU，串口连接当前终端，使用 Ctrl+C 停止
pwsh -File os/build.ps1 -Action Run

# 运行五次独立 QEMU 冷启动并匹配 Hello OS
pwsh -File os/build.ps1 -Action Smoke

# 清理实验构建产物
pwsh -File os/build.ps1 -Action Clean
```

也可以直接运行 Cargo 命令：

```powershell
rustup target add x86_64-unknown-none
cargo install bootimage
cargo bootimage --manifest-path os/Cargo.toml --target x86_64-unknown-none --bin qian-kernel-lab
```

构建镜像位于 `os/target/x86_64-unknown-none/debug/bootimage-qian-kernel-lab.bin`。脚本会把它复制为稳定路径 `os/target/os.img`。

## 预期串口输出

```text
Hello OS
qian-kernel-lab: booted
```

## CI 与测试

CI 至少执行 `pwsh -File os/build.ps1 -Action Check` 和 `pwsh -File os/build.ps1 -Action Build`。安装 QEMU 的 runner 还应执行 `pwsh -File os/build.ps1 -Action Smoke -Count 5`。`Run` 和 `Smoke` 会额外检查 `qemu-system-x86_64`，没有 QEMU 的构建 runner 可以只执行 Check 和 Build。

`cargo fmt --manifest-path os/Cargo.toml -- --check` 用于格式检查。`cargo bootimage ...` 用于镜像构建。Smoke 会为每次冷启动保存串口日志到 `os/target/smoke/run-N.log`，失败时脚本会报告对应日志路径。

## 故障定位

脚本把环境故障和构建故障分开报告。缺少 Rust、target、`cargo-bootimage` 或 QEMU 时，先按 Check 输出补齐依赖。镜像构建失败时检查 Cargo 的编译或链接错误。QEMU 启动但未出现 `Hello OS` 时检查串口参数、镜像路径和对应 Smoke 日志。

## Continuous integration

The `qemu-check` GitHub Actions job installs QEMU, builds the boot image, and
runs five cold-start smoke checks. Each check captures the COM1 serial output
and requires both `Hello OS` and `qian-kernel-lab: booted`. This is the
authoritative end-to-end validation when the local machine does not have the
Rust bare-metal target or QEMU installed.

The local `Check` action reports every missing dependency before exiting with
status 2. Install the listed tools, then run `Build` and `Smoke` to reproduce
the CI path. Build products and serial logs stay under `os/target/`, which is
ignored by Git.
