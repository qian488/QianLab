# 实现与验证状态

## 项目结论

Qian Lab 已经具备从 `.qian`、编译器和 Qian VM 到 WebGL、QEMU 和 QianOS 的可复现实验链路。QianOS 的 20 项基础实验以提交 `76ee80c` 为验证基线，在 Windows QEMU TCG 的 Debug 与 Release 配置通过，并由 CI 重复执行。

QianOS 用于研究页表、进程、设备和调度机制。它是研究型实验内核，支持的设备模型、地址范围和资源规模由各实验夹具定义，当前结果不代表通用生产级操作系统能力。

| 范围 | 实现 | Windows 本地验证 |
| --- | --- | --- |
| 编译器与 CLI | 数组、对象、可选类型标注、标准库、源位置诊断 | 工作区测试、Clippy、格式检查和原有示例 |
| 虚拟机与调试 | ISA 1 兼容、ISA 2 集合指令、执行预算、单步、断点、栈和局部变量快照 | 指令与资源边界测试、调试会话端到端测试、no_std 构建与测试 |
| Web Playground | 真实 CLI 会话、NDJSON 回放、多个方块及像素动画 | 8 项协议测试和 6 项 Chromium 测试，含 WebGL 画布截图回归 |
| QEMU 裸机 | BIOS 启动、串口、定时器及键盘中断、VGA、异常处理、同源 VM | Debug 和 Release 各五次冷启动，串口、按键、截图像素和异常均通过 |

浏览器自动化覆盖 Chromium 的软件 WebGL。跨平台 CI 和发布入口见 [测试计划](09-test-plan.md) 和 [发布手册](10-release-runbook.md)。QEMU 操作与本地日志位置见 [裸机实验说明](../os/README.md)。

## 虚拟游戏机（里程碑 1–3）

《灯径》可在网页或 QEMU 通关。Windows 本地运行 9 项 Chromium 端到端用例，覆盖整局游戏、逐帧核对画面、自制卡带的空白首帧和文件导入导出。用同一份预编译卡带、同一组输入回放，浏览器实际 Canvas 和 QEMU 都与 CLI 的 40 帧哈希逐帧一致。QEMU 另通过两次卡带冷启动，覆盖按键按下和松开、VGA 缩放和画面变化。 [路线图](14-console-roadmap.md)

