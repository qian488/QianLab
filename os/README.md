# QEMU 裸机主机

QEMU 以 BIOS 模式启动 x86-64 Rust 内核。内核可以运行 Qian 电子卡带，也可运行 `demo.qian` 和 VGA 方块来检查基本设备与异常处理。

## 安装依赖

将 Python 3.10+、NASM、Rust stable 和 `qemu-system-x86_64` 加入 `PATH`。Ubuntu 可以安装 `nasm` 和 `qemu-system-x86`。Windows 可用 `winget install --id NASM.NASM --exact` 和 `winget install --id SoftwareFreedomConservancy.QEMU --exact`，然后根据安装位置补充 `PATH`。

```sh
rustup target add x86_64-unknown-none
rustup component add llvm-tools
```

## 千言微型计算机（QianOS 1.0 全栈体验）

```sh
python os/build.py computer --release
python os/build.py computer-test
python os/build.py computer-test --release
```

`computer` 启动完整的 QianOS 1.0 用户态微型计算机：内核装载 initramfs 中的 ring 3 启动器 `/bin/init` 与 ring 3 Qian VM 播放器 `/bin/vm`（基于 `os/userland/`），挂载持久化 ATA 数据盘 `os/target/computer/saves.img`（复用内核 CRC32 redo 日志事务），将语言前端、虚拟游戏机卡带（《灯径》《星匣》）、`qian-raster` 16 色 3D 帧与 `qian native --target qian-os-elf` 编译出的原生 ELF64 统一在独立用户态进程中运行。交互模式下可用 `1`–`4` 或方向键+空格启动各应用，`ESC` 返回主菜单，`Q` 安全关机。

`computer-test` 执行三轮冷启动全栈验收：
1. **首启**：验证 ring 3 `qian native` 递归 ELF、ring 3 `/bin/vm` 运行《星匣》前半程并将进度经 ATA redo 日志原子落盘、以及 16 帧 32×20 与 1 帧 64×64 `qian-raster` 画面哈希与宿主完全一致；
2. **冷重启持久化**：复用同一块 ATA 数据盘重启，确认 `/bin/init` 与 `/bin/vm` 恢复《星匣》存档并续跑后半程（逐帧与最终存档和 CLI 一致），再运行 40 帧《灯径》并复核末帧 VGA 截图哈希；
3. **交互菜单验收**：以 PS/2 QMP 按键验证主菜单已显示 `[SAVED]` 标记、按 `4` 拉起原生 ELF 返回菜单、按 `Q` 干净关机，三轮均精确恢复全部物理页基线。

## 构建与运行

从仓库根目录执行。

```sh
python os/build.py run --cartridge
python os/build.py run --cartridge examples/lantern.qian
cargo run -p qian-cli -- compile examples/lantern.qian -o target/lantern.qbc
python os/build.py run --cartridge target/lantern.qbc
```

省略卡带路径时，`--cartridge` 使用 `examples/lantern.qian`。`.qian` 在构建时编译，`.qbc` 直接嵌入 `os/target/console.img`。选择 `build` 可仅生成镜像。运行后在 QEMU 窗口内使用方向键或 WASD，空格是动作键。PIT 每 100 毫秒启动一次逻辑帧。内核在 `present()` 时将 32×20 的调色板索引画面放大到 320×200 VGA。

不带 `--cartridge` 的 `run` 启动设备诊断镜像 `os/target/os.img`。

```sh
python os/build.py check
python os/build.py build
python os/build.py run
python os/build.py smoke --count 5
```

`check` 检查构建依赖，`run`、`smoke` 和 `replay` 还会检查 QEMU。加入 `--release` 可使用优化后的内核构建。Windows PowerShell 可继续使用 `powershell -File os/build.ps1 -Action Smoke -Count 5`，或用 `-Action Run -Cartridge examples/lantern.qian` 启动卡带。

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

- `boot.asm`（Stage 1 MBR，512 B @ `0x7c00`）与 `stage2.asm`（Stage 2 @ `0x9000`，避开 SMP trampoline `0x8000`）构成两阶段高内存引导器：启用 A20、设置 VGA 320×200、采集 E820 内存图至 `0x5000`，经 16 KiB 中转缓冲将内核从 LBA 3+ 搬运至 `0x100000..0x1e0000`（896 KiB 窗口，约原 458 KiB 窗口的两倍），随后构建前 2 MiB 恒等映射并进入 64 位长模式。
- `kernel.ld` 固定内核基址 `0x100000` 与 `0x1e0000` 上界，保持物理帧池起点 `FIRST_FREE = 0x200000` 不变。`allocator.rs` 将低端内存（`0x10000..0x7e000`）与扩展内存（`align_up(__bss_end, 4096)..0x200000`）串联为 >1 MiB 的 2 MiB 以下恒等映射内核堆，使 ATA DMA 与 VirtIO-Blk split-virtqueue 均无需地址翻译；BSP 栈位于 `0x7e000..0x9e000`（128 KiB）。
- `build.rs` 把诊断脚本或卡带字节码嵌入镜像，内核同时支持 Legacy PCI VirtIO-Blk（`0x1af4:0x1001`）块设备与崩溃一致性持久化文件系统 QianFS。

实验环境为 QEMU PC、SeaBIOS 和传统 VGA/PS/2 设备。

## 自动验证

GitHub Actions 的 `qemu-check` 作业执行同一套 smoke 命令。每次冷启动校验两行启动信息、Qian 输出 `42` 和定时器中断。随后用 QEMU 控制接口发送右方向键、空格、A 键及 F1，并检查串口位置与颜色记录、画面中的像素变化和无效指令异常。

```sh
python os/build.py smoke --cartridge --count 1
python os/build.py replay --cartridge target/lantern.qbc --buttons 0,16,0,8,0
```

