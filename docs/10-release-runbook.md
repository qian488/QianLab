# 发布手册

## 当前本地验证

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo test -p qian-vm --no-default-features --locked
cargo build -p qian-cli --locked
cargo run -p qian-cli -- run examples/hello.qian
cargo run -p qian-cli -- compile examples/hello.qian -o target/hello.qbc
cargo run -p qian-cli -- disasm target/hello.qbc
npm ci --prefix web
npm run build --prefix web
npm exec --prefix web -- playwright install chromium
npm run test:e2e --prefix web -- --project=chromium
cargo fmt --manifest-path os/Cargo.toml -- --check
python os/build.py smoke --count 5
python os/build.py smoke --count 5 --release
```

发布前在干净目录执行，并保留 Rust 和 QEMU 版本、串口日志及浏览器测试结果。 [裸机依赖](../os/README.md)

## 产物

- Windows、Linux、macOS 的 CLI 二进制。
- 版本化的示例 `.qian` 和字节码文件。
- Web Playground 本地服务及其资源，运行时使用同版本 Qian CLI。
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

