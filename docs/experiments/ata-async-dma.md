# ATA 中断、请求排队与 IDE DMA

三个实验使用 QEMU PC 的第二个 IDE 通道。夹具从独立的 64 扇区数据盘读取已知模式，比较同步 PIO、IRQ PIO 和总线主控 DMA。 [QEMU 验证脚本](../../os/async_disk_test.py) · [用户态夹具](../../os/tests/storage/async.asm)

## 7. ATA 中断驱动读取

第二通道使用 IRQ15，对应 8259 重映射后的向量 47。处理程序读取 ATA 状态确认设备中断，再依次向从 PIC 和主 PIC 发送 EOI。驱动消费状态后，从端口读取每扇区的 256 个 16 位字。八扇区读请求完成后，再向用户缓冲区一次提交 4096 字节。 [中断分发](../../os/src/interrupts.rs) · [异步驱动](../../os/src/ata/async_io.rs)

提前完成组在读者进入等待前捕获真实 IRQ。延迟组通过测试门槛暂缓完成，让计算任务能在读者恢复前运行。串口分别记录 `ata-async: irq` 和 `ata-async: release`。宿主检查读者只收到一次结果，返回内容与同步 PIO 逐字节一致。 [调度队列](../../os/src/process.rs)

## 8. 请求排队与超时恢复

同一通道按票号处理两个读者。PIO 每发出一个扇区的命令，就开始等待该命令的 IRQ，最长等待 12 个 PIT tick。前一扇区传输成功并发出下一条命令后，从当前 tick 重新计时。DMA 使用一条命令和一次完成通知。超时组先捕获首项的真实 IRQ，再扣留对应的软件完成通知。等待到期后，驱动复位 ATA 通道并清理状态，首项返回 `EIO`，原目标缓冲区保持哨兵。随后第二项才发往设备并读回预期数据。延迟的旧软件通知会记录为 `stale`。

## 9. PCI IDE 总线主控 DMA

驱动枚举 PCI IDE 功能，读取 BAR4 确定总线主控 I/O 端口，并打开 PCI bus master 位。内核堆提供 4 GiB 以下的 PRDT 和数据缓冲区。测试缓冲区从 64 KiB 边界前 256 字节开始，4096 字节传输拆成 256 字节与 3840 字节两项，末项置结束标记。驱动使用 IRQ15 完成请求，核对 ATA 与 DMA 状态和缓冲区两侧哨兵。相同负载下，PIO 读数据端口 2048 字，DMA 为 0 字。 [DMA 实现](../../os/src/ata/dma.rs)

## 系统调用

| `RAX` | 用途 | 参数 |
| --- | --- | --- |
| 40 | IRQ PIO 读取 | `RDI` 为 LBA，`RSI` 为缓冲区，`RDX` 为扇区数。`R10` 取 0 时正常执行，取 1、2、3 分别为提前捕获、延迟交付和抑制完成 |
| 41 | DMA 读取 | `RDI` 为 LBA，`RSI` 为缓冲区，`RDX` 为扇区数 |
| 42 | 释放测试门槛 | 无 |

读取支持 1 至 8 个扇区，成功返回实际字节数。超时和设备错误返回 `-5`，无设备返回 `-19`，参数错误返回 `-22`，用户缓冲区不可写返回 `-14`，通道忙时同步访问返回 `-16`。

```sh
python os/build.py async-disk-test
python os/build.py async-disk-test --release
```

串口保存在 `os/target/async-disk/{debug,release}/` 下，包括 `pio-dma.log`、`queued.log` 和 `timeout.log`。