卡带 smoke 从 QEMU 控制接口发送按下和松开的事件，检查 PS/2 掩码与 VGA 截图。`replay` 在无窗口环境启动指定镜像，每帧依次输入一个掩码。串口记录从 1 开始的帧号、输入掩码和 640 个调色板索引按行计算的 32 位 FNV-1a 哈希。回放器核对最后一帧的 VGA 截图与哈希，并将截图和日志写入 `os/target/replay/`。

串口和 QEMU 错误日志、按键前后的 PPM 截图都写入 `os/target/smoke/`。CI 会保存该目录为工作流附件。

## 内存管理与用户态实验

```sh
python os/build.py memory-test
python os/build.py memory-test --release
```

同一个实验镜像在 32 MiB 和 64 MiB 的 QEMU 配置下启动。内核根据 E820 内存图分配页，切换到自己的页表，验证两个虚拟地址指向同一物理页，以及释放的页可以再次分配。两个 ring 3 程序使用相同的虚拟地址读取各自的字节 `A` 和 `B`，通过 `int 0x80` 输出，并以状态 `7` 退出。

每次启动单独触发一种缺页，覆盖已撤销的映射、用户态读取内核页、写只读页和从不可执行页取指。测试核对缺页向量、错误码与 `CR2`。日志位于 `os/target/memory/debug/` 和 `os/target/memory/release/`。 [内存管理实施设计](../docs/17-kernel-memory-design.md) · [用户态实验路线](../docs/16-low-level-roadmap.md#用户态与系统调用)

## 裸机原生程序

```sh
python os/build.py native-test --release
python os/build.py native-test --release --source crates/qian-cli/tests/fixtures/native-sum.qian
```

`native-test` 用 `qian native --target qian-os` 和 NASM 把脚本编译为平坦二进制，再将其嵌入 `os/target/native.img`。内核为每个程序建立独立页表。代码放入只读可执行页，栈放入可写不可执行页，两者各占 4 KiB。原生程序按 QianOS 的 `int 0x80` 约定交付一个 `i64` 结果和退出状态。

每次启动先让两个独立的 ring 3 程序分别触发 `#PF` 和 `#UD`。内核记录故障、切回内核页表并回收出错程序，再启动编译后的脚本。正常结束、溢出和指令预算耗尽分别用状态 `0`、`4` 和 `5` 验证，错误路径保留空输出。内核态异常进入停机路径。日志位于 `os/target/native/` 的对应构建配置子目录。

在 Linux x86-64 上运行 `python os/build.py native-test --release --linux` 可同时链接并运行 Linux ELF，需要 `cc`。该命令比较 VM、裸机程序和 ELF 的整数结果及退出状态，并核对 VM 与 Linux ELF 的标准错误。 [原生编译命令](../spec/cli.md#原生编译)

## 单核抢占调度

```sh
python os/build.py scheduler-test
python os/build.py scheduler-test --release
```

实验镜像 `os/target/scheduler.img` 在单个 vCPU 上轮转运行两个 ring 3 任务。PIT 频率为 100 Hz，每两个用户态时钟中断结束一个时间片。内核保存通用寄存器、x87/SSE 状态和硬件返回帧，切换 `CR3` 后用 `iretq` 恢复相应任务。QEMU 使用固定指令计时来稳定复现切换顺序。

第一组用例要求 A 在计算循环中被抢占，B 在 A 结束前输出。两个任务恢复后检查自己的通用寄存器、XMM 寄存器、用户栈和同一虚拟地址上的不同私有数据。第二组用例让一个任务触发缺页，另一个从保存的上下文继续执行。每组结束时核对可用物理页数。串口日志位于 `os/target/scheduler/debug/` 和 `os/target/scheduler/release/`。

## 阻塞式键盘读取

```sh
python os/build.py keyboard-test
python os/build.py keyboard-test --release
```

用户程序用 `int 0x80` 发出 `read_key()`，调用编号 `3` 放在 `RAX` 中。收到的 PS/2 Set 1 按下扫描码通过 `RAX` 返回。队列为空时，受调度的任务保存系统调用后的完整上下文并等待。IRQ1 将按键放入队列，调度器按等待顺序为每个扫描码唤醒一个任务。同步原生运行模式在队列为空时返回 `-11`（`EAGAIN`）。

测试由 QMP 发送真实按键，验证已有按键直接返回、空队列阻塞后唤醒，以及两个等待者分别收到 `a` 的 `0x1e` 和 `b` 的 `0x30`。阻塞用例在读者休眠期间运行一个计算任务。恢复后的读者检查通用寄存器、XMM、栈和私有页，测试结束时核对可用物理页数。串口日志位于 `os/target/keyboard/debug/` 和 `os/target/keyboard/release/`。

## 静态 ELF64 程序

```sh
python os/build.py elf-test
python os/build.py elf-test --release
python os/build.py run --release --elf path/to/program.elf
```

装载器接受使用 QianOS `int 0x80` ABI 的小端 x86-64 静态 `ET_EXEC` 文件。当前上限为 256 KiB、16 个程序头和 256 个装载页。装载器先校验入口和 `PT_LOAD`，再分配和映射用户页，按文件提供的入口进入 ring 3。未由文件填充的段内存初始为零，包括 `.bss`。栈使用独立的可写不可执行页，并保留一页保护区。

测试用 NASM 和 Rust 工具链的 `rust-lld` 独立链接程序。用例覆盖跨页代码与数据、`.bss`、非法 ELF 拒绝、CPU 页权限和装载中途的物理页耗尽。串口日志位于 `os/target/elf/debug/serial.log` 和 `os/target/elf/release/serial.log`。 [样例汇编](tests/elf/program.asm) · [链接脚本](tests/elf/program.ld)

## 只读 initramfs

```sh
python os/build.py fs-test
python os/build.py fs-test --release
python os/build.py run --release --initramfs os/target/fs/release/initramfs.cpio
```

内核读取内嵌的未压缩 cpio `newc` 归档，并从 `/bin/init` 装载使用 QianOS ABI 的静态 ELF64。测试生成的归档和串口日志保存在 `os/target/fs/` 的相应构建目录。自备归档可使用同一个 `run --initramfs` 入口，实际归档大小还受 BIOS 镜像装载窗口约束。 [文件 ABI、实验判据和实现原理](../docs/experiments/initramfs.md)

## 按路径启动子进程

```sh
python os/build.py process-test
python os/build.py process-test --release
```

在 initramfs 启动模式下，用户程序可以用 `spawn` 从归档启动子进程，得到 PID，再通过 `wait` 等待其退出。实验覆盖独立地址空间和描述符表、退出状态、异常终止与资源回收。测试生成的归档和日志在 `os/target/process/` 的相应构建目录。 [系统调用约定与验证原理](../docs/experiments/process-lifecycle.md)

## 匿名管道

```sh
python os/build.py pipe-test
python os/build.py pipe-test --release
```

用户程序用 `pipe` 创建一对描述符，再用 `spawn_with_fd` 把其中一个端点交给子进程。QEMU 验证阻塞读取、阻塞写入、环形回绕和端点退出。宿主根据串口状态注入按键，日志保存在 `os/target/pipe/` 下。 [系统调用约定、实验判据和原理](../docs/experiments/anonymous-pipe.md)

## 用 exec 替换进程映像

```sh
python os/build.py exec-test
python os/build.py exec-test --release
```

`exec` 为原 PID 装载新 ELF 并生成入口参数栈。父进程通过管道收到新程序的结果，再通过 `wait` 取得原 PID 的退出状态。同一测试镜像在 3 MiB 与 4 MiB 的 QEMU 中运行，观察装载失败与成功时的页数及描述符行为。两种内存配置的串口日志保存在 `os/target/exec/` 下。 [系统调用约定、实验判据和原理](../docs/experiments/exec.md)

## 匿名内存与按需分配

```sh
python os/build.py vmem-test
python os/build.py vmem-test --release
```

`map_anon` 保留进程的虚拟地址范围。ring 3 程序首次读写时，CPU 产生缺页，内核为该页分配内存后恢复原指令。`unmap` 回收驻留页和空页表。串口日志保存在 `os/target/vmem/` 下。 [系统调用约定、缺页错误码和实验判据](../docs/experiments/demand-paging.md)

## fork 与写时复制

```sh
python os/build.py fork-test
python os/build.py fork-test --release
```

常规 QEMU 对照比较建立子进程、子进程写共享页及父进程复用独占帧时的页数。3 MiB 对照令子页表创建耗尽物理帧，再释放一段匿名内存重试。串口记录保存在 `os/target/fork/` 下。 [系统调用约定、页表原理和实测结果](../docs/experiments/fork-cow.md)

## 匿名共享内存

```sh
python os/build.py shmem-test
python os/build.py shmem-test --release
```

共享匿名区通过 `fork` 继承同一个匿名对象。QEMU 对照同一次 `fork` 后共享与私有写入的行为，并验证父子先后缺页时映射同一物理帧。串口记录位于 `os/target/shmem/`。 [共享对象、缺页与回收](../docs/experiments/shared-memory.md)

## 共享内存上的 futex

```sh
python os/build.py futex-test
python os/build.py futex-test --release
```

`futex_wait` 比较共享字的值，并在匹配时阻塞调用进程。`futex_wake` 按共享对象和字节偏移匹配等待者。实验覆盖写者先发布与读者先入队的两种顺序，串口记录位于 `os/target/futex/`。 [系统调用约定、交错与验证](../docs/experiments/futex.md)

## 同步、内存与设备实验

下列命令默认运行 Debug 镜像，加 `--release` 运行 Release 镜像。各实验的串口日志和测试镜像保存在 `os/target/` 下。

| 命令 | 对照 |
| --- | --- |
| `python os/build.py timed-futex-test` | [显式唤醒与 PIT 到期](../docs/experiments/timed-futex.md) |
| `python os/build.py atomic-lock-test` | [非原子更新与原子锁](../docs/experiments/atomic-lock.md) |
| `python os/build.py poll-test` | [两条管道的就绪、挂断与 EOF](../docs/experiments/poll.md) |
| `python os/build.py descriptor-test` | [描述符重定向及管线退出](../docs/experiments/descriptor-pipeline.md) |
| `python os/build.py file-mapping-test` | [文件页复用与私有写入](../docs/experiments/file-mapping.md) |
| `python os/build.py runtime-disk-test` | [从单独的 IDE 数据盘读取指定扇区](../docs/experiments/runtime-disk.md) |

## QianOS 实验索引

下表对应 20 项基础实验。每条命令默认运行 Debug 镜像，加 `--release` 切换配置。CI 执行两种配置并保存各用例的串口日志。 [实验设计](../docs/18-qianos-experiment-designs.md) · [实测记录](../docs/IMPLEMENTATION_STATUS.md#qianos-内核实验) · [底层实验学习路线](../docs/20-low-level-learning-path.md)

| 编号 | 实验和复现命令 |
| --- | --- |
| 1–4 | `python os/build.py sync-test` · [优先级继承、futex 迁移、持锁者死亡与加权调度](../docs/experiments/sync-scheduling.md) |
| 5–6 | `python os/build.py execution-test` · [用户线程、TLS 和两种系统调用入口](../docs/experiments/user-execution.md) |
| 7–9 | `python os/build.py async-disk-test` · [ATA IRQ、超时与 DMA](../docs/experiments/ata-async-dma.md) |
| 10–12 | `python os/build.py storage-test` · [块缓存、刷盘和跨扇区恢复](../docs/experiments/storage-cache-write-recovery.md) |
| 13 | `python os/build.py file-cache-budget-test` · [文件页回收与 COW](../docs/experiments/paging-and-tlb.md#13-文件干净页与私有-cow-页) |
| 14–15 | `python os/build.py advanced-test` · [A/D 位和保持 CR3 的本地 TLB 失效](../docs/experiments/paging-and-tlb.md#14-硬件-accessed-与-dirty-位) |
| 16–17 | `python os/build.py paging-test` · [匿名页换出与磁盘文件缺页合并](../docs/experiments/paging-and-tlb.md#16-匿名页换入与换出) |
| 18–20 | `python os/build.py smp-test` · [双核启动、内存顺序与 TLB shootdown](../docs/experiments/smp.md) |

## 内存压力实验

以下五个入口均在 CI 运行 Debug 和 Release。每个入口默认运行 Debug，加 `--release` 可复现 Release。

```sh
python os/build.py memory-pressure-test
python os/build.py mixed-pressure-test
python os/build.py page-reclaim-policy-test
python os/build.py io-scheduling-test
python os/build.py pressure-scheduling-test
```

打开 `os/target/<实验名>/{debug,release}/`。`summary.json` 汇总宿主验证结果。每份串口日志旁的同名 `.run.json` 保存 QEMU 启动命令、构建配置、启动镜像和所用数据盘启动前的 SHA-256。串口文件见下表。

| 实验名 | 串口文件 | 对照内容 |
| --- | --- | --- |
| `memory-pressure` | `serial.log`、`no-candidate.log`、`swap.log`、`swap-{read,write}-{once,permanent}.log`、`swap-slot-lifecycle.log` | 3 MiB 下的自动回收、无候选时的 `ENOMEM`、匿名页换入换出、读写错误和槽位回收 |
| `mixed-pressure` | `{1,2,4}-{explicit,automatic}.log` | 3 MiB 下比较 1、2、4 个数据帧和两种回收入口，记录缺页、装入、换页、ATA 扇区命令和结束资源 |
| `page-reclaim-policy` | `{fixed,fifo,clock}-{1,2,4}.log` | 3 MiB 下比较固定顺序、FIFO 和 Clock 的淘汰次序与重装次数 |
| `io-scheduling` | `sync.log`、`irq.log`、`irq-timeout.log`、`irq-retry.log`、`irq-permanent-error.log` | 4 MiB 下比较同步 PIO 和受控 IRQ 文件缺页等待期间计算任务的运行 tick，并验证读失败与退出 |
| `pressure-scheduling` | `serial.log` | 3 MiB 下同一次启动完成 IRQ 等待、回收归档页、安装磁盘文件页、匿名页换出换入与槽位回收 |

综合实验以零张空闲页进入磁盘缺页，使用测试门槛延后驱动处理已经到达的 IRQ。该夹具的匿名换页使用同步 ATA PIO。 [内存压力实验计划](../docs/19-memory-pressure-plan.md) · [实测记录](../docs/IMPLEMENTATION_STATUS.md#内存压力研究阶段) · [综合实验读法](../docs/20-low-level-learning-path.md#7-跟踪一次完整的内存压力实验)

## 异步匿名页换入

在 initramfs 中写入 `/etc/swap-in-mode` 可选择同步读取、IRQ PIO 或受控 IRQ PIO，分别用于基线、实际异步读取和顺序验证。 [启动配置与实验步骤](../docs/21-async-swap-in.md)

```sh
python os/build.py swap-in-scheduling-test
python os/build.py swap-in-scheduling-test --release
```

串口日志位于 `os/target/swap-in-scheduling/{debug,release}/`。 [日志阅读步骤](../docs/21-async-swap-in.md#动手验证)

## 双核用户态调度

从仓库根目录运行自动夹具，或用自己的 initramfs 中的 `/bin/init` 启动双核进程模式。

```sh
python os/build.py smp-scheduler-test
python os/build.py smp-scheduler-test --release
python os/build.py run --initramfs archive.cpio --smp 2
```

自备归档沿用 QianOS 的静态 ELF64 与 cpio `newc` 约定。`--smp` 接受 `1` 或 `2`，省略 `/etc/smp-scheduler-mode` 时从 `/bin/init` 进入进程模式。两核运行用户任务，BSP 在当前批次的核心离开用户态后按队列顺序处理陷入。 [归档要求](#只读-initramfs) · [调度与失效协议](../docs/23-smp-user-scheduling-plan.md)

自动夹具在 `os/target/smp-scheduler/{debug,release}/` 生成 `summary.json`、各组串口、同名 `.run.json` 和每种实验模式的 `<mode>.img`。`.run.json` 保存指向该镜像的 QEMU 启动命令、构建配置和镜像 SHA-256，有数据盘时同时保存其启动前的 SHA-256。`pinned-2cpu.log` 记录会合与抢占，`migrate-2cpu.log` 记录停止与跨核派发。`shootdown-timeout-2cpu.log` 记录停止超时、TLB 确认超时、匹配确认和同根任务恢复。`process-2cpu.log` 的 `vector=0x81` 记录两核的 `SYSCALL` 陷入。 [读日志步骤](../docs/20-low-level-learning-path.md#9-双核任务何时交出页表和物理帧) · [实现状态](../docs/IMPLEMENTATION_STATUS.md#双核用户态调度)

## 双核独立调度与跨核唤醒

从仓库根目录运行集成验收，或用自备 initramfs 中的 `/bin/init` 启动独立调度。

```sh
python os/build.py smp-concurrency-test
python os/build.py smp-concurrency-test --release
python os/build.py run --initramfs archive.cpio --smp 2 --smp-concurrent
```

自备归档可使用 `--smp 1` 单核运行。省略归档内的 `/etc/smp-scheduler-mode` 时，`--smp-concurrent` 选择独立调度，单独使用 `--smp` 选择原批次调度。普通进程模式允许同页表根的线程并行运行。运行时间查询由当前核心直接应答。`mprotect` 和 `munmap` 可在对端仍处于用户态时更新页表，并等待远端失效确认。`fork`、COW 和 `exec` 在更新页表前等待同根核心切回内核 `CR3`。 [归档要求](#只读-initramfs) · [R5 当前实现](../docs/24-smp-concurrent-kernel-plan.md#当前实现与证据)

运行结果位于 `os/target/smp-concurrency/{debug,release}/`。在 `concurrent-gate-2cpu.log` 中追踪 CPU 0 等待期间 CPU 1 的抢占和系统调用。在 `concurrent-shootdown-2cpu.log` 中查看两页失效、旧帧保留和归还。在 `concurrent-process-2cpu.log` 中沿票号查找 AP 阻塞、BSP 处理 ATA IRQ、页安装和 AP 恢复。`concurrent-futex-2cpu.log` 记录两核交替阻塞与唤醒。`process-comparison.json` 汇总同一负载在批次调度与独立调度下的输出、退出状态、扇区序列和资源计数。

普通进程的范围失效记录在 `concurrent-vmem-{tighten,unmap,relax}-2cpu.log`。每组摘要的 `serial` 字段指向通过验收的那次启动。沿同一地址空间和代数检查 `vmem shootdown`、`vmem ack` 与 `vmem complete`。撤销映射时，`vmem: unmap` 在匹配确认后记录帧数变化。接着核对目标线程的缺页错误码或写入结果。

`concurrent-cow-2cpu.log` 记录两个同根线程在首次提交前对同一私有页触发写缺页。沿两条停帧记录检查一次 `cow: write ... mode=copy`，然后查看两个写入结果、独立 `fork` 子进程的原值校验和页帧归还。这个专用夹具关闭 LAPIC 用户时间片，将两个线程的写入保持在各自已进入的时间片内。

## 四核进程调度

```powershell
python os/build.py run --initramfs app.cpio --smp 4 --smp-balanced
python os/build.py smp-scaling-test
python os/build.py smp-scaling-test --release
python os/build.py smp-scaling-bench --release
python os/build.py smp-scaling-bench --release --smoke
```

`balanced-process` 支持 1 至 4 个 vCPU。归档中的 `/etc/smp-ready-policy` 可设为 `static`、`steal` 或 `affinity`，默认使用 `steal`。`static` 将任务留在分配的核，`steal` 允许空闲核接手其他核的就绪任务。PID 1 固定在 BSP。

正确性摘要保存在 `os/target/smp-scaling/{debug,release}/summary.json`。在 `skew-steal-4cpu.log` 中用 PID 和派发序号配对 `smp-scale: migrate` 与目标核派发，再查找源核上一次停止记录。在 `vmem-release-4cpu.log` 中沿同一个失效代数核对延迟确认、三核确认和四帧归还。完整基准报告、原始数据和时间线保存在 `os/target/smp-scaling-bench/release/`。 [实现与实测](../docs/25-smp-scaling-plan.md#实现与本地结果)

## CPU 亲和调度

使用 `affinity` 时，阻塞结束的任务优先回到上一执行核。空闲核可接手已积压或等待满两个 PIT tick 的任务。`/etc/smp-ready-lock` 可设为 `shared` 或 `per-cpu`，省略时选择 `per-cpu`。逐核队列锁保护候选快照，实际派发仍由运行时锁提交。

```powershell
python os/build.py smp-locality-test
python os/build.py smp-locality-test --release
python os/build.py smp-locality-bench --release --smoke
python os/build.py smp-locality-bench --release
```

`os/target/smp-locality/{debug,release}/correctness.json` 保存验收结果。沿 `park-window-2cpu.log` 中的 PID 与就绪代数可以看到任务入队、预约、跨核 IPI 和派发。`independent-root-4cpu.log` 记录延迟一条 TLB 失效确认期间，独立地址空间的缺页和分配结果。Release 的 `report.md` 链接每种负载的时间线和原始采样。快速基准单独写入 `release/smoke/`。 [R8 设计与实测](../docs/26-smp-scheduler-locality-plan.md)

## R9 调度器扩展与 R10 内存/TLB 扩展

R9 已把跨核唤醒和迁移通知送入固定容量的每核事件邮箱。R10 已加入每核空闲帧缓存、有界帧批量分配和大范围 CR3 刷新。两项实现都保留 R8 的代数复核、页表根保护和回退路径。

设计与验收指标见 [R9 调度器扩展计划](../docs/27-scheduler-scalability-plan.md) 和 [R10 每核内存与 TLB 计划](../docs/28-percpu-memory-tlb-plan.md)。

R10 的 SMP 辅助分配路径使用有界每核帧缓存，并在延迟确认夹具中使用四帧批量探针。日志中的 `smp: memory: frame-cache` 给出缓存命中、补充、溢出归还和缓存页数量。大范围失效会使用当前 `CR3` 刷新，小范围继续使用逐页 `invlpg`。性能矩阵暂时保持原有分配语义，避免改变历史吞吐基线。

## R11 地址空间事务与 R12 多核缺页

R11 为页表根登记身份、版本、活动 CPU 和事务 ID。撤销映射后，旧帧要等到收到匹配的远端 TLB 确认才归还。R12 的并发缺页和异步换入记录根版本和请求身份。ATA 异步服务可在 `RUNTIME` 锁外运行，安装页表项前会再次核对映射和请求。 [R11 实现](../docs/29-address-space-transactions-plan.md#当前实现状态) · [R12 阶段结论](../docs/30-page-fault-transaction-plan.md#阶段结论)

```powershell
python os/build.py smp-r12-test --smoke
python os/build.py smp-r12-test --release --smoke
python os/build.py smp-r12-test --release
```

短矩阵覆盖同根 COW、跨根换入、换入期间 `exec`、文件页与共享页缺页、迟到的设备完成及资源清理。完整 Release 运行将 COW 和跨根换入分别扩展到 10,000 轮和 100,000 轮。`os/target/smp-r12/{debug,release}/` 保存 `summary.json` 和串口日志，短矩阵写入对应的 `smoke/` 子目录。 [更多复现命令](../docs/30-page-fault-transaction-plan.md#复现入口)

## 双核性能基准

从仓库根目录运行快速验收或完整 Release 基准。

```sh
python os/build.py smp-performance-test --release --smoke
python os/build.py smp-performance-test --release
```

每项负载分别使用 R5 单核、R4 双核批次、R5 双核轮询和 R5 双核原子序号等待。四项负载覆盖整数计算、跨核 futex、内存压力下的异步匿名页换入，以及同地址空间的系统调用等待。完整运行每个配置预热两次，采集九轮计时与九轮较短的诊断记录，各轮轮换配置顺序。快速验收缩短负载，每个配置运行一轮计时和一轮诊断。R5 自备归档可在 `/etc/smp-stop-wait` 写入 `epoch` 启用序号等待。 [负载和测量方法](../docs/24-smp-concurrent-kernel-plan.md#r6-双核性能基准)

结果位于 `os/target/smp-performance/{debug,release}/`，快速验收写入其中的 `smoke/`。打开 `report.md` 查看吞吐 p50、延迟 p50/p95、锁等待和同根重查，并跟随配置链接打开每核事件时间线。用 `summary.json` 查看采样、校验和、时钟偏移和原始事件。同名 `.run.json` 保留启动命令与镜像校验和，可配合串口日志复核单次运行。

## R14–R27 现代内核深水区（高内存引导、VirtIO-Blk/Net、QianFS v2、TCP/HTTP、Buddy/Slab、信号、PCI IRQ Reactor、ELF64 动态链接、机内自托管编译与 `native --opt`）

```sh
rustc --edition=2021 --test os/src/qfs.rs -o /tmp/qian-qfs && /tmp/qian-qfs
rustc --edition=2021 --test os/src/net.rs -o /tmp/qian-net && /tmp/qian-net
rustc --edition=2021 --test os/src/buddy.rs -o /tmp/qian-buddy && /tmp/qian-buddy
python os/build.py virtio-blk-test --release
python os/build.py virtio-net-test --release
python os/build.py net-boot-test --release
python os/build.py tcp-http-test --release
python os/build.py httpd-test --release
python os/build.py smp-httpd-test --release
python os/build.py qfs-test --release
python os/build.py smp-qfs-test --release
python os/build.py buddy-signal-test --release
python os/build.py reactor-test --release
python os/build.py dynlink-test --release
python os/build.py selfhost-test --release
python os/build.py native-opt-test --release
python os/export_kernel_traces.py
```

- **R14-A 两阶段高内存引导器**：`os/boot.asm` + `os/stage2.asm` 将内核移至 `0x100000..0x1e0000`（896 KiB，1,792 扇区上限），兼顾 2 MiB 以下 >1 MiB DMA 恒等映射堆与既有全部物理页基线（`7648` / `15840` / `224` / `480` / `7646`）。
- **R14-B Legacy PCI VirtIO-Blk DMA 驱动**：`os/src/virtio_blk.rs` 实现 PCI 枚举、BAR0 I/O、4 KiB 对齐 split virtqueue 环与 4 KiB DMA 中转缓冲，开放 53–56 号系统调用（`SYS_VBLK_INFO`/`READ`/`WRITE`/`FLUSH`），由独立 `VBLK_DEVICE` 锁保护。`virtio-blk-test` 覆盖 PCI 发现、4 KiB DMA 读写刷盘、越界 `-22` 检查与冷重启逐字节校验。
- **R15 全局 `RUNTIME` 锁拆分深化**：在 `os/src/process/concurrent.rs` 中将 `record_stop` 与首次静默检查合并为单次 `RUNTIME` 持锁（非争用路径持锁往返减半），通过 `smp::address_space::active_mask(root)` 对同根等待做无锁原子自旋，并将 53–62 / 64–70 号存储与网络系统调用在钉住并静默目标 `root` 后完全移出 `RUNTIME` 锁执行。`smp-qfs-test` 在双核并发模式验证两核同时执行锁外 QianFS 写/读/列目录与冷重启持久化。
- **R16/R17 QianFS v2 与统一 VFS**：`os/src/qfs.rs` 支持 11 直接块 + 1 一级间接块（单文件上限 `136,704 B`）、小文件全数据 Redo 日志与大文件 `data=ordered` + 元数据 Redo 日志；`os/src/files.rs` 将 `/disk/...` 接入统一 `open/read/write/close` 文件描述符层。`qfs-test` 四轮冷启动覆盖 10 KiB 间接块 VFS 读写与全块回收、已提交日志回放（`seq=99`）与残缺日志丢弃。
- **R18 Legacy PCI VirtIO-Net 与轻量协议栈**：`os/src/virtio_net.rs`（`0x1af4:0x1000` 双 RX/TX split-virtqueue DMA 驱动）+ `os/src/net.rs`（Ethernet / ARP / IPv4 / ICMP / UDP），开放 64–67 号锁外系统调用（`SYS_NET_INFO`/`PING`/`UDP_SEND`/`UDP_RECV`）。`virtio-net-test` 在 QEMU user-net 下完成真实 ARP 网关解析、ICMP `ping 10.0.2.2` 与宿主机↔Ring-3 双向 UDP 校验。
- **R19 QianOS 2.0 端到端闭环与 `/bin/sh`**：`os/src/process/lifecycle.rs` 支持从 `/disk/...` 直接 `spawn`/`exec` 原生 ELF64；新增 10 KiB 零依赖 Ring-3 交互/脚本化 Shell `os/userland/src/bin/sh.rs`。`net-boot-test` 完成两轮冷启动：首启 UDP 拉取 `native.elf` 与 `comet.qbc` 落盘，次启拔除网卡离线直接 `exec` 原生 ELF 并由 Ring-3 `/bin/vm` 渲染 16 帧（`hash=d24ada7e`）。
- **R20 内核 TCP 状态机与 HTTP/1.0 客户端**：`os/src/net.rs` 新增 RFC 793 客户端 TCP 状态机（`SYN_SENT → ESTABLISHED → CLOSED`、伪首部校验和、多 MSS `PSH|ACK` 按序重组与 `FIN|ACK` 挥手）及 HTTP/1.0 解析器，开放 68 号锁外系统调用 `SYS_NET_HTTP_GET` 与 `/bin/sh` `http` 命令。`tcp-http-test` 对接真实宿主机 Python `ThreadingHTTPServer`，经 HTTP/1.0 下载 2,048 B 文本与 5,012 B `comet.qbc` 落盘并运行验证。
- **R21/R22 内核被动打开 TCP 服务端、动态 API 与双核 SMP 并发服务**：`os/src/net.rs` 实现 RFC 793 服务端被动打开（`LISTEN → SYN_RCVD → ESTABLISHED`）、≤1,440 B 多 MSS 分片发送与对端 `ACK` 确认、以及主动关闭（`FIN_WAIT_1 → FIN_WAIT_2 → CLOSED`），开放 69–70 号锁外系统调用；Ring-3 `/bin/httpd`（`os/userland/src/bin/httpd.rs`）同时提供动态 JSON 接口 `/api/status`、`/api/files` 与锁外 QianFS v2 静态文件读取。`httpd-test` 验证单核静态服务与 404；`smp-httpd-test` 在 2-CPU SMP 模式下由 CPU 1 跑 `/bin/httpd`（12 次锁外网络/存储调用）并发响应宿主机 4 个实时 HTTP 请求，同时 CPU 0 跑 `/bin/worker`（34 次锁外 QianFS 写/读调用）持续更新 `/www/live.txt`，精确恢复全部 7,643 个物理页。
- **R23 Order 0–8 Buddy + 256B Slab 分配器与 POSIX 信号**：`os/src/buddy.rs` 实现 256 页二进制伙伴分裂/合并与 256B 对象 Slab 缓存（含整页归还 Buddy），独立单测 2/2 通过；`os/src/user.rs` + `os/src/interrupts.rs` 实现 `SYS_KILL`（71）、`SYS_SIGACTION`（72）、`SYS_SIGRETURN`（73）用户态信号跳板帧（保存/恢复全部 GPR）与 PS/2 `Ctrl-C` `SIGINT`。`buddy-signal-test` 验证 `splits=12, coalesces=12, slabs_reclaimed=2`、`SIGUSR1 + sigreturn` 零破坏返回、`SIGTERM (143)` 与真实 QMP `Ctrl-C SIGINT (130)`（物理页 `7648/7648`）。
- **R24 PCI IRQ 异步 VirtIO 与多连接 `poll()` Socket Reactor**：解除 8259 PIC IRQ 9–11 屏蔽并挂载向量 41–43 的真实 PCI 硬件中断处理；`os/src/net.rs` 扩展为 6 槽位并发 TCP 连接池并接入统一文件描述符 `OpenBacking::TcpSocket`（`SYS_SOCK_LISTEN=75`、`SYS_SOCK_ACCEPT=76`、`SYS_NET_IRQ_COUNT=77`）与 `poll()` 阻塞唤醒。`reactor-test` 验证单进程 `/bin/reactor` 经 `poll()` 同时服务 3 路宿主机并发 TCP 客户端并记录 20+ 次真实 PCI 硬件中断（物理页 `7648/7648`）。
- **R25 ELF64 动态链接器与共享只读代码物理帧**：`os/src/elf.rs`（8/8 独立单测）解析 `ET_DYN` 共享库、`PT_DYNAMIC`、`DT_SYMTAB`/`DT_STRTAB`/`DT_RELA` 与 `R_X86_64_RELATIVE`/`GLOB_DAT`/`JUMP_SLOT`；`SYS_DLOPEN`（78）与 `SYS_DLSYM`（79）装载真实 `rust-lld -flavor gnu -shared` 链接的 `libqian.so`，多个独立 CR3 进程共享同一批只读代码物理帧并各自隔离私有可写 `.data`/`.got` 页（`dynlink-test`，物理页 `7648/7648`）。
- **R26 机内自托管编译器 `/bin/qianc` 与 `qian native --opt`**：将 `crates/qian-frontend` 与 `crates/qian-vm` 字节码编码器彻底 `no_std + alloc` 化，新增 Ring-3 机内编译器 `/bin/qianc`（`os/userland/src/bin/qianc.rs`）；`selfhost-test` 在 QianOS 内将 4,113 B 现代 Qian 源码 `examples/comet.qian` 现场编译为 `/disk/bin/comet.qbc` 并交由 Ring-3 `/bin/vm` 渲染 16 帧（`hash=d24ada7e`，`7645/7645`）。`crates/qian-cli/src/native.rs` 新增 `--opt` 优化流水线（SSA 基本块常量折叠、代数化简、DCE、基本块预算合并 `52→10` 与线性扫描寄存器分配 `rbx`/`r15`）；`native-opt-test` 实测裸机 QEMU RDTSC `33,957,475 → 10,463,955` 周期（**3.25× 提速**，输出 `2204327` 逐位一致，`7648/7648`）。
- **R27 Kernel Lab 2.0（10 大视图 + SSE 实时 QEMU 遥测桥）**：运行 `python os/export_kernel_traces.py` 导出全部 R1–R31 真实 QEMU Release 数据至 `web/kernel-lab/data/traces.json`，打开 `/web/kernel-lab/` 即可交互体验全部 10 大视图（含 View 9 Buddy/Slab/断电/TCP 丢包/LRU 交互沙盒，与 View 10 R11–R31 TSC 火焰图及 `EventSource("/api/qemu/stream")` 实时串口遥测桥）。
- **R28 一体化 QianOS 发行版与 `POST /api/compile`**：`python os/build.py distro --release` 启动整合 `/bin/sh`（新增 `write` / `compile` / `chain`）、`/bin/qianc`、`/bin/vm`、`/bin/httpd`、`/bin/reactor`、`libqian.so` 与持久化 QianFS 磁盘的 2-CPU SMP 系统；宿主机访问 `http://127.0.0.1:8080/` 可直接向 QEMU 内提交 `.qian` 源码由 `/bin/qianc` 编译落盘运行。`distro-test`（Debug/Release）覆盖两轮冷重启（首启 `POST /api/compile` → 次启拔除网卡离线运行持久化卡带，物理页 `7643/7643`）。
- **R29–R30 硬件 IOAPIC、BGA 800×600×32 线性帧缓冲、`epoll` 与 TCP AIMD**：`os/src/ioapic.rs` 与 `os/src/lfb.rs` 通过零帧消耗静态 PML4[257] MMIO 窗口映射硬件 IOAPIC（`0xFEC0_0000`）、LAPIC（`0xFEE0_0000`）与 Bochs VGA 800×600×32 真彩线性帧缓冲；开放 `SYS_EPOLL_CREATE/CTL/WAIT`（80–82）、`SYS_HW_IOAPIC_LAB`（83）、`SYS_GFX_COMPOSITE`（84），并在 `os/src/net.rs` 落地 RFC 5681 AIMD 滑动窗口（6/6 独立单测）及 `os/src/buddy.rs` 连续 DMA 页分配（3/3 独立单测）。`hw-modern-test`（Debug/Release）验证 IOAPIC 路由 PIT GSI 2 → `0x50` + LAPIC EOI、800×600 双窗合成器 QMP 截屏验真与 `epoll` 管道/TCP 复用（物理页 `7648/7648`）。
- **R31–R32 免 NASM/ld 统一原生后端 `qian-codegen` 与 `/bin/qiancc`**：`crates/qian-codegen`（`no_std + alloc`）集成基本块常量折叠、`rbx`/`r15` 线性扫描寄存器分配、直接 x86-64 机器码编码器与静态 ELF64 生成器，同时支持 `ElfTarget::QianOs`（`int 0x80`）与 `ElfTarget::Linux`（内置无 libc 有符号 `i64` 打印与 `syscall`）；`qian native --emit-elf` 可免外部汇编器/链接器直出可执行 ELF64，机内 `/bin/qiancc` 在 `bootstrap-test` 中编译出 4,517 B 原生 ELF64（421 B `.text`，`regs=3`）并立即 `chain` 输出 `2204327`（`7645/7645`）。
- **R33 真实 ACPI RSDP/RSDT/XSDT/MADT 解析与 UEFI (OVMF) 引导**：`os/src/acpi.rs`（2/2 独立单测）动态扫描 BIOS RSDP 并经零帧消耗物理窗口遍历 RSDT/XSDT 解析 MADT，使 `os/src/ioapic.rs` 动态获取 `lapic_addr`、`ioapic_addr` 与 `pit_gsi=2`；新增零外部依赖 64 位 UEFI Bootloader `os/uefi-boot/`（`x86_64-unknown-uefi`），`python os/build.py uefi-test`（Debug/Release）在真实 Tianocore OVMF 上完成 1280×800 GOP 线性帧缓冲绘制、ACPI 2.0 XSDT/MADT（2 CPU）解析与 `ExitBootServices` 切入长模式。
- **R34 安全隔离（ASLR + `rlimit`）、RFC 1035 DNS 与多包在途窗口 TCP**：`SYS_GETRANDOM`（85）与 `SYS_DLOPEN(base=0)` 基于硬件 `RDTSC` + SplitMix64 实现随机化共享库加载；`SYS_SET_RLIMIT`（86）强制执行 `RLIMIT_AS` 内存页上限（返回 `-12 ENOMEM`）与 `RLIMIT_CPU` 时间片配额（触发 `SIGXCPU=24` 退出码 `152`）；`SYS_NET_DNS`（87）实现 UDP RFC 1035 DNS A 记录解析（`net.rs` 7/7 单测），并将 `tcp_respond_and_close` 升级为 `in_flight>=2` 多包在途滑动窗口。`security-net-test`（Debug/Release）全项验真且物理页 `7648/7648` 守恒。
- **R35 BIOS + UEFI (OVMF) 双固件主内核链式引导**：`os/uefi-boot/src/main.rs` 通过 `EFI_SIMPLE_FILE_SYSTEM_PROTOCOL` 从 FAT32 ESP 读取完整主内核 `\EFI\BOOT\QIANOS.BIN`，在 `GetMemoryMap` + `ExitBootServices` 后写入标准 `QMMP` E820 交接块（`0x5000`）与 `QUBI` UEFI BootInfo（`0x5a00`，含 RSDP 与 1280×800 GOP 信息），安装 64 位 GDT 与 `0..1 GiB` 恒等页表并远跳 `0x08:0x0010_0000`；主内核 `os/src/acpi.rs` 自动优先采纳 `QUBI` RSDP（含 ACPI 2.0 XSDT/MADT），无缝拉起 IOAPIC 与 Ring-3 `/bin/init`。`python os/build.py uefi-test`（Debug/Release）全项验真（`output=350`, `pages=14363/14363`）。
- **R36 真实 800×600×32 PS/2 鼠标/键盘交互式图形桌面**：新增 `os/src/mouse.rs`（i8042 AUX IRQ 12 鼠标驱动 + `SYS_MOUSE_STATE=88`），在 `os/src/lfb.rs` 内置 8×8 ASCII 位图字体、任务栏、Z-Order 焦点高亮双窗（Terminal & 32×20 放大卡带窗口）与鼠标箭头光标合成器（`SYS_GFX_DESKTOP=89`），并新增 Ring-3 `/bin/desktop`（`os/userland/src/bin/desktop.rs`）。支持 `python os/build.py desktop --release` 本地交互体验，以及 `python os/build.py desktop-test`（Debug/Release）QMP 真实鼠标拖拽、点击切换焦点、终端实时键入与 800×600 PPM 像素 Diff 验收（`pages=7648/7648`）。
