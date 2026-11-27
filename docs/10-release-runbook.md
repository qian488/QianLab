# 发布手册

## 当前本地验证

```powershell
cargo fmt --manifest-path os/Cargo.toml -- --check
pwsh -File os/build.ps1 -Action Check
pwsh -File os/build.ps1 -Action Build
pwsh -File os/build.ps1 -Action Smoke -Count 5
```

`Check` 和 `Build` 适用于没有 QEMU 的构建 runner，Smoke 需要安装 QEMU。发布前必须在干净目录执行一次，并保留版本和串口日志。

M1-M4 实现完成后，再增加下面的 workspace、CLI 和 Web 验证：

```text
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
qian run examples/hello.qian
qian disasm examples/hello.qbc
npm run build --prefix web
```

命令按实际实现调整，并同步到 `spec/cli.md`。

## 产物

- Windows、Linux、macOS 的 CLI 二进制。
- 版本化的示例 `.qian` 和字节码文件。
- Web Playground 静态资源。
- 可选 QEMU 镜像和启动说明。

## 版本规则

在 M4 前使用 `0.x.y`。语言、ISA 或字节码格式的破坏性变化递增 `x`。兼容的功能或修复递增 `y`。发布说明列出规范版本和已知限制。

## 回滚

保留上一版 CLI、Web 静态资源和示例包。若发现字节码不兼容，先回滚发布入口，再保留失败样本用于回归测试。

## 发布检查

- 所有阶段门禁通过。
- README 命令在干净环境可执行。
- 关键示例有预期输出。
- 已知限制、平台支持和版本号已更新。
- AI 实验日志和决策记录已归档。

