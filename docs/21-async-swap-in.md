# QianOS 异步匿名页换入

内存压力综合实验已经观察到磁盘文件缺页进入 IRQ 等待后，调度器可以运行计算任务。该实验的匿名页读回走同步 ATA PIO。异步换入把同样的等待方式用于已换出的匿名页，关心的是缺页任务等待时其他任务取得的用户态运行时间，以及 I/O 完成时帧和换页槽的归属。 [内存压力综合实验](19-memory-pressure-plan.md#同次启动综合验证)

## 启动配置

在 initramfs 的 `/etc/swap-in-mode` 放入以下 ASCII 字节。配置由进程调度器在启动时读取，按完整内容匹配。文件末尾的换行、空格或 NUL 都会触发 `invalid /etc/swap-in-mode`。省略该文件时选择 `sync`。 [配置实现](../os/src/process/swap.rs)

| 模式 | 文件内容 | 十六进制字节 | 缺页后的路径 |
| --- | --- | --- | --- |
| `sync` | `sync` | `73 79 6e 63` | 内核同步读盘 |
| `irq` | `irq` | `69 72 71` | 等待 ATA IRQ，由调度器处理读回 |
| `irq-deferred` | `irq-deferred` | `69 72 71 2d 64 65 66 65 72 72 65 64` | 捕获设备 IRQ 后等测试门槛放行，再处理读回 |

两种 IRQ 模式都使用 PIO 搬运扇区。`irq-deferred` 的门槛允许夹具控制完成顺序。成功换出仍先将八个扇区写入固定槽并刷盘，再撤销原映射。 [ATA 异步读取](../os/src/ata/async_io.rs) · [换出与换入](../os/src/memory.rs)

## 票号、槽位和代数

一次成功换出登记页表根、页对齐虚拟地址和本次换出的代数。将这三个值与槽号合起来，才能标识一份换页内容。槽号用于计算设备位置，起始 LBA 为 `32 + 槽号 × 8`，代数在每次成功换出时递增。即便页表根、虚拟地址和槽位后来都被复用，代数仍可区分新旧内容。 [换页槽与身份](../os/src/memory.rs)

调度器用单调递增的票号标识一次 ATA 请求。多个等待者只有在期望同一换页内容时才会共用一次请求。请求排队、完成和安装阶段分别检查等待者、地址空间和槽身份。安装还按当前虚拟区间恢复页权限。 [等待与补页](../os/src/process/swap.rs) · [匿名区间权限](../os/src/vmem.rs)

## 帧与换页槽何时交接

1. CPU 访问已换出的匿名页时触发缺页。IRQ 路径保存用户上下文并等待磁盘，原槽继续保存页数据。
2. ATA 驱动把八个扇区接收到内核缓冲区。完成处理验证身份后才尝试分配用户帧。空闲帧不足时可发起回收，并用同一缓冲区重试安装。
3. 内核填入整页数据并安装页表项后释放原槽。对应等待者恢复到触发缺页的原指令。 [完成与资源回收](../os/src/process/swap.rs) · [安装后的槽释放](../os/src/memory.rs)

一次 `EIO` 或超时允许重新读一次整页。重试使用新票号，沿用原页与槽的身份，`irq-deferred` 的重试使用普通 IRQ 路径。第二次失败进入任务的缺页终止路径，清理过程归还槽和物理帧。收到身份过期的完成时，当前映射和槽的归属由现存地址空间决定，仍挂在旧请求上的任务回到就绪态并重新判定缺页。`ata-async: stale` 表示票号已过期，`swap-in: stale` 表示任务与换页内容的对应关系已过期。 [重试与过期完成处理](../os/src/process/swap.rs) · [驱动超时](../os/src/ata/async_io.rs)

## 动手验证

```sh
python os/build.py swap-in-scheduling-test
python os/build.py swap-in-scheduling-test --release
```

打开 `os/target/swap-in-scheduling/{debug,release}/`。`summary.json` 汇总验证结果，同目录的串口日志按用例命名。 [宿主验证](../os/swap_in_scheduling_test.py)

| 串口日志 | 对照条件 |
| --- | --- |
| `sync.log`、`irq.log`、`irq-deferred.log` | 同步读回、普通 IRQ 和受控 IRQ |
| `timeout.log`、`read-retry.log`、`permanent-read-error.log` | 等待超时、单次读错和持续读错 |
| `joined.log`、`mprotect.log`、`remap.log`、`nx.log` | 两线程合并缺页、等待期间改变权限或重建映射，以及换入后取指被拦截 |
| `pressure-reclaim.log`、`pressure-anonymous.log`、`pressure-exhausted.log` | 零空闲帧时回收干净归档页、换出另一张匿名页，以及没有可回收页 |

同步读回期间，计算任务运行 0 个用户态 tick。受控 IRQ 组取得 4 个 tick。普通 IRQ 的完成顺序由设备与调度时序决定。超时和单次读错均从票号 1 切换到票号 2，持续读错后的任务清理释放原槽。

两个共享页表的线程共用一次整页读取。等待期间改为只读后，页以只读权限安装，后续写入触发错误码 `0x7` 的保护缺页。换入后取指触发 `0x15`。同址重新映射后，旧完成被丢弃。零空闲帧时，内核可回收一张干净归档页或换出另一张匿名页，把已读数据安装到归还的帧。无候选的用例记录 `ENOMEM`，并在任务清理时释放换页槽。 [实现状态](IMPLEMENTATION_STATUS.md#异步匿名页换入与性能对照)

QEMU 数据盘关闭宿主刷盘等待，来宾仍发送 ATA 刷盘命令。验收器检查写入的扇区和结束时的盘内容。每个用例同时保存串口、QEMU 标准错误和记有启动参数及镜像 SHA-256 的 `.run.json`。

### 所有权审查记录

| 路径 | 票号、槽和物理帧的交接 | 验证证据 |
| --- | --- | --- |
| 正常完成与同页合并 | 只有匹配票号的等待者使用这次读回。整页写入新帧并发布页表项后释放槽，各等待者恢复原指令 | `irq.log`、`joined.log` |
| 撤销映射与改权限 | 同址重建使旧槽身份失效。仍有效的槽按当前区间权限装入 | `remap.log` 保留新页的 `0x5c`，`mprotect.log` 和 `nx.log` 验证硬件缺页 |
| 设备读错与超时 | 槽保存原数据并随请求换票号。持续失败由任务清理释放槽 | `timeout.log`、`read-retry.log`、`permanent-read-error.log` |
| 分配失败 | 驱动缓冲区保留完整读回。回收后重试安装，同步换出候选页时占用另一槽。无候选时由失败清理释放原槽 | `pressure-reclaim.log`、`pressure-anonymous.log`、`pressure-exhausted.log` |

持有换页内容的槽拒绝用户态单扇区原始写入。验收器检查 `EBUSY` 和槽内内容。在当前单活动请求的 ATA 驱动下，重映射对照覆盖旧完成晚于同址新映射的顺序，槽代数还用于识别已复用的槽。 [宿主验证](../os/swap_in_scheduling_test.py)

### 页表根何时切换

1. 打开 `irq-deferred.log`，沿同一票号找 `swap-in: block`、`ata-async: release` 与 `swap-in: complete`。计算任务的 `B`、`W` 标记应出现在读者等待期间。用 `sync.log` 比较 `swap: in` 和计算任务开始的顺序。 [调度夹具](../os/tests/paging/swap_in_schedule.asm)
2. 在 `qian_enter_task` 和 `qian_resume_kernel` 查找写 `CR3` 的位置。进入 ring 3 时加载所选任务的用户页表根，缺页使该任务交回调度器时恢复内核根。内核在 IRQ 完成后用保存的用户页表根定位并安装映射，再进入读者时加载读者的根。`scheduler-test` 串口里的 `scheduler: dispatch` 及 `cr3` 字段可以核对两个独立任务使用不同页表根。 [用户态切换汇编](../os/src/user.S) · [调度实验](../os/README.md#单核抢占调度)

### 修改现有 PTE 后何时需要 `invlpg`

1. 运行 `python os/build.py advanced-test`。查找同一个 `CR3` 下把页表项改为只读的用例。预热过的写翻译经 `invlpg` 清除后，读操作仍成功，写操作触发保护缺页。 [页表权限对照](experiments/paging-and-tlb.md#15-页权限与本地-tlb)
2. 在换页和回收路径中找页表项清除后归还帧的顺序。目标根当前活动时，内核先用 `invlpg` 清除该地址的本地 TLB 翻译。对当前未活动的根，这个单核路径依赖下次加载 `CR3` 时刷新普通用户页的翻译。 [映射撤销](../os/src/memory.rs)

### 为什么完整读入之后才能发布映射

1. 比较可回收干净归档页和无候选两组。沿同一票号数齐八条扇区传输，再查找 `page-cache: reclaim`、`swap-in: reclaim retry`、`swap: in` 的顺序。预期可回收组使用已读入内核缓冲区的整页完成安装，无候选组进入 `ENOMEM` 的缺页清理。读者恢复前，数据需完整复制到新帧，再将页表项设为有效，避免其他共享此页表的线程读到未填完的页。 [低内存夹具](../os/tests/paging/swap_in_pressure.asm) · [页表安装实现](../os/src/memory.rs)
2. 对照单次和持续读错组。单次错误应更换票号并沿用原槽，持续错误结束读者后应归还槽和物理帧。在 `joined.log` 查找两个线程共用票号的 `joined=true`。`mprotect.log` 应恢复只读映射，`remap.log` 应出现 `swap-in: stale`，随后读者从新映射读出预期值。 [并发与映射变更夹具](../os/tests/paging/swap_in_threads.asm)

## VM 性能基准

在仓库根目录运行宿主侧的 VM 基准。R2 的换入时间线由 QEMU 来宾中的串口与运行 tick 度量，VM 基准的计时来自宿主进程。

```sh
cargo bench -p qian-cli --bench vm
```

[VM 基准方法与实测报告](22-vm-performance.md)