独立播放器完成 4 项 Chromium 测试，覆盖 WebAssembly 通关回放、版本化卡带导出和导入、移动端触控、断网刷新及离线编译。M3 阶段现已补齐 `sprite(x, y, rows)` 像素精灵、`tone(freq, duration)` 短音效（浏览器 Web Audio 方波 + QEMU PC Speaker PIT 通道 2）、16 槽位确定性存档 `save(slot, value)`/`load(slot)`（浏览器 `localStorage` + CLI/QEMU `--save`）及第二款示例卡带 [《星匣 · Star Vault》](../examples/starfall.qian)。`tests/console-parity.py` 实测 Desktop CLI、Wasm 运行时与 QEMU VGA 在《灯径》40 帧（终帧 `b88f43b9`）与《星匣》首次运行 10 帧（终帧 `6ab5f716`、存档 `1,10,8,1,8,...`）及载入存档后续跑 8 帧（终帧 `f1b2eb40`、存档 `1,10,6,2,10,...`）全部逐帧一致。 [构建命令](../README.md#分发独立播放器)

## 底层实验

| 实验 | 实现与验证 |
| --- | --- |
| 内存管理 | Debug 和 Release 镜像都在 32 MiB 与 64 MiB QEMU 中运行，分别识别 7,648 与 15,840 个可分配页。双映射读回同值，回收的物理页可以复用。撤销映射后，`#PF` 的 `CR2` 为 `0x40001000`。 |
| 用户态 | 两个 ring 3 程序在同一虚拟地址得到各自的数据，经系统调用输出 `A` 和 `B`，退出状态均为 `7`。CPU 拦截读取内核页、写只读页和从不可执行页取指，错误码分别为 `0x5`、`0x7` 和 `0x15`。 |
| 原生编译 | 支持有符号除法（含除零与 `i64::MIN / -1` 检查）、多参数函数调用、递归、调用深度保护与 16 字节栈对齐；`os/build.py native-test` 全部 15 项用例在 Qian VM 与 QianOS ring 3 中输出与退出状态逐一一致。 |
| CPU 软件渲染 | 10 项像素测试通过，含 16 色 VGA 调色板量化（`CONSOLE_PALETTE`/`--vga16`）与 32×20 像素屏桥接。比较《像素轨道》第 1 和第 16 帧时，所有平坦区域像素与 Chromium WebGL 的各 RGB 通道差均不超过 1。 |

原有 10 次 QEMU 设备冷启动、两次《灯径》卡带冷启动、QEMU 与 CLI 的 40 帧回放对照，以及 10 项 Playground 浏览器测试均通过。 [实验路线](16-low-level-roadmap.md) · [查看命令](../README.md#继续探索底层)

## 裸机原生运行与故障恢复

`native-sum.qian` 在 Qian VM、Alpine Linux 的 x86-64 ELF 和 QianOS 的 ring 3 中均输出 `55`，退出状态为 `0`。QianOS 的 Debug 和 Release 另对照了负数、`i64` 最小值、溢出、出错后丢弃暂存输出、预算耗尽和无输出等用例。

同一次 QEMU 启动先恢复用户态 `#PF` 和 `#UD`，两次回收前后都保有 7,648 个可用页。之后编译后的程序正常运行。内存实验也验证了三种用户态页权限故障后的继续运行。《灯径》仍与 CLI 的 40 帧回放逐帧一致。 [运行命令](../os/README.md#裸机原生程序)

## 单核抢占调度

QEMU Debug 和 Release 都记录了 A 第一次被抢占时的系统调用计数为 `0`，随后 B 在 A 退出前完成。两个任务各自检查了恢复后的通用寄存器、XMM 寄存器、用户栈和私有页，分别输出 `65` 和 `66`。故障用例中的另一个任务在 `#PF` 后继续运行并输出 `67`。两组用例均回到 7,648 个可用物理页。 [运行命令](../os/README.md#单核抢占调度)

## 阻塞式键盘读取

QEMU Debug 和 Release 都通过了已入队、读取阻塞和 FIFO 唤醒三组实验。空队列使读者阻塞，另一任务在按键前完成。键盘中断后读者在原页表下恢复。两个等待者依次各收到一个扫描码，全部任务结束后恢复到 7,648 个可用物理页。 [运行命令](../os/README.md#阻塞式键盘读取)

## 静态 ELF64 装载

Rust 的 7 项解析测试与 QEMU Debug、Release 的 9 项装载用例通过。独立链接的程序从 `0x40005010` 进入 ring 3，验证跨页数据和清零的 `.bss` 后输出 `55`。截断、非法入口、可写且可执行的段、同页重叠和侵入栈保护区均被拒绝。

装载中途耗尽物理页时，失败前后都剩 6 页。释放测试预留页后恢复到 7,648 页。两次段权限缺页均回收了用户地址空间，随后重新加载的有效 ELF 正常输出 `55`。 [运行命令](../os/README.md#静态-elf64-程序)

## 只读 initramfs

Debug 和 Release QEMU 都从 cpio `newc` 归档装载 `/bin/init`。用户程序通过 `open`、`read`、`close` 验证跨页路径和数据、短读、EOF、独立偏移、描述符耗尽和槽位复用。跨入未映射页的读取返回 `EFAULT`，已映射字节和文件偏移都保持原值。复用同一个 ELF 并将归档最后一个数据字节从 `W` 改为 `X`，校验和从 `201292` 变为 `201293`。两组均以状态 `0` 退出，物理页恢复到 7,648。另通过 4 项归档解析测试。 [实验设计、ABI 与复现](experiments/initramfs.md)

## 子进程生命周期

Debug 和 Release QEMU 验证了按路径创建子进程、阻塞等待指定 PID、读取已退出子进程的状态，以及用户态 `#UD` 后继续运行。驱动在相应的父子进程都进入等待后才注入按键。PID 1 依次收到 `43`、`42` 和 `EIO`，随后接管 PID 5 留下的 PID 6 与 PID 7，分别回收状态 `42` 和 `47`。PID 1 输出 `4242` 并退出后，内核清理仍在等待键盘的 PID 8，可用物理页恢复到 7,648。 [实验设计、ABI 与复现](experiments/process-lifecycle.md)

## 匿名管道

Debug 和 Release QEMU 均验证了对端写入、读取、故障和关闭触发的四次唤醒，挂起的调用分别返回 `1`、`8`、`EPIPE` 和 EOF。用户程序逐字节核对环形回绕后的 24 字节数据。跨页复制失败返回 `EFAULT`，下一次有效操作仍能完成原定传输。全部端点释放后，管道和描述符槽位可复用，可用物理页回到 7,648。 [实验设计、ABI 与复现](experiments/anonymous-pipe.md)

## 进程映像替换

同一 `exec` 测试镜像在 3 MiB QEMU 中装载大映像时返回 `ENOMEM`，失败前后均剩 204 个可用页。原程序继续运行，再装载小映像。在 4 MiB 中，大映像直接接管执行。两种配置均核对新页表、参数栈、旧描述符的文件偏移和管道端点。PID 1 收到 `C` 与 EOF，并按原 PID 回收退出状态 `37`。可用物理页分别恢复到 224 和 480。 [实验设计、ABI 与复现](experiments/exec.md)

## 匿名内存与按需分页

QEMU 保留 8 个虚拟页时的空闲物理页数为 7,640。两个首次访问跨过 2 MiB 边界，各分配一个数据页和一张末级页表。解除整段映射后，四页都归还。子进程在同一虚拟地址上验证了私有数据。只读写入、撤销后读取和对匿名页取指触发预期的用户态故障。实验结束后，空闲物理页恢复至 7,648。 [缺页错误码、实测页数与复现](experiments/demand-paging.md)

## fork 与写时复制

QEMU 在创建子进程时共享 5 个数据页并新增 7 个页表页。直接写入与文件读入用户缓冲区分别复制 1 页。子进程退出后，父进程写入独占帧不再分配物理页。3 MiB 对照两次返回 `ENOMEM`，每次失败前后均有 5 个空闲页。解除一段映射后重试成功，最终恢复到 224 个空闲页。 [实测页数、ABI 与复现](experiments/fork-cow.md)

## 匿名共享内存

QEMU 在同一次 `fork` 后验证共享页的写入可见性和私有页的写时复制。子进程撤销第二个共享页后，父进程首次访问该页时复用同一物理帧。实验还覆盖失败 `exec` 后读取原数据、成功 `exec` 释放继承引用，以及最后一个对象释放后的物理页回收。启动与退出时均有 7,648 个可用页。 [共享帧生命周期与复现](experiments/shared-memory.md)

## 共享内存上的 futex

单核 QEMU 的 Debug 和 Release 均验证了先唤醒时的值比较、先入队时的阻塞，以及按入队顺序进行的两次单人唤醒。相邻字、同址独立对象与零计数的唤醒均返回 `0`。两个被唤醒的进程都读到预期状态和共享数据，最终空闲物理页恢复至 7,648。 [交错对照、调用约定与复现](experiments/futex.md)

## 同步、内存与设备实验

以下六项均通过本地 QEMU 的 Debug 和 Release 验证。各次启动退出后都恢复至 7,648 个可用物理页。

| 实验 | 观测结果 |
| --- | --- |
| [定时 futex](experiments/timed-futex.md) | 短等待者在 tick 4 超时，同一 tick 的显式唤醒恢复长等待者。跨过原截止 tick 40 后再唤醒，返回 `0` |
| [用户态原子锁](experiments/atomic-lock.md) | 两个进程各递增 8 次，使用原子锁时结果为 `16`，控制读写交错的非原子版本结果为 `8` |
| [双管道 poll](experiments/poll.md) | 轮流放行写者时只报告对应描述符。一字节缓冲与写端挂断可同时报告，读空后再读返回 EOF |
| [描述符重定向与管线](experiments/descriptor-pipeline.md) | 两个独立 ELF 通过重定向完成 `qian!` 到 `QIAN!`。保留额外写端时，读者在该端关闭后才收到 EOF |
| [文件按需分页](experiments/file-mapping.md) | 独立打开且使用不同虚拟地址的映射复用同一文件帧。私有写入复制一页，只读写入与跨过 EOF 的整页访问均触发预期缺页 |
| [运行期磁盘读取](experiments/runtime-disk.md) | 只改数据盘 LBA 7 的一个字节，校验和从 `64879` 变为 `64880`。注入该扇区的设备读错误后，LBA 31 仍可读取 |

## QianOS 内核实验

以下 20 项实验在 Windows 本地 QEMU TCG 的 Debug 和 Release 配置通过。测量值来自夹具指定的负载和虚拟机配置。 [实验命令和编号](../os/README.md#qianos-实验索引)

| 编号 | 观测结果 |
| --- | --- |
| 1–4 | 中优先级任务在场时，继承让高优先级等待从 12 tick 降到 0。futex 迁移让多余的重新阻塞从 3 次降到 1 次。持锁者死亡后可以修复记录，跳过一致性确认会使锁进入不可恢复状态。一次加权对照的 700 个用户 tick 分配为 100、200 和 400 |
| 5–6 | 线程在同一页表下经 PIT 抢占交错执行，各自保留栈和 TLS。`INT 0x80` 和 `SYSCALL` 都通过立即返回、超时与同伴唤醒测试 |
| 7–9 | IRQ15 驱动读者从阻塞恢复，抑制完成通知会在 PIT 截止后复位控制器。跨 64 KiB 边界的 PCI IDE DMA 与 PIO 逐字节一致，DMA 路径读取 0 个数据端口字 |
| 10–12 | 两块 LRU 缓存将六次读请求产生的设备读从 6 次降到 4 次。FLUSH 注错后重试成功并可冷启动读回。预构造盘状态验证了 redo 回放、重复恢复和错误日志拒绝 |
| 13–15 | 文件页预算从两页缩到一页后，装入次数从 2 增至 3，私有 COW 修改保留。两轮 A/D 取样均得到 `0x00/0x20/0x60`。保持同一个 `CR3` 改为只读并失效后，读取成功，写入触发保护缺页 |
| 16–17 | 匿名页经过 ATA 写出、回收和缺页换入后逐字节一致。磁盘文件在两个地址空间首次缺页时共用一张 I/O 票号和同一帧。首次设备错误的重试和持续失败的退出路径均通过 |
| 18–20 | 辅助核在独立栈上处理 IPI。每组 10,000 轮的有序 store/load 对照均未出现两个读者同时读到旧值。远端失效确认前只能分配其他帧，确认后能取回旧帧，辅助核重读撤销地址时触发缺页 |

## 内存压力研究阶段

当前阶段研究文件页回收、匿名页换出和磁盘 I/O 怎样影响任务调度。单核用户缺页处理已接入干净归档页回收和私有匿名页换出。已有显式回收、显式换页和异步磁盘读入实验可以作为对照。 [学习路线](20-low-level-learning-path.md#5-物理页紧张时什么能丢弃什么要保存)

以下自动回收和换页用例在 3 MiB 的 QEMU 来宾中通过 Debug 和 Release 验证。 [运行命令与日志位置](../os/README.md#内存压力实验)

| 用例 | 串口与宿主验证结果 |
| --- | --- |
| 干净归档页自动回收 | 真实分配失败后回收两张不同归档页。再次访问被回收的页时重新装入并读到原值，匿名页保持原值 |
| 分配失败且无回收候选 | 内核记录 `ENOMEM`，清理失败进程后恢复到 224 张空闲物理页 |
| 私有匿名页自动换出 | 两次分配压力各换出一张已修改页并释放一帧。两次换入都核对 4096 字节和写权限，驱动重用同一换页槽 |
| 单次 ATA 写错与读错 | 写错和读错分别在各自用例中出现一次，重试后换页完成。宿主比较设备访问扇区序列与最终磁盘内容 |
| 持续 ATA 写错与读错 | 写错组重试后终止故障任务，未提交换出槽。读错组重试后终止故障任务并丢弃槽 0。两组均恢复到 224 张空闲页 |
| 换页槽生命周期 | `unmap` 与子进程退出各归还一次槽 0。同址重新映射读取初始数据，测试结束恢复到 224 张空闲物理页 |

`mixed-pressure-test` 在 Debug 和 Release 分别通过 6 个组合。1／2／4 页预算的缺页数为 `9/7/4`，归档页装入数为 `6/6/3`，换出数为 `3/0/0`，换入数为 `2/0/0`。自动组的重试数为 `8/5/0`。宿主逐阶段核对显式和自动组的页面使用结果，结束均为 224 张空闲物理页、0 个占用槽。

`page-reclaim-policy-test` 在两种构建配置各通过 9 个组合。四页预算下，序列 `ABCDEBFB` 使 FIFO 装入 7 次、回收 3 次，Clock 装入 6 次、回收 2 次。9 组均恢复到 224 张空闲页。

`io-scheduling-test` 在 4 MiB 的 QEMU 来宾中验证五组对照。同步 PIO 读取期间，另一个任务运行 `0` 个用户态 tick。受控 IRQ 文件缺页等待期间，该任务运行 `4` 个 tick。超时与单次设备读错可用新请求票号重试，持续读错仅终止读者，五组均恢复到 480 张空闲页。门槛延后驱动处理已经到达的 IRQ。

`pressure-scheduling-test` 在 3 MiB 的 QEMU 来宾中通过 Debug 和 Release。每次启动连接异步磁盘文件缺页与同步匿名换页。触发 IRQ 等待时剩余零张空闲帧，PID 2 在测试门槛释放前运行 4 个用户态 tick。票号 1 完成时回收归档页 A，将同一帧用于磁盘文件页 D。首次写 Y 把 X 换出到槽 0，再读 X 把 Y 换出到槽 1 并读回槽 0。用户夹具逐字节验证数据，`unmap` 丢弃槽 1，退出时恢复到 224 张空闲页。 [运行与读日志](20-low-level-learning-path.md#7-跟踪一次完整的内存压力实验)

### 计划验收指标

| 指标 | R1-B 要求 | R1-C 及以后 |
| --- | --- | --- |
| 文件页 | 自动回收后再次缺页，数据逐字节一致 | 统计每次重新读取和共享帧复用 |
| 匿名页 | 已修改值在文件页回收后保持不变 | 自动换出后换入逐字节一致，权限保持一致 |
| 设备 I/O | 记录 ATA 读请求和失败结果 | 增加写出、读回、重试和槽位归属 |
| 资源回收 | 启动与结束空闲物理页数一致 | 换页槽和物理帧最终全部归还 |
| 调度 | 记录 I/O 等待期间的 PIT tick | 验证可运行计算任务持续推进 |

五个入口已加入 CI 的 Debug 和 Release 配置。FIFO／Clock 的量化差异和磁盘读写故障仍分别使用各自的对照夹具。 [内存压力实验计划](19-memory-pressure-plan.md)

## 异步匿名页换入与性能对照

R2 的 13 项用例在 QEMU TCG 的 Debug 和 Release 通过。同步读回时计算任务在请求期间运行 0 个用户态 tick，受控 IRQ 等待期间运行 4 个。超时和单次读错更换票号，持续读错后释放原槽。同页缺页在两个线程之间合并为一次整页读取，`mprotect` 恢复当前只读权限，换入后的匿名页仍拦截取指，同址重映射丢弃旧完成。零空闲帧时，回收干净归档页或换出另一张匿名页可为已读数据腾出帧。无候选时记录 `ENOMEM` 并清理换页槽。 [配置、验收步骤与命令](21-async-swap-in.md)

R3 在优化构建中建立了整数循环、函数调用和集合操作的吞吐基线。CPU 采样后移除了函数调用中的临时参数向量。四轮对照的函数调用吞吐中位数从每秒 55.47 百万条指令升至 59.83 百万条，同轮另外两组吞吐各低约 2%。 [基准方法与完整对照](22-vm-performance.md)

## 双核用户态调度

R4 使用 ring 3 任务验证单核顺序与双核会合、每核 LAPIC 抢占、双向迁移以及同一用户页表下的远端 TLB 失效。常规进程夹具在两个核心上执行用户线程和独立进程。BSP 在两核退出当前批次的用户态后依次处理陷入，运行 futex、管道、COW、磁盘文件缺页和异步换入路径。`process-2cpu.log` 的 `vector=0x81` 和 `summary.json` 的 `syscall_instructions` 均记录了 BSP 和 AP 的 `SYSCALL` 入口。 [复现命令与日志](../os/README.md#双核用户态调度)

`smp-scheduler-test` 的 Debug 和 Release 各通过七组用例，空闲页均恢复到 7,646。迁移组观察到两个任务分别沿 `0 → 1 → 0` 和 `1 → 0 → 1` 运行，校验和为 `36000000` 与 `36000001`。超时组先让正常停止收集路径等待 100 个 PIT tick，确认在途任务仍占用 AP，页表根和目标帧仍保留。撤销映射后注入过期 TLB 确认，再用正式的等待路径等待 100 tick。两次分配探测均获得其他帧。实际 IPI 确认匹配后原帧才可复用，AP 访问旧地址触发 `0x4` 缺页。此前报告 `L` 的同根任务从保存的停点恢复并报告 `S`。 [设计与验证边界](23-smp-user-scheduling-plan.md) · [宿主验证](../os/smp_scheduler_test.py)

## 双核独立调度与跨核唤醒

R5 的独立调度夹具验证一核停在陷入处理点时，另一核继续抢占并完成运行时间查询。普通进程模式支持同根线程并行运行，常规陷入等待同根核心切回内核 `CR3` 后由原核持共享锁提交。双核夹具确认 AP 等待匿名页换入时 BSP 上的任务继续运行，设备完成后按原票号唤醒 AP 上的任务。 [实现细节](24-smp-concurrent-kernel-plan.md#当前实现与证据)

普通进程的 `mprotect` 和 `munmap` 已接入范围 TLB 失效。两页跨越 2 MiB 边界，目标核在保持原 `CR3` 的同一时间片内执行 `invlpg`。BSP 收紧权限时 AP 写入产生 `0x7` 缺页，撤销映射时 AP 读取产生 `0x4` 缺页。撤销组在匹配确认后归还 2 张数据帧和 2 张末级页表帧，同址新映射读到零值。AP 放宽权限时，BSP 成功写入两页。 [用例与日志读法](24-smp-concurrent-kernel-plan.md#当前实现与证据)

`smp-concurrency-test` 在本地 Debug 和 Release 各通过 25 组。五组 I/O 故障和内存压力覆盖读错重试、持续读错、超时、同址重映射和低内存回收。双核 futex 用例运行 1,000 轮，两核各完成 500 次阻塞和匹配唤醒。正常结束的用例恢复空闲物理页基线。`fork`、COW 和 `exec` 仍等待同根核心切回内核页表。新 COW 用例验证两个同根写缺页只复制一次，原子序号模式覆盖 COW、范围失效和停帧超时。 [复现命令](../os/README.md#双核独立调度与跨核唤醒) · [宿主验证](../os/smp_concurrency_test.py)

R6 用计算、futex、低内存异步换入和同地址空间争用四项负载比较 R5 单核、R4 双核批次调度、R5 双核轮询和 R5 双核原子序号等待。性能镜像在计时窗口内暂停常规串口输出，诊断轮次将事件导出为逐核时间线。 [测量方法与本地结果](24-smp-concurrent-kernel-plan.md#r6-双核性能基准)

## 四核进程调度

R7 的普通进程模式支持 1 至 4 个 vCPU，验证了 AP→AP 迁移及三目标 TLB 失效。Debug 和 Release 各通过 10 组验收。相同计算负载下，固定分配的四核吞吐为双核的 1.80 倍。初始分配偏斜时，空闲核接手的吞吐为四核固定分配的 2.39 倍。 [实现与本地结果](25-smp-scaling-plan.md#实现与本地结果) · [复现命令](../os/README.md#四核进程调度)

## CPU 亲和、定向唤醒与逐核就绪队列

R8 增加显式 `affinity` 策略，阻塞任务恢复后优先回到最近运行核，积压任务可由空闲核接手。每个待派发项最多持有一个目标核预约。逐核队列锁模式在运行时锁外读取候选快照，在锁内复核并取得执行权。Debug 与 Release 各通过 17 项 QEMU 验收，覆盖两种锁模式各 1,000 轮 futex 交接、最终空闲检查后的定向 IPI、任务退出并复用槽位后的快照复核，以及 TLB 确认等待期间独立页表根的缺页分配。 [R8 设计、实测与覆盖范围](26-smp-scheduler-locality-plan.md#实现与本地结果)

完整 Release 矩阵覆盖五种负载和 720 次 QEMU 启动。四核逐核锁组的偏斜计算吞吐是 `static` 的 2.37 倍，纯 futex 的 IPI 中位数从 `static` 的 1,128 降到 531，迁移中位数为 0。纯 futex 和混合负载的恢复 p95 达到 `static` 的 1.72 和 2.09 倍，混合组计算吞吐为 `steal` 的 78.9%。三项采纳门槛未达到，`affinity` 需在归档中显式启用。 [本地 Release 报告](../os/target/smp-locality/release/report.md)

## R9 与 R10 第一实施版

R9 已把跨核唤醒、迁移和重新调度通知转为每核固定容量事件邮箱。邮箱事件携带 PID、就绪代数和来源核，邮箱满时回退到普通 IPI，调度器仍按原有状态完成最终复核。R10 已增加每核空闲帧缓存、有界批量分配和大范围 CR3 刷新路径。缓存只保存已确认空闲帧，批量失效完成前继续保留旧帧。

两项工作的设计、回退策略和量化验收条件见 [R9 计划](27-scheduler-scalability-plan.md) 与 [R10 计划](28-percpu-memory-tlb-plan.md)。R9 的全局运行时锁拆分、R10 的相邻范围合并和完整低内存性能矩阵属于下一阶段优化，当前 R8 的 `affinity` 仍是显式实验配置。

R10 已实现有界帧批量分配、每核 SMP 辅助帧缓存和大范围 CR3 刷新路径。缓存只由现有 `Memory` 方法在运行时锁内访问，缓存页计入资源基线，延迟 TLB 夹具记录批量探针和缓存统计。性能采样暂时关闭缓存以保持与 R8 的历史基线一致，缺页主路径仍使用原有全局分配器。

R9 与 R10 的当前实现通过了 Debug、Release 的 `smp-test`、`smp-scheduler-test`、`smp-concurrency-test` 和 R8 locality 的 17 项验收。Release locality 短基准完成 72 次启动，包含计算、偏斜计算、futex、换入和混合负载。完整 R9 尾延迟矩阵和 R10 低内存性能矩阵仍按各自计划单独采样。

## R11 地址空间事务与 R12 多核缺页

R11 建立了按页表根登记的身份、版本、活动 CPU 位图和事务 ID。`mprotect` 与 `munmap` 在发布范围失效前登记事务。需要回收的旧帧在收到匹配的远端 TLB 确认后归还。 [R11 实现](29-address-space-transactions-plan.md#当前实现状态)

R12 将并发缺页、写时复制（COW）和异步换入拆为准备、执行和发布。数据帧复制和异步 ATA 服务可在 `RUNTIME` 锁外推进，发布前复核页表根、版本和请求身份。已有 Release 长跑完成 10,000 轮同根 COW 和 100,000 轮跨根换入，两组均恢复到 7,646 个空闲物理页，换入组的换页槽占用归零。 [R12 实验记录](30-page-fault-transaction-plan.md#当前实现状态)

R12 在提交 `be0f9ba` 完成阶段复验。本地 Debug 和 Release 短矩阵通过，GitHub Actions 另通过两种构建的 `fork-test`。两批四页跟踪的合计持锁降幅为 51.9% 和 33.5%，50% 门槛未稳定达到。 [CI 记录](https://github.com/qian488/QianLab/actions/runs/49202635776/job/151363515118) · [R12 阶段结论](30-page-fault-transaction-plan.md#阶段结论)

## 内核模块化、R10/R11 深化与 R12/R13 性能进阶

在 `ba81cd8` 之后完成了内核核心热点文件的模块化拆分与多核锁路径深化：

- **内核结构减负**：将 `os/src/memory.rs` 拆为 `frames`、`reclaim`、`swap`、`user_io`、`backing_map` 五个子模块；将 `os/src/user.rs` 拆出 `user/abi.rs`；将 `os/src/process.rs` 拆出 `fault`、`ipc`、`lifecycle`；将 `os/src/process/concurrent.rs` 拆出 `mailbox.rs`、`disk.rs`、`range.rs`。全部 5 组 `cfg` 矩阵在 `RUSTFLAGS="-D warnings"` 与 `cargo fmt --check` 下通过，Debug 与 Release 的 `smp-r12-test --smoke`（12/12）均通过。
- **R10 与 R11 推进**：将每核 `SpinLock<FrameCache>` 与无锁 `total_available` 原子计数下沉到 `FrameAllocator`，接入 SMP 缺页无锁热路径 `try_allocate_data` / `release_cached`（全局池耗尽时自动回流缓存帧，保持精确帧复用探针与零误报 `ENOMEM`）；在 `smp/shootdown.rs` 落地同根相邻区间合并器 `RangeCoalescer`；在 `smp/address_space.rs` 为每个 `RootRecord` 引入独立根锁。
- **R12/R13 性能攻坚**：在非 `locked` 模式下将 `SYS_SWAP_OUT` 的 8 扇区 ATA PIO 写出与 `FLUSH_CACHE` 移出全局 `RUNTIME` 锁，前置 `prepare_fault` 的无锁 `swap_key` 判定，并在 `complete()` 对已钉住的匿名/文件缺页省去冗余 `regions.lock()` 重扫；同时将 R13 `split-command-frame`（ATA PIO 直写目标物理帧）移植为显式 opt-in 模式。与历史 R11（`136cc48`）的正式九轮 Release 对照实测如下：
  - **全窗口 `RUNTIME` 每页持锁（p50）**：`split-command` 下降 **96.8%**，`split-command-frame` 下降 **97.0%**（`3.30e8 → 9.996e6` TSC）；全窗口 `RUNTIME` 锁等待下降 **44.6%～60.2%**。
  - **32 页持续换入（无逐事件跟踪）**：合计持锁下降 **70.5%**（ATA 下降 **79.8%**）；其中第 2～32 页合计下降 **86.5%**（ATA **-91.2%**，缺页完成 **-4.4%**）。四页诊断口径仍受首页冷翻译与 0 空闲帧供体回收主导（`split-command` 关闭跟踪降 **41.3%**；`split-command-frame` 将首次 `completion-dispatch-to-publish` 压低至 **3.09M TSC**，但回收前移导致合并降幅为 **31.2%/32.2%**），两者均保持显式实验开关。
  - **四核混合负载（强制阻塞 futex，九轮对照 R7 `66de4ed`）**：改进 `busy-home` 为瞬态借核（不改写 `placements` 永久亲和）后，计算吞吐由 `be0f9ba` 的 73.8% 升至 R7 `steal` 的 **108.1%**，futex 恢复 p95 为 R7 `static` 的 **0.217×**；常规 `affinity` 为 **109.6%** 与 **0.958×**，两种配置均双项通过验收门槛。 [混合负载报告](../os/target/smp-r12-mixed-blocking/release/wave3-mixed/report.md) · [32 页基线报告](../os/target/smp-r12-baseline/release/wave3-32-page/report.md) · [R13 直写帧报告](../os/target/smp-r12-baseline/release/r13-frame-diag-full/report.md)

## QianOS 1.0 全栈合龙（千言微型计算机）

完成路线 A 全栈集成，将语言前端、虚拟游戏机 M3、`qian-raster` 软件光栅化、`qian native` 原生编译器与 QianOS 用户态多进程/持久化存储打通为单一可交互系统：

- **内核媒体与交互 ABI（48–52 号系统调用）**：在 `os/src/user/abi.rs` 增设 `SYS_VGA_BLIT`（支持 32×20 10× 缩放与 64×64 3× 居中缩放）、`SYS_BUTTONS`、`SYS_SPEAKER`（共享 PIT 通道 2 定时自动静音 [speaker.rs](../os/src/speaker.rs)）、`SYS_SERIAL_WRITE` 与 `SYS_POLL_KEY`。
- **Ring-3 用户态系统（`os/userland/`）**：新增零外部依赖的 `no_std` ELF64 用户态启动器 `/bin/init`（16 KiB）与独立地址空间 Qian VM 卡带运行时 `/bin/vm`（68 KiB，带 512 KiB 堆与 64 KiB 栈），通过 `fork`+`exec(argv)`+`wait` 隔离运行各卡带与 `qian native --target qian-os-elf` 编译出的原生 ELF64，并通过内核 ATA CRC32 redo 日志（`SYS_COMMIT_DISK` / `SYS_RECOVER_DISK`）在 LBA 16–17 原子持久化 4 组卡带存档。
- **三轮冷启动全栈验收（`python os/build.py computer-test` / `--release`）**：Debug（576 扇区）与 Release（507 扇区）均通过三轮冷启动验证——包含 ring-3 `qian native` 递归 ELF、16+1 帧 `qian-raster` 3D 画面哈希、ring-3 VM 跨冷启动 ATA 存档恢复（《星匣》前后段与 CLI 逐帧及存档槽一致）、40 帧《灯径》末帧 VGA 截图哈希、以及 PS/2 交互启动器菜单与安全关机，三轮结束后均恢复全部 7,648 个物理页。 [启动与测试命令](../os/README.md#千言微型计算机qianos-10-全栈体验)

## R14–R16 现代内核深水区（高内存引导、VirtIO-Blk、锁拆分与 QianFS）

完成路线 B 全部四项核心架构升级，均在 Windows 本地 QEMU TCG 的 Debug 与 Release 配置通过验收并接入 CI：

- **R14-A 两阶段 BIOS 高内存引导器**：将原 512 B 单阶段引导拆分为 Stage 1 MBR（[boot.asm](../os/boot.asm)）与 Stage 2 高内存加载器（[stage2.asm](../os/stage2.asm)，驻留 `0x9000`），内核加载基址提升至 `0x100000..0x1e0000`（896 KiB 窗口，近原 458 KiB 的 2 倍），[allocator.rs](../os/src/allocator.rs) 将低端内存（`0x10000..0x7e000`）与内核后扩展内存（`__bss_end..0x200000`）串联为 >1 MiB 的 2 MiB 以下恒等映射内核堆，保持 `FIRST_FREE = 0x200000` 与全部历史物理页基线不变。
- **R14-B Legacy PCI VirtIO-Blk DMA 驱动**：新增 [virtio_blk.rs](../os/src/virtio_blk.rs)，实现 PCI 扫描（`0x1af4:0x1001`）、4 KiB 对齐 split virtqueue 与 4 KiB DMA 缓冲，以独立 `VBLK_DEVICE` 锁保护并开放 53–56 号系统调用。`virtio-blk-test`（Debug / Release）通过 PCI 枚举、4 KiB DMA 写刷盘、越界检查与冷重启读回，物理页基线精确归零。
- **R15 全局 `RUNTIME` 锁拆分深化**：在 [concurrent.rs](../os/src/process/concurrent.rs) 中合并 `record_stop` 与首次同根静默检查至单次 `RUNTIME` 持锁；在 [address_space.rs](../os/src/smp/address_space.rs) 暴露无锁 `active_mask(root)` 实现定向原子自旋；并将 53–62 号存储系统调用（VirtIO-Blk / QianFS）在钉住并静默目标页表根后完全移出 `RUNTIME` 锁，在独立 `QFS_STATE` / `VBLK_DEVICE` 锁下执行。`smp-concurrency-test --release`（全部 30 项子用例）、`smp-r12-test --smoke` 及新增的双核并发存储测试 `smp-qfs-test`（CPU 0 19 次 + CPU 1 16 次锁外存储并发与冷重启持久化，空闲页 `7643/7643`）全部通过。
- **R16 QianFS 崩溃一致性持久化文件系统**：新增 [qfs.rs](../os/src/qfs.rs)（CRC32 超级块 + 32 项多级目录/文件 inode + 4096 位图 + 16 扇区 CRC32 redo 日志）及 57–62 号系统调用。独立宿主机单元测试（`rustc --edition=2021 --test os/src/qfs.rs`，2/2）与四轮冷启动 QEMU 验收 `qfs-test`（Debug / Release：格式化建目录→冷重启持久化与删除→宿主注入已提交日志 `seq=99` 回放→宿主注入残缺日志安全丢弃，零页泄漏）全部通过。 [复现命令](../os/README.md#r14r16-现代内核进阶高内存引导virtio-blk锁外子系统与-qianfs)

## 虚拟游戏机 M4 与现代 Qian 语言（路线 C）

完成创作者生态产品化闭环，零字节码破坏地升级语言表达力并补齐 M4 作品目录、模板与创作工作流：

- **现代 Qian 前端（[qian-frontend](../crates/qian-frontend/src/lib.rs)）**：新增十六进制整数字面量（`0x..`）、取模 `%`（降糖至既有指令）、短路逻辑 `&&`/`||`、`else if` 链、复合赋值（`+=`/`-=`/`*=`/`/=`/`%=`）、数组/对象原地索引与属性赋值（`arr[i] = v`、`obj.k = v`，降糖至 `set_at`/`set`）、`for i in a..b` / `a..=b` / `for v in arr` 循环与嵌套 `break`/`continue`。完全兼容既有 ISA 1/2 VM、Wasm 与 QianOS 裸机 VM（16/16 前端单元测试通过）。
- **第三款示例与两套起步模板**：新增现代 Qian 街机示例 [《彗阵 · Comet Dash》](../examples/comet.qian) 与两套中文注释起步模板 [街机模板](../examples/templates/arcade-starter.qian)、[网格解谜模板](../examples/templates/puzzle-starter.qian)；`tests/console-parity.py` 扩展验证《灯径》《星匣》与《彗阵》三端（CLI / Wasm / QEMU VGA）逐帧与存档槽完全一致。
- **M4 作品目录、Playground 导出与创作手册**：`tools/build_player.py` 生成离线预缓存的 `catalog.json` 及全部 5 套 `.qbc`/`.qcart`；独立播放器新增带分类筛选的作品目录；Playground 集成全部模板、现代 Qian 速查与一键「导出 .qcart」；发布完整 [M4 卡带创作手册](15-cartridge-guide.md)，全部 Playwright 浏览器与独立播放器端到端测试通过。

## 交互式内核可视化实验台（QianOS Kernel Lab · Phase 1）

新增零后端依赖的交互式内核原理实验台 [web/kernel-lab/](../web/kernel-lab/index.html) 及真实 QEMU 轨迹导出器 [os/export_kernel_traces.py](../os/export_kernel_traces.py)，将 R1–R16 真实内核串口日志与 6 份 QianFS 磁盘快照转化为可单步/播放/反查的交互演示：

- **4 个交互视图**：多核 SMP 泳道（R15 锁外存储 / R11-R12 TLB Shootdown / 同根 COW 竞态，支持上传本地 `.log` 实时解析）、虚拟内存与换页台（3 MiB 内存压力回收+Swap / `fork` COW / FIFO vs Clock 硬件 `A` 位对照）、QianFS 256 扇区热力图与 6 阶段崩溃恢复（点击任意扇区检视前 64B 十六进制/ASCII 与双 CRC32 校验）、VirtIO-Blk Split-Virtqueue DMA 环路解剖器。
- **验证**：`npm run build --prefix web`（新增 3 项解析与 FIFO/Clock 算法对标单测）与 Playwright Chromium E2E（[kernel-lab.spec.mjs](../web/test/browser/kernel-lab.spec.mjs)）全部通过，并由 `tools/build_player.py` 同步打包至 `web/dist/kernel-lab/`。

## R17 统一 VFS 与 QianFS v2 一级间接块（Phase 2）

打通只读 initramfs 与读写持久化 QianFS 的统一 POSIX 文件描述符层，并突破单文件 6 KiB 上限至 133.5 KiB：

- **QianFS v2 一级间接块（[qfs.rs](../os/src/qfs.rs)）**：inode 采用 11 个直接块指针 + 1 个一级间接块指针（`256 × u16`，最大单文件 `136,704 B`）；小文件沿用全数据+元数据 Redo 日志提交，超过 11 块的大文件采用类 ext4 `data=ordered` 策略（先向未引用 COW 块写入数据与间接块并刷盘，再以 3 扇区 CRC32 Redo 日志原子提交超级块/inode/位图），删除与覆写自动回收间接块及其全部数据块（`rustc --test os/src/qfs.rs` 3/3 通过）。
- **统一 VFS 挂载（[files.rs](../os/src/files.rs) / [abi.rs](../os/src/user/abi.rs)）**：`open / read / write / close` 同时支持只读 `/`（initramfs，写入返回 `-9 EBADF`）与读写 `/disk/...`（QianFS，支持 `O_WRONLY | O_CREAT | O_TRUNC` 分块写入并在最后引用关闭时原子刷盘）。`qfs-test`（Debug / Release）扩展验证跨冷启动的 10 KiB 间接块文件读写、全块回收与日志回放，[web/kernel-lab/](../web/kernel-lab/index.html) 扇区热力图同步高亮一级间接指针块。

## R18 VirtIO-Net 网卡驱动、轻量内核网络栈与封包可视化（Phase 3）

新增完整 PCI 网卡 DMA 驱动与四层网络协议栈，并将真实 QEMU 抓包接入交互式实验台第 5 视图：

- **Legacy PCI VirtIO-Net 驱动（[virtio_net.rs](../os/src/virtio_net.rs)）**：PCI 枚举 `0x1af4:0x1000`，初始化 4 KiB 对齐双 split-virtqueue（RX 队列 0 预投 8 块 2 KiB DMA 缓冲、TX 队列 1 发送），由独立 `VNET_DEVICE` 锁保护并位于全局 `RUNTIME` 锁之外。
- **Ethernet / ARP / IPv4 / ICMP / UDP 协议栈（[net.rs](../os/src/net.rs)）**：实现网际校验和、ARP 请求/应答缓存、ICMP Echo 收发与 UDP 校验和分用，开放 64–67 号锁外系统调用（`SYS_NET_INFO`、`SYS_NET_PING`、`SYS_NET_UDP_SEND`、`SYS_NET_UDP_RECV`）。独立单测（`rustc --test os/src/net.rs` 2/2）与 QEMU `virtio-net-test`（Debug / Release：真实 ARP 解析 `10.0.2.2`、真实 ICMP `ping`、宿主机 Python UDP ↔ QianOS ring-3 双向收发 `QIAN-UDP-PING` / `QIAN-UDP-PONG-R18`，物理页 `7648→7648` 零泄漏）全部通过。
- **Kernel Lab 第 5 视图**：[web/kernel-lab/](../web/kernel-lab/index.html) 新增「VirtIO-Net 与网络协议栈」视图，逐层拆解真实 QEMU 捕获的 6 个 ARP / ICMP / UDP 封包（VirtIO-Net 10B 头 → L2 Ethernet → L3 IPv4/ARP → L4 ICMP/UDP → Payload），Playwright 12/12 E2E 全部通过。

## R19 QianOS 2.0 端到端闭环（Net → VFS → QianFS v2 → 离线 Exec / VM · Phase 4）

将网络栈、统一 VFS、QianFS v2 一级间接块、原生 ELF 装载器与 Ring-3 用户态虚拟机彻底合龙为现代操作系统全栈闭环，并在 Kernel Lab 新增第 6 视图：

- **内核 VFS `spawn` / `exec`（[lifecycle.rs](../os/src/process/lifecycle.rs)）**：支持直接从 `/disk/...`（持久化 QianFS v2，含一级间接块大文件）装载静态 ELF64 执行。
- **Ring-3 交互式 Shell `/bin/sh`（[sh.rs](../os/userland/src/bin/sh.rs)，10 KiB 零依赖 ELF64）**：支持 `/etc/rc.sh` 脚本化执行与实时 PS/2 交互输入，内置 `mount / mkdir / ls / cat / rm / ping / fetch / exec / play / exit`。
- **双轮冷启动全栈验收（[net_boot_test.py](../os/net_boot_test.py)，`python os/build.py net-boot-test` Debug/Release）**：首启经 VirtIO-Net UDP 从宿主机拉取真实 `qian native` 编译的 `native.elf`（6,632 B，跨 11 直接块进入 QianFS v2 一级间接块）与现代 Qian 卡带 `comet.qbc`（5,012 B）并原子落盘；次启**拔除网卡离线冷重启**，直接 `exec /disk/bin/native.elf` 与 `play /disk/games/comet.qbc`（Ring-3 `/bin/vm` 16 帧终帧 `d24ada7e` 与 CLI/Wasm 逐字节一致），两轮空闲页均为 `7645/7645` 零泄漏。
- **Kernel Lab 第 6 视图**：[web/kernel-lab/](../web/kernel-lab/index.html) 展示全栈 8 节点架构图与两轮冷启动真实日志轨迹，Playwright 全 6 视图 E2E 通过。

## R20 内核 TCP 状态机、HTTP/1.0 客户端与 CI 并行加速（Phase 5）

在 VirtIO-Net 内核网络栈之上落地轻量 RFC 793 客户端 TCP 与 HTTP/1.0 下载能力，完成从裸机网卡到标准 HTTP 服务与 Ring-3 应用的实时闭环：

- **内核 TCP / HTTP/1.0（[net.rs](../os/src/net.rs) / [abi.rs](../os/src/user/abi.rs)）**：实现 `SynSent → Established → Closed` 状态机、TCP 伪首部校验和、多 MSS `PSH|ACK` 按序流重组、累计确认与 `FIN|ACK` 挥手，以及 HTTP/1.0 状态码与响应体解析；开放 68 号锁外系统调用 `SYS_NET_HTTP_GET`（5 参寄存器传递），独立单测 `rustc --test os/src/net.rs` 3/3 零警告通过。
- **`/bin/sh` `http` 命令与 QEMU `tcp-http-test`（[tcp_http_test.py](../os/tcp_http_test.py)）**：在 QEMU SLIRP 下对接宿主机真实 Python `ThreadingHTTPServer`，单轮完成 2 次完整 RFC 793 三次握手、8 个多 MSS `PSH|ACK` 分片重组与两次 `FIN|ACK` 挥手，拉取 `/hello.txt`（2,048 B）与 `/comet.qbc`（5,012 B）经统一 VFS 写入 QianFS v2 并由 Ring-3 `/bin/vm` 渲染 16 帧（终帧哈希 `d24ada7e`，物理页 `7645/7645` 零泄漏），Debug 与 Release 双配置均通过。
- **Kernel Lab 第 7 视图 & 并行 CI**：[web/kernel-lab/](../web/kernel-lab/index.html) 新增「7 · TCP 状态机与 HTTP/1.0」交互视图（支持双连接切换、RFC 793 状态节点高亮与逐报文串口定位，Playwright 全部 7 视图 E2E 通过）；同时将 `.github/workflows/ci.yml` 中的 QEMU 测试拆分为 `qemu-core` / `qemu-smp` / `qemu-modern-os` 三路并行作业。

## R21 内核被动打开 TCP 服务端与 Ring-3 `/bin/httpd`（Phase 6）

使 QianOS 正式具备对外提供标准 TCP/HTTP 服务的能力，真实宿主机客户端可直接经由 QEMU SLIRP `hostfwd` 访问运行在 QianOS Ring-3 的静态 Web 服务器：

- **RFC 793 服务端状态机与多 MSS 发送（[net.rs](../os/src/net.rs) / [abi.rs](../os/src/user/abi.rs)）**：扩展 `TcpState` 支持 `Listen`、`SynRcvd`、`FinWait1`、`FinWait2`，记录帧源 MAC 与发送未确认窗口 `snd_una`，支持 ≤1,440 B MSS 分片发送、对端 `ACK` 确认等待/重传与完整主动关闭；开放 69–70 号锁外系统调用（`SYS_NET_TCP_ACCEPT` / `SYS_NET_TCP_RESPOND`），独立单测 `rustc --test os/src/net.rs` 4/4 通过。
- **Ring-3 `/bin/httpd` 静态 Web 服务器（[httpd.rs](../os/userland/src/bin/httpd.rs)）**：零依赖 `no_std` ELF64，解析 HTTP/1.0 `GET`、防路径穿越、直接通过统一 VFS 从 QianFS v2 `/disk/www/...` 读取静态文件（含一级间接块大文件）并返回 `200 OK` / `404 Not Found` / `405`。
- **宿主机实测与 Kernel Lab 第 8 视图（[httpd_test.py](../os/httpd_test.py)）**：`python os/build.py httpd-test`（Debug/Release）由宿主机 Python `urllib.request` 经真实 host TCP 连接 `127.0.0.1:<port> → QianOS:8080`，验证 `GET /`（200, 243 B）、`GET /comet.qbc`（200, 5,012 B 跨 4 片 MSS 从 QianFS v2 一级间接块逐字节无损下载）与 `GET /missing.txt`（404，真实触发 `FIN_WAIT_1 → FIN_WAIT_2 → CLOSED`），物理页 `7645/7645` 精确守恒；[web/kernel-lab/](../web/kernel-lab/index.html) 新增「8 · QianOS HTTP 服务端」交互视图并纳入 Playwright 全 8 视图 E2E 验收。

## R22 双核 SMP 锁外网络 + 存储并发与动态 JSON API（Phase 7）

在双核 SMP 调度器下验证 VirtIO-Net TCP 服务端与 QianFS v2 事务写入的真正无锁并发协同：

- **动态 API 与后台并发原语（[httpd.rs](../os/userland/src/bin/httpd.rs) / [worker.rs](../os/userland/src/bin/worker.rs) / [sh.rs](../os/userland/src/bin/sh.rs)）**：`/bin/httpd` 新增锁外动态 JSON 端点 `/api/status`（实时内核 tick 与已服务计数）与 `/api/files`（实时列举 QianFS `/www` 目录），静态文件改走锁外 `SYS_QFS_READ`（60）；新增 Ring-3 并发存储工作进程 `/bin/worker` 与 `/bin/sh` 后台并发原语 `bg` / `waitall`。
- **双核 SMP 宿主机实测（[smp_httpd_test.py](../os/smp_httpd_test.py)，`python os/build.py smp-httpd-test` Debug/Release）**：2 vCPU `balanced-process` 下，**CPU 1 (AP)** 跑 `/bin/httpd` 执行 **12 次**锁外网络/存储调用，同时 **CPU 0 (BSP)** 跑 `/bin/worker` 执行 **34 次**锁外 QianFS 写/读调用持续更新 `/www/live.txt`。宿主机真实 TCP 客户端实时读取 `/api/status`、`/api/files`（3 项含 `live.txt`）、`/live.txt`（`SMP-CPU0-ROUND-16`）与 5,012 B `/comet.qbc`，双核独立子系统锁（`NET_STATE`/`VNET_DEVICE` vs `QFS_STATE`/`VBLK_DEVICE`）零死锁、零 `RUNTIME` 阻塞，物理页 `7643/7643` 精确守恒。
- **Kernel Lab 同步升级**：View 1 新增第 4 组真实 SMP 泳道场景（R22 双核 HTTP + QianFS 并发），View 8 新增 R21/R22 双模式切换，Playwright 全部 E2E 通过。

## R23–R27 现代操作系统深水区、自托管编译、SSA 优化与 Kernel Lab 2.0

完成最后四条核心技术主线全部交付，Debug 与 Release 全套 QEMU 验证与 CI 矩阵均通过：

- **R23 Order 0–8 Buddy + 256B Slab 与 POSIX 信号（[buddy.rs](../os/src/buddy.rs) / [buddy_signal_test.py](../os/buddy_signal_test.py)）**：新增 256 页（1 MiB）二进制伙伴分配器（支持分裂/合并统计）与 256B 对象 Slab 缓存（空页自动归还 Buddy 触发合并），独立单测 2/2 通过；实现 `SYS_KILL`（71）、`SYS_SIGACTION`（72）、`SYS_SIGRETURN`（73）用户态信号跳板帧（保存/恢复全部 GPR）与 PS/2 `Ctrl-C` `SIGINT`。`buddy-signal-test`（Debug/Release）验证 `splits=12, coalesces=12, slabs_reclaimed=2`、`SIGUSR1 + sigreturn` 零破坏返回、`SIGTERM (143)` 与 QMP `Ctrl-C SIGINT (130)`，物理页 `7648/7648` 精确守恒。
- **R24 PCI IRQ 异步 VirtIO 与多连接 `poll()` Socket Reactor（[reactor.rs](../os/userland/src/bin/reactor.rs) / [reactor_test.py](../os/reactor_test.py)）**：解除 8259 PIC IRQ 9–11 屏蔽并挂载真实 PCI 硬件中断处理；扩展 `os/src/net.rs`（5/5 单测）支持 6 槽位并发 TCP 连接池并接入统一文件描述符 `OpenBacking::TcpSocket`（`SYS_SOCK_LISTEN=75`、`SYS_SOCK_ACCEPT=76`、`SYS_NET_IRQ_COUNT=77`）与 `poll()` 唤醒。`reactor-test`（Debug/Release）验证单进程 `/bin/reactor` 同时服务 3 路并发宿主机客户端，记录 20+ 次真实 PCI 硬件中断，物理页 `7648/7648` 守恒。
- **R25 ELF64 动态链接器与共享只读代码帧（[elf.rs](../os/src/elf.rs) / [dynlink_test.py](../os/dynlink_test.py)）**：`os/src/elf.rs`（8/8 独立单测）解析 `ET_DYN`、`PT_DYNAMIC`、`DT_SYMTAB`/`DT_STRTAB`/`DT_RELA`（`R_X86_64_RELATIVE`/`GLOB_DAT`/`JUMP_SLOT`）；开放 `SYS_DLOPEN`（78）与 `SYS_DLSYM`（79）。`dynlink-test`（Debug/Release）用 `rust-lld -flavor gnu -shared` 链接真实 `libqian.so`（2,336 B），验证独立 CR3 的 PID 1 与 PID 2 共享完全相同的只读 RX 代码物理帧并各自隔离私有可写 `.data`/`.got` 重定位页，物理页 `7648/7648` 守恒。
- **R26 机内自托管编译器 `/bin/qianc` 与 `qian native --opt`（[qianc.rs](../os/userland/src/bin/qianc.rs) / [native.rs](../crates/qian-cli/src/native.rs)）**：将 `crates/qian-frontend` 与 `crates/qian-vm` 编码器全面 `no_std + alloc` 化；`selfhost-test`（Debug/Release）验证 QianOS Ring-3 `/bin/qianc` 现场将 4,113 B 现代 Qian 源码 `examples/comet.qian` 编译为 `/disk/bin/comet.qbc` 并由 Ring-3 `/bin/vm` 渲染 16 帧（`hash=d24ada7e`，`7645/7645`）。`qian native --opt` 实现 SSA 基本块常量折叠、代数化简、DCE、基本块预算合并（`52→10`）与线性扫描寄存器分配（`rbx`/`r15`）；`native-opt-test`（Debug/Release）实测裸机 QEMU RDTSC `33,957,475 → 10,463,955` 周期（**3.25× 提速**，输出 `2204327` 逐位一致，`7648/7648`）。
- **R27 Kernel Lab 2.0（10 大视图 + SSE 实时 QEMU 桥）**：[web/kernel-lab/](../web/kernel-lab/index.html) 新增 View 9（交互式 Buddy/Slab 256 页沙盒、QianFS 4 阶段断电与 TCP MSS 丢包/Dup-ACK 注错、自定义 FIFO/Clock/LRU 三列对照）与 View 10（R11→R26 TSC 火焰对比、R23–R31 真实 Release 里程碑与 `EventSource("/api/qemu/stream")` 浏览器↔QEMU 实时 SSE 串口遥测桥），15/15 Node 单测、12/12 Playwright Chromium E2E 与全部独立播放器测试通过。

## R28–R31 一体化发行版、现代硬件跃迁与原生 ELF64 机内自举

完成全部收官深化项并纳入并行化 CI 矩阵：

- **R28 一体化 2-CPU SMP 发行版与浏览器远程编译（[distro_test.py](../os/distro_test.py)）**：`python os/build.py distro --release` 将 `/bin/sh`（新增 `write` / `compile` / `chain`）、`/bin/qianc`、`/bin/vm`、`/bin/httpd`（新增 `POST /api/compile`）、`/bin/reactor`、`libqian.so` 与交互式 Web IDE `/www/index.html` 集成于同一启动盘与持久化 QianFS 磁盘；`distro-test`（Debug/Release）验证宿主机 `POST /api/compile` 触发机内编译运行及冷重启拔网卡离线复现（像素哈希 `fdc87d41`，两轮物理页均 `7643/7643` 守恒）。
- **R29–R30 硬件 IOAPIC、BGA 800×600×32 线性帧缓冲、`epoll`、TCP AIMD 与 Buddy 连续 DMA（[ioapic.rs](../os/src/ioapic.rs) / [lfb.rs](../os/src/lfb.rs) / [hw_modern_test.py](../os/hw_modern_test.py)）**：利用静态 PML4[257] 零页消耗 MMIO 映射实现真实硬件 IOAPIC 路由（GSI 2 → 向量 `0x50` + LAPIC EOI，屏蔽 8259 PIC）与 Bochs VGA `0xb0c5` 800×600×32 真彩双窗桌面合成器（QMP 800×600 PPM 截屏验真，哈希 `345fdaaf`）；新增 `SYS_EPOLL_CREATE/CTL/WAIT`（80–82）复用管道与 TCP 套接字、RFC 5681 TCP AIMD 滑动窗口（`net.rs` 6/6 独立单测）与 Buddy 连续 DMA 页分配（`buddy.rs` 3/3 独立单测），`hw-modern-test`（Debug/Release）物理页 `7648/7648` 守恒。
- **R31–R32 统一 `qian-codegen`（`rbx`/`r15` 寄存器分配 + 免 NASM/ld Linux/QianOS ELF64）**：[qian-codegen](../crates/qian-codegen/src/lib.rs) 统一支持基本块常量折叠、`rbx`/`r15` 线性扫描寄存器分配与双目标静态 ELF64 直出（`qian native --emit-elf` 可免外部汇编器/链接器直出原生 Linux 与 QianOS 可执行文件，Linux CI 直接内核运行验真）；Ring-3 `/bin/qiancc` 在 `bootstrap-test`（Debug/Release）中生成 4,517 B 原生 ELF64（421 B `.text`，`regs=3`）并 `chain` 输出 `2204327`（`7645/7645`）。
- **R33 真实 ACPI RSDP/MADT 解析与零依赖 UEFI (OVMF) 引导（[acpi.rs](../os/src/acpi.rs) / [uefi-boot](../os/uefi-boot/src/main.rs) / [uefi_test.py](../os/uefi_test.py)）**：`os/src/acpi.rs`（2/2 独立单测）通过零帧消耗静态 MMIO 窗口扫描 RSDP/RSDT/XSDT 并解析 MADT 动态发现 LAPIC/IOAPIC 地址与 PIT `gsi=2`，彻底消除硬编码 MMIO 地址；纯 `#![no_std]` UEFI Bootloader 在 Tianocore OVMF（Debug/Release）下实测 1280×800 GOP 帧缓冲绘制、ACPI 2.0 XSDT/MADT（2 CPU）解析与 `GetMemoryMap` + `ExitBootServices` 切入长模式。
- **R34 安全隔离（ASLR + `rlimit`）、RFC 1035 DNS 与多包在途窗口 TCP（[security_net_test.py](../os/security_net_test.py)）**：新增 `SYS_GETRANDOM`（85）、ASLR 随机化 `dlopen(base=0)`、`SYS_SET_RLIMIT`（86，`RLIMIT_AS` 拒绝越界 `mmap` + `RLIMIT_CPU` 触发 `SIGXCPU=152`）、`SYS_NET_DNS`（87，RFC 1035 UDP DNS A 记录解析，`net.rs` 7/7 单测）以及 `in_flight>=2` 多包在途滑动窗口 TCP，`security-net-test`（Debug/Release）全项通过且物理页 `7648/7648` 守恒。
- **R35 双固件 UEFI (OVMF) → 主内核链式引导（[uefi-boot](../os/uefi-boot/src/main.rs) / [uefi_test.py](../os/uefi_test.py)）**：`BOOTX64.EFI` 通过 FAT32 ESP 读取同一份 `qian-kernel-lab` 主内核二进制（`\EFI\BOOT\QIANOS.BIN`），完成 1280×800 GOP、`GetMemoryMap` + `ExitBootServices`、`QMMP` E820（`0x5000`）与 `QUBI` RSDP/GOP（`0x5a00`）交接、GDT 与 `0..1 GiB` 恒等页表初始化后远跳 `0x08:0x0010_0000`；主内核经 `os/src/acpi.rs` 解析 ACPI 2.0 XSDT/MADT、路由 IOAPIC 并运行 Ring-3 `/bin/init`（`output=350`，物理页 `14363/14363` 精确守恒，Debug/Release 双通过）。
- **R36 真实 800×600×32 PS/2 鼠标/键盘交互式图形桌面（[mouse.rs](../os/src/mouse.rs) / [lfb.rs](../os/src/lfb.rs) / [desktop.rs](../os/userland/src/bin/desktop.rs) / [desktop_test.py](../os/desktop_test.py)）**：新增 i8042 PS/2 鼠标 IRQ 12 驱动（`SYS_MOUSE_STATE=88`）与 8×8 点阵字体 + Z-Order 可拖拽多窗口桌面合成器（`SYS_GFX_DESKTOP=89`）；`desktop-test`（Debug/Release）经 QMP 真实鼠标拖拽、点击切焦点、终端键入与 800×600 PPM 像素 Diff 验收通过（`pkts=14 drags=5 keys=3 focused=1 term_x=44 game_x=500`，物理页 `7648/7648` 守恒）。
- **R37 QianOS Live 浏览器交互式工作站（[web/os-live/](../web/os-live/index.html) / [os-live.spec.mjs](../web/test/browser/os-live.spec.mjs)）**：零后端静态页面整合 800×600 可拖拽图形桌面、`/bin/sh` 交互终端与真实 Rust `qian_wasm.wasm` 编译器/VM，并升级三入口静态门户 [web/portal/index.html](../web/portal/index.html)；Playwright Chromium E2E 全套 13/13 与全部独立播放器测试通过。
- **R38 全栈极致性能优化与内容完善**：
  - **`qian-vm` 虚拟机热循环重构（[crates/qian-vm/src/lib.rs](../crates/qian-vm/src/lib.rs)）**：将每调用堆分配 `locals: Vec<Value>` 替换为扁平连续池 + 预解析 O(1) 调用目标表 + 零分配 `Index`/`Object` + 原地栈顶算术/比较与原始值快路径；`cargo bench -p qian-cli --bench vm` 实测 `integer-loop` `68.0M → 131.4M IPS`（**1.93×**）、`function-call` `53.6M → 126.5M IPS`（**2.36×**）、`collections` `28.7M → 47.2M IPS`（**1.65×**）。
  - **`qian-codegen` 5 寄存器与超指令融合（[crates/qian-codegen/src/lib.rs](../crates/qian-codegen/src/lib.rs)）**：升级至 5 个被调用者保存寄存器（`rbx`/`r12`–`r15`），增加基本块安全窥孔融合（`reg += imm`、`reg += reg`、`cmp + jcc` 直接条件跳转、紧凑立即数加载）；QEMU `bootstrap-test` 实测 `/bin/qiancc` 生成的原生 `.text` 从 `421 B` 降至 `258 B`（**-38.7%**，`regs=4`，输出 `2204327` 逐位一致，`7645/7645`）。
  - **`qian-raster` 与 QianOS LFB 扫描线合成器（[crates/qian-raster/src/lib.rs](../crates/qian-raster/src/lib.rs) / [os/src/lfb.rs](../os/src/lfb.rs)）**：软光栅内循环改用增量整数边步进与单次位或覆盖判定（10/10 逐像素回归一致）；QianOS 800×600 桌面升级为零 MMIO 读 L1 缓存扫描线合成 + 64 位突发写回（每像素零重绘、首帧实测 `scanline_tsc=18770119`，`7648/7648`），`/bin/desktop` 终端新增 `help`/`uname`/`next`/`clear`/`quit` 与退格键支持。
  - **旗舰地牢卡带《幽牢 · Crypt Run》与可玩化工作站（[examples/crypt.qian](../examples/crypt.qian) / [web/os-live/app.js](../web/os-live/app.js)）**：新增第 4 款现代 `.qian` 地牢探险卡带（多层石柱地牢、圣钥解锁、巡逻哨兵、奥术击晕、双存档槽），纳入 Playground、离线播放器 6 项目录及 `web/os-live/` 桌面窗口实时试玩与手柄按键控制。
- **工程治理与静态门户**：根目录 [README.md](../README.md) 全面焕新并补齐 [R14–R27 架构文档](31-modern-os-r14-r27.md)；新增统一静态门户 [web/portal/index.html](../web/portal/index.html) 与 [pages.yml](../.github/workflows/pages.yml) / [release.yml](../.github/workflows/release.yml) 工作流；将 `qemu-core` 拆分为 `qemu-core-a` 与 `qemu-core-b` 并行加速 CI，且全部 7 个内核模块独立单测（30/30）零警告通过。
