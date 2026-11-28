# QEMU 冷启动实验

- 日期为 2026-11-28，环境为 Windows 和 QEMU 11.1.0。构建使用 stable Rust、NASM 和 Python。
- 实验检查从 BIOS 引导到 Rust 内核、Qian 字节码及设备 I/O 的完整路径。
- 原先的 bootimage 方案在 CI 的镜像构建步骤持续失败。改用 NASM 引导扇区和固定链接布局后重新构建 BIOS 镜像。

```powershell
python os/build.py smoke --count 5
python os/build.py smoke --count 5 --release
```

Debug 和 Release 各通过五次冷启动。串口出现了 `Hello OS`、`qian-vm: result 42` 和 `interrupt: timer tick`。测试确认右移、换色和 A 键复位产生预期的状态，VGA 截图像素随位置和颜色改变。F1 产生异常向量 6，串口记录触发异常的指令地址。

本地日志和截图在 `os/target/smoke/`。GitHub Actions 保存同一目录为 `qemu-smoke` 附件。 [实验操作](../07-qemu-lab.md)
