# QEMU 裸机实验

实验覆盖 BIOS 启动、链接布局、串口、定时器、键盘中断、VGA 帧缓冲和 CPU 异常。镜像使用 NASM 编写的 BIOS 引导扇区和 stable Rust 构建的 x86-64 内核。

## 从构建到启动

```sh
python os/build.py check
python os/build.py build
python os/build.py run
python os/build.py smoke --count 5
```

镜像构建时，宿主的 Qian 编译器将 `os/demo.qian` 编译为 QBC。开机后，内核使用同源 `no_std` VM 解释字节码，通过串口输出 `qian-vm: result 42`。聚焦 QEMU 窗口后，方向键或 WASD 移动方块，空格换色，F1 演示无效指令异常。 [依赖与操作](../os/README.md)

## 验收

冒烟测试在每次冷启动时验证串口启动信息、VM 结果和定时器中断。随后发送按键，核对位置及颜色记录、截取前后 VGA 画面并比较关键像素，最后验证异常向量。使用 `--release` 验证优化构建。串口日志及 PPM 截图位于 `os/target/smoke/`。
