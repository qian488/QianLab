# R12 QianOS 多核缺页与异步换入事务化

R12 的实现已完成。2026 年 12 月 15 日在 `be0f9ba` 上复测通过正确性短矩阵，四页诊断的 50% 性能门槛未能稳定复现。 [阶段结论](#阶段结论)

## 研究问题

R11 已经为页表根建立版本、事务 ID 和远端 TLB 确认记录。普通缺页、COW 和异步换入仍然在进程运行时锁内完成状态转移，磁盘等待、帧回收和用户页表更新共享同一条提交路径。一个地址空间的慢速换入会放大其他地址空间的 `RUNTIME` 锁等待，也会让设备完成事件必须重新扫描进程表。

R12 研究如何把一次用户缺页变成带地址空间版本的请求记录。缺页处理保存请求身份后立即释放运行时锁，磁盘和帧分配在请求记录之外推进。设备完成、COW 复制和重新进入用户态前重新验证根、版本、区域、虚拟地址和票号。

QEMU 仍提供同构 vCPU。R12 衡量的是地址空间事务和设备等待的并行进展，不把来宾模拟成未经验证的 NUMA 系统。

## 目标

- 缺页、COW 和异步换入在等待设备或分配帧时不持有全局 `RUNTIME` 锁。
- 每个请求只允许一次完成或取消。迟到的磁盘完成不能修改已重映射或已退出任务的 PTE。
- 同一页表根的请求按版本顺序提交。不同根可以同时等待设备和运行用户态任务。
- 旧页、换页槽和临时帧在确认请求失效前保持所有权，失败路径最终归还全部资源。
- 保留 R11 的事务 ID、TLB 确认和旧帧回收证据。

## 当前瓶颈

缺页处理入口位于 `Processes::resolve_fault`。异步换入在 `process/swap.rs` 中保存任务和票号，ATA 完成由 BSP 处理后再恢复等待任务。地址空间修改和设备完成都通过 `RUNTIME` 保护的进程表提交。 [缺页处理](../os/src/process.rs) · [异步换入](../os/src/process/swap.rs) · [地址空间事务](29-address-space-transactions-plan.md)

## 架构

### 请求记录

每次缺页建立固定容量的请求记录，字段包括以下内容。

- 请求 ID、PID、任务代数和等待票号
- 页表根、根版本和事务 ID
- 页对齐虚拟地址、缺页错误码和区域身份
- 请求类型，包括匿名页、COW、文件页和换入
- 原槽位、临时帧、目标帧和设备请求 ID
- 状态，包括 `Prepared`、`WaitingIo`、`ReadyToCommit`、`Completed`、`Cancelled`

请求记录由拥有目标页表根的 CPU 提交。记录发布后，设备 IRQ 只通过请求 ID 投递完成事件。事件邮箱满时沿 R9 的普通 IPI 和运行时锁回退。

### 三阶段提交

1. **准备**。在任务停止点读取当前 PTE、根版本和区域身份，登记请求记录，保留旧槽和已有帧引用。完成这一步后释放 `RUNTIME`。
2. **异步执行**。设备读、换页槽分配、帧回收和 COW 复制在请求记录中推进。请求等待期间，其他根继续调度，目标根的无关任务也可运行。
3. **提交**。重新取得根目录和任务引用，验证 PID、任务代数、根版本、区域身份、PTE 仍匹配请求。匹配时安装 PTE、发布必要的 TLB 事务并唤醒任务。任何字段失配都进入取消路径。

### 设备完成与换页槽

设备完成只携带请求 ID、设备票号和页数据状态。内核按请求 ID 找到记录，再校验根、地址、槽代数和当前 PTE。请求已取消时，数据留在内核缓冲区，临时帧和槽按记录所有权释放。

换出和换入沿用根、地址、槽号和换页代数。换入请求在安装前不能清除原槽。安装成功后先发布新 PTE，再释放旧槽和临时缓冲区。二次读错产生新设备票号，旧票号完成不会推进请求状态。

### COW 与同页合并

同一根、同一页和同一版本的缺页请求可以合并到一个请求记录。第一个请求负责分配和复制，后续等待者只保存任务引用。提交时每个等待者重新验证自己的错误码和权限。根版本变化时整组请求重新读取 PTE，避免旧 COW 结果覆盖新映射。

## 实施阶段

| 阶段 | 交付 | 验收 |
| --- | --- | --- |
| R12-A | 缺页与换入分段观测 | 记录缺页、请求创建、设备票号、帧保留、提交、取消和用户态恢复 |
| R12-B | 版本化请求记录 | 过期根、任务退出、同址重映射和重复完成都不能写入 PTE |
| R12-C | 异步换入快速路径 | 等待 ATA IRQ 时释放 `RUNTIME`，独立根继续完成用户态时间片和缺页 |
| R12-D | COW 与同页缺页合并 | 两个同根任务共享一次复制，权限、数据和帧引用保持一致 |
| R12-E | 取消与故障恢复 | 超时、读错、ENOMEM、`munmap`、`exec` 和异常退出都归还槽、帧和请求记录 |
| R12-F | 性能与回退矩阵 | 对比 R11 路径、R12 路径和单核基线，性能门槛通过后再扩大启用范围 |

## 验收指标

- R4 至 R11 的 Debug、Release 正确性用例全部通过。
- 100,000 次跨根缺页、futex 唤醒和异步换入交接中，每个请求 ID 最多一次提交和一次完成。
- 10,000 次同根 COW 与权限修改交错中没有过期 PTE 写入、重复帧释放或页表根泄漏。
- 一个根等待 ATA IRQ 或远端 TLB 确认时，另一个根完成用户态时间片和至少一次缺页分配。
- 迟到设备完成、旧票号、同址重映射和任务退出均产生可核对的取消记录，不能改变当前映射。
- 缺页与设备完成路径持有全局 `RUNTIME` 锁的时间相对 R11 基线降低 50% 以上。
- 混合负载计算吞吐达到 R7 `steal` 基线的 90% 以上，futex 恢复 p95 不超过 R7 `static` 的 1.25 倍。
- 正常退出、异常退出、超时和低内存结束后，任务槽、请求记录、换页槽、缓存帧和物理页回到启动基线。

## 失败与恢复

准备阶段失败只释放请求私有资源。设备等待超时将请求标记为取消，并保留根版本和槽代数直到迟到完成被消费。提交阶段发现根版本变化时丢弃临时 PTE 和数据帧，重新把任务发布为可运行状态。请求记录耗尽时回退到 R11 的全局路径并记录容量和根。任何重复完成、重复回收、版本倒退或槽身份不一致都使当前验收镜像停止。

## 可观测性

每条请求日志至少包含请求 ID、PID、任务代数、根、根版本、事务 ID、地址、错误码、槽代数、设备票号和目标 CPU。宿主报告分别统计以下区间。

- 缺页到请求记录创建
- 请求创建到设备提交
- 设备提交到设备完成
- 设备完成到事务发布
- 事务发布到用户态恢复
- `RUNTIME` 锁等待和根目录等待

请求记录、R11 地址空间事务和 TLB 事务使用同一组原始时间线字段。每个请求的提交、取消和回收必须能够从串口日志追溯到唯一请求 ID。

## 复现入口

```powershell
python os/build.py smp-concurrency-test
python os/build.py smp-concurrency-test --release
python os/build.py smp-locality-test --release
python os/build.py smp-locality-bench --release --smoke
python os/build.py smp-performance-test --release --smoke
python os/build.py smp-r12-test --release --smoke
python os/build.py smp-r12-test --release
python os/smp_r12_baseline.py --release
python os/smp_r12_baseline.py --release --timed-hold
python os/smp_r12_baseline.py --release --timed-hold --disk-service split-batch
python os/smp_r12_baseline.py --release --timed-hold --disk-service split-command
python os/smp_r12_baseline.py --release --timed-hold sustained --disk-service split-command
python os/smp_r12_baseline.py --release --timed-hold --disk-service split-command-reclaim
python os/smp_r12_test.py --release
python os/smp_r12_test.py --release --case held-disk
python os/smp_r12_test.py --release --full --case fault-handoff
python os/smp_r12_mixed_baseline.py --release
python os/smp_r12_mixed_baseline.py --release --require-blocking
python os/smp_r12_mixed_baseline.py --release --compare-futex-placement
python os/build.py swap-in-scheduling-test
python os/build.py swap-in-scheduling-test --release
```

R12 压测入口运行跨根异步换入、同根 COW、换入期间 `exec` 和 ATA 文件页版本校验。常规并发回归还覆盖迟到设备完成、同址重映射、低内存取消和异常退出。压测产物保存在 `os/target/smp-r12/`。

## 当前实现状态

R12-A/B 的基础切片已接入异步换入。进程槽记录等待票号、换页键、页表根身份和版本。设备完成时按票号查找等待者，再核对这些字段。失配会取消请求，仍在等待的任务重新执行缺页指令。重试分配新票号，同一换页键只有在根身份和版本均一致时才会加入已有请求。最后一个共享引用释放时注销页表根，物理地址复用时分配新身份。

换入性能跟踪使用同一票号关联缺页返回、请求创建、提交磁盘、设备完成、PTE 发布和首次回到用户态。原始时间线与分段 p50、p95、p99 都保存在性能报告中。短跑验证了两张完整票号以及历史 R11 日志的兼容性。

R12-D 将并发 COW 的目标帧分配和 4 KiB 复制移出 `RUNTIME`。内核在锁内等目标根停下并保留只读源帧。锁外复制后，内核重新核对根身份、版本和原 PTE，再发布写权限。只剩当前映射和请求持有源帧时，提交直接恢复原帧写权限并归还预留帧。取消会归还预留帧和源帧引用。同根同页的第二个待处理缺页复用第一次提交的 PTE。双核回归按顺序校验 `prepare`、`copied`、`publish` 和 `merge`，同时检查两处写入与独立根读到的原始数据。

R12-E 为串行 ATA 换入保留一份在途请求及其槽位代数。撤销映射后，正在读的槽仍保留到完成消费或设备复位。双核退出用例在子进程已收到首个 IRQ 且设备读取仍被挂起时退出 init，核对 ATA 复位、槽位解保留、等待取消、子进程释放和最终物理页计数。重映射与匿名页回收用例同时校验槽位保留和释放的顺序。

R12-C 将并发调度器的异步 ATA 下发、容量探测、数据搬运与复位轮询移出 `RUNTIME`。BSP 暂时独占磁盘对象，其他核继续提交调度。ATA 成功返回完整换入页时，BSP 可在锁外分配并填充未映射的物理页，再校验当前根、版本和换页槽后发布。启用匿名页回收或预留失败时沿用锁内换入路径。目标根仍在运行时保留完成记录。PTE 安装和低内存回收持有 `RUNTIME`。

物理帧分配器用一把独立锁保护游标、空闲链和计数。并发缺页走锁外数据帧分配时保留三页给持锁路径，可供一页数据和最多两级用户页表。内核写回用户缓冲区前一次性预留该操作需要的全部 COW 替换帧，避免其他核的缺页在校验后耗尽物理页。

R12-F 在 `smp-performance-test` 的双核 IRQ 换入负载中运行同一构建的 `locked` 与 `split` 模式。对照组在 initramfs 中设置 `/etc/smp-disk-service` 为 `locked`。结果保存在 `os/target/smp-performance/`。引入锁外 COW 前的九轮 Release 对照中，每页 ATA 服务与缺页完成合计持锁时间下降 32.0%，全窗口锁等待下降 54.9%，吞吐提高 0.2%，换入阻塞 p95 增加 2.1%。

双核 Debug 与 Release 并发回归验证了两条新路径。第一条在 ATA 收到首个 IRQ 且完成仍被挂起时，由独立地址空间触发并完成匿名页分配。第二条在同一段等待期间执行 `mprotect`，旧票号因版本变化被取消，新票号读取并安装只读页，写入触发错误码 `0x7`。四核定时 futex 用例记录了 13 次根注册及注销，其中 10 次复用了已释放根的物理地址。三项用例结束时物理页均回到各自的启动基线。

并发匿名缺页在锁外分配和清零数据页。提交重新核对页表根身份、版本、区域 ID、权限和换页槽状态。ATA 文件页按文件后备对象合并磁盘读，每个等待者携带自己的根、版本和区域 ID。双核 Debug 与 Release 回归验证同址重映射保留原文件后备 ID 时，旧完成也无法安装到新区域。其他用例验证 `mprotect` 后拒绝旧完成，以及同一个根的两个映射合并磁盘读取、共用一帧并只推进一次版本。

initramfs 文件的首次缺页在锁外分配和复制。两个根同时填充一个文件偏移时，后提交者归还临时页并映射已缓存的帧。双核回归逐字节验证了每个根的 4,101 字节文件内容、4,091 字节末页补零和最终物理页基线。

双核 `exec` 用例在换入尚未完成时让 init 切换页表根。旧根由等待换入的兄弟任务保留。完成只安装到旧根，新旧根分别读取同一虚拟地址并核对各自的数据，两种构建均恢复到 478 个空闲物理页。

Release 的 10,000 轮双核 COW 压测记录了 10,000 次复制、10,000 次同根缺页合并、20,000 次权限变更和 10,000 次远端 TLB 确认。每轮校验了两个写入和独立根保留的原数据，最终恢复至启动时的 7,646 个空闲页。跨根交接夹具逐票号核对 ATA 扇区、独立根缺页、换入发布、任务恢复和 futex 唤醒。两个夹具的短跑通过，已接入 CI。

接入独立帧分配器后的 Release 完整矩阵记录在 `os/target/smp-r12/release/summary.json`。跨根交接的 100,000 轮各有一次换入发布、任务恢复、独立根缺页和 futex 唤醒。结束时换页槽占用归零，磁盘最后一页与来宾最后一轮一致。10,000 轮同根 COW 同时校验权限交错与远端 TLB 确认。两个负载退出后均恢复到 7,646 个空闲物理页。

历史对照脚本从 `136cc48` 的独立工作树构建 R11，只加入计时计数器。两边使用相同的双核 IRQ 换入镜像输入，按轮交替启动。独立帧分配器接入后的九轮对照记录了综合持锁时间下降 21.4%、锁等待下降 40.7%、换入阻塞 p95 增加 20.2%。设备完成到 PTE 发布的中位数从首轮 R12 构建的 869,535 TSC 降到 104,386 TSC。综合持锁时间距离 50% 降幅仍有差距。报告、原始日志和 R11 插桩差异保存在 `os/target/smp-r12-baseline/release/independent-allocator/`。

`--timed-hold` 使用与跟踪样本相同的四页工作负载，关闭逐事件记录后采集汇总持锁计数。九轮对照中的合计持锁时间下降 21.3%，原有跟踪样本下降 24.3%。两种采样都未达到 50% 降幅。关闭跟踪后的 ATA 服务持锁下降 34.9%，缺页完成持锁增加 77.1%。结果保存在 `os/target/smp-r12-baseline/release/aggregate-control/`。

`--disk-service split-batch` 测量 BSP 在锁外一次处理多个已就绪的换入 PIO 扇区。每次服务最多处理一页，遇到门闩、复位或尚未就绪的 IRQ 时归还磁盘对象。匿名页回收配置保持逐扇区服务和归还设备时的唤醒语义。九轮对照相对 R11 的合计持锁时间在关闭跟踪时下降 25.1%，跟踪样本下降 22.6%，两项都低于 50% 门槛。结果保存在 `os/target/smp-r12-baseline/release/split-batch/full/`。

`--disk-service split-command` 让 BSP 在命令首发后持有 ATA 设备直到成功、失败或超时。进程表保留忙状态、票号和门闩通知，BSP 会在退出时归还设备，由清理流程先复位，再解除换页槽保留。匿名页换出回收模式仍按原路径归还设备。首轮九次对照相对 R11 的合计持锁时间在关闭跟踪时下降 22.6%，跟踪样本下降 23.3%。Release 短回归覆盖了跨根换入、init 退出以及 ATA 文件页的重映射、版本变化、合并和超时重试。结果分别保存在 `os/target/smp-r12-baseline/release/split-command/full/` 和 `os/target/smp-r12/release/split-command/`。

`split-command` 的独立 Release 长跑完成了 100,000 轮跨根换入交接，每轮核对一次提交、恢复、独立根缺页和 futex 唤醒。所有换页槽均已释放，空闲物理页恢复到 7,646。长跑使用的镜像先于锁外文件回收和 BSP 栈调整。摘要记录在 `os/target/smp-r12/release/split-command/full/summary.json`。

文件页回收通过映射区域和文件偏移直接定位别名，再校验当前页表项及缓存帧引用。Fixed、FIFO 和 Clock 复用已核对的别名列表完成回收。缓存预算、低内存和回收策略的 Release 回归通过，`split-command` 的 Debug 短回归与 R12 的 Release 短跑也通过。结合这项修改后，九轮对照的合计持锁时间在跟踪样本中下降 28.4%，关闭跟踪后下降 27.1%。结果保存在 `os/target/smp-r12-baseline/release/region-reclaim/`。

新增的 `held-disk` 回归让活跃页表根暂时阻止首个 ATA 完成的提交，同时让第二个请求保持排队。Debug 和 Release 双核运行都确认，首个完成暂存期间两个用户目标缓冲区仍含原值，第二条命令在首次提交后发出。两次读取各校验 512 字节，退出恢复到 7,646 个空闲物理页。

`split-command-reclaim` 在 `split-command` 的基础上启用锁外文件页回收检查。无可用数据帧且 Fixed 策略只有一个文件缓存候选时，为换入根建立短时保留，在锁外检查候选页的映射。重新取得 `RUNTIME` 后复查根版本、换页票号、缓存页的身份、PTE、脏位和引用计数。回收成功时把该帧直接交给锁外复制，再发布换入 PTE。短跑跟踪确认票号 1 经过 `swap-reclaim-probe`、缓存解除映射、`swap-reclaim-staged` 和换入提交。最早的九轮完整对照测得跟踪样本合计持锁下降 19.5%，关闭逐事件跟踪后下降 17.1%。这批报告生成时回收试验仍沿用 `split-command` 模式名，记录在 `os/target/smp-r12-baseline/release/offlock-reclaim/`。

扩展后的 SMP 镜像暴露了 BSP 栈与低地址静态区的重叠。失败镜像在第一次 AP 调度通知前覆盖了 IDT 和页表根登记。现在内核入口在第一条 Rust 调用前切换到 `0x100000` 到 `0x120000` 的独立栈区，并写入实际栈底哨兵。堆从 `0x120000` 开始，可分配物理页仍从 2 MiB 开始。修复后的低内存换入短跑已通过。

修复栈并接入首次映射位置提示后，用同一版内核重新对照两种模式。ATA 同步双扇区缓存改为首次成功读到扇区后按需分配，Release 反汇编显示磁盘对象归还时的复制从 1,168 字节变为 136 字节。九轮对照结果如下，均以历史 R11 为基线。

| 设备服务 | 合计持锁降幅，开启跟踪 | 合计持锁降幅，关闭跟踪 | 报告目录（相对于 `os/target/smp-r12-baseline/release/`） |
| --- | ---: | ---: | --- |
| `split-command` | 27.9% | 25.2% | `current-command-control/` |
| `split-command-reclaim` | 19.6% | 17.3% | `current-command-reclaim/` |

后续把换入完成直接按保留的票号分派，避免先查找普通 ATA 读请求。Fixed 策略下，单个干净文件缓存页在目标换页槽仍有效、别名已停止且引用数匹配时，可在一次持锁内回收并直接复用物理帧。九轮复测的合计持锁时间下降 29.3%，关闭跟踪后下降 30.9%。关闭跟踪时，ATA 服务持锁下降 42.3%，缺页处理持锁增加 71.1%。结果保存在 `os/target/smp-r12-baseline/release/direct-reuse/`。

随后将直接回收限定为换入根的单个别名，并把私有匿名页与归档页的缺页准备合并为一次映射区域查询。双核 QEMU 的 ATA、文件缓存、换入、SMP 并发及 17 项 locality 回归在 Debug 和 Release 都通过，R12 的两种配置短矩阵也通过。换入夹具逐票核对槽位代数、PTE 提交、解除预留及恢复调度，COW 夹具核对缺页停点、提交与根注销。九轮复测的合计持锁下降 36.5%，关闭跟踪后下降 39.1%。关闭跟踪时，ATA 持锁下降 47.1%，缺页持锁增加 30.1%。报告见 `os/target/smp-r12-baseline/release/fault-classification/`。

新增的诊断跟踪按票号记录 ATA 请求选择、设备借出、设备归还及换入分派，按派发序号记录缺页准备。诊断镜像的静态区可以使用到 `0x9e000`，距临时启动栈顶 `0x9f000` 保留 4 KiB。六次启动的短对照已通过，记录在 `os/target/smp-r12-baseline/release/ata-phase-smoke/`。

诊断镜像的九轮对照测得合计持锁下降 32.9%，关闭跟踪后下降 36.5%。首次 ATA 请求选择的中位数为 212 万 TSC，后续请求为 3.2 万 TSC。首次完成从换入分派到缓存候选核验耗时约 373 万 TSC，解除映射约 30 万 TSC。结果见 `os/target/smp-r12-baseline/release/ata-phase/`。

请求提交复用已选中的进程，普通换入与缓存帧复用共用 PTE 发布及失败回滚。Release 短矩阵通过。九轮对照的合计持锁下降 33.4%，关闭跟踪后下降 38.6%。关闭跟踪后的 ATA 服务持锁下降 49.8%，缺页处理持锁增加 55.0%。报告见 `os/target/smp-r12-baseline/release/shared-publish/`。

`--timed-hold sustained` 使用 32 页 ELF 测量无逐事件跟踪的合计持锁。九轮探索性对照与正确性长跑共享宿主，合计持锁从每页 222 万 TSC 降到 86 万 TSC，降幅 61.1%。同批四页跟踪降幅为 31.9%。持续负载的独占复测仍待完成，原有四页验收口径继续保留。结果见 `os/target/smp-r12-baseline/release/sustained-with-stress/`。

换入请求保存原始缺页查到的写权限，在已登记的页表根身份及版本匹配时复用。设备提交和 PTE 安装仍核对换页槽与目标页表项。同期四页对照的合计持锁下降 33.8%，关闭跟踪后下降 40.1%。关闭跟踪时，ATA 持锁下降 51.6%，缺页处理持锁增加 52.0%。此批同样与正确性长跑共享宿主，结果见 `os/target/smp-r12-baseline/release/cached-permission-stress/`。

持续负载增加了首个换入发布后的计数快照。R11 和 R12 都在发布该页的 ATA 持锁区间结束时记录两个累计值，报告据此列出首个换入前后的开销。双版本短跑通过，报告见 `os/target/smp-r12-baseline/release/first-swap-smoke/`。

隔离 Release 复验在 `split-command` 下完成 100,000 轮。宿主逐轮核对 100,000 对换页槽保留和解除、同等数量的 PTE 提交及任务恢复，并验证两个页表根实例都已注销。空闲物理页回到 7,646，所有换页槽归零。镜像哈希和证据见 `os/target/r12-current/release/split-command/summary.json`。该镜像包含换入共用发布路径，先于写权限缓存。

同一批复验完成 10,000 轮 COW。逐轮验证同根缺页合并、两次权限更改和远端 `INVLPG` 确认。运行共注销 10,001 个页表根实例，退出恢复到 7,646 个空闲物理页。两项长跑的镜像哈希与结果见 `os/target/r12-current/release/summary.json`。

两项长跑结束后的九轮独占对照中，32 页持续负载的合计持锁时间从每页 214 万 TSC 降到 70 万 TSC，降幅 67.4%。截至首个换入发布的累计持锁下降 28.7%，其余 31 页的每页持锁下降 82.9%。该报告同时记录了四页跟踪样本，降幅为 35.4%。结果见 `os/target/smp-r12-baseline/release/isolated-sustained/`。

同版 R12 内核的四页独占对照记录了 34.2% 的跟踪降幅。关闭跟踪后，合计持锁从每页 637 万 TSC 降至 392 万 TSC，降幅 38.5%。此时 ATA 持锁下降 51.1%，缺页处理持锁增加 55.6%。两批 R12 的跟踪镜像哈希一致。两批 R11 引用同一提交及插桩补丁，各自工作树构建的镜像哈希不同，降幅均按各自批次计算。结果见 `os/target/smp-r12-baseline/release/isolated-diagnostic/`。

普通用户缺页现在用一次区域查询区分匿名页、换入和磁盘文件页。ATA 提交记录首个有效等待者的槽位，完成时重新核对票号、根版本和 PTE。槽位失效或有等待者在更早的槽位加入时，沿用原扫描顺序。单核同步、单核 IRQ 和双核 IRQ 的 Debug、Release 回归均核对了只读换出页的首次写入，来宾收到 `0x6`，换入请求数为零，换页槽归零并恢复物理页基线。结果见 `os/target/swap-in-scheduling/` 和 `os/target/smp-concurrency/`。

合并缺页分类、按槽位定位等待者及单次遍历源页表的回收路径接入后，四页九轮独占复测录得 37.3% 的合计持锁降幅，关闭跟踪后为 40.9%。结果见 `os/target/smp-r12-baseline/release/indexed-completion/`。

同一页表内直接交接源页和目标页的试验通过了 Release 短矩阵。四页九轮对照的降幅为 37.0%，关闭跟踪后为 41.5%。R12 关闭跟踪后的每页中位数从 374 万 TSC 变为 376 万 TSC。我撤回了直接持有目标 PTE 指针的分支，保留单次遍历源页表及共用的 PTE 发布路径。试验报告和补丁分别保存在 `os/target/smp-r12-baseline/release/same-table-donor/` 和 `os/target/r12-same-table-draft/same-table-donor.patch`。

共享匿名页首次读取现在也走锁外帧初始化。提交重新核对根身份、版本和映射区域。两个根同时初始化同一偏移时，后提交者映射已经发布的帧并归还临时帧。新增的双核回归逐字节核对 32 页初始内容，校验双方读写和每页唯一物理帧。Debug 和 Release 短矩阵通过。Release 记录了 32 次首次发布和 18 次竞争帧复用，退出恢复到 7,646 个空闲物理页。

启用共享匿名页锁外初始化并尝试复用已确认空闲的换入目标 PTE 后，四页九轮对照的合计持锁时间下降 36.6%，关闭跟踪后下降 38.2%。随后尝试用准备阶段的换页键直接入队，并缩短远程陷阱分派，降幅为 33.2% 和 35.9%。已撤回在缺页准备阶段直接传递换页键的分支。两批报告分别保存在 `os/target/smp-r12-baseline/release/shared-anon-offlock/` 和 `os/target/smp-r12-baseline/release/guarded-swap-fault/`。

撤回后，四页降幅为 35.9%，关闭跟踪后为 35.1%。将完成、重试和取消的等待组识别改为匹配唯一 ATA 票号后，四页降幅为 38.5%，关闭跟踪后为 40.3%。两个样本中 R12 的中位数分别降至每页 395 万和 389 万 TSC。Debug 仍核对等待组的完整请求，提交前继续校验根、版本、换页槽和目标映射。结果分别保存在 `os/target/smp-r12-baseline/release/shared-anon-rollback/` 和 `os/target/smp-r12-baseline/release/ticket-membership/`。

对照报告新增每次启动的首个换入与后续换入分段中位数。首个完成通过同一票号从请求关联到用户态恢复。ATA 请求选择、设备借出与归还使用原有本地 TSC 记录，完成分派到 PTE 发布在同一 CPU 上计算。

把三页保留量检查移到缺页准备开头后，低内存缺页直接交给持锁处理器。四页九轮的合计持锁时间下降 40.7%，关闭跟踪后下降 41.3%。该批首个 ATA 请求选择中位数为 181 万 TSC，后续为 2.5 万。首个完成分派到 PTE 发布为 561 万 TSC，后续为 6.7 万。报告见 `os/target/smp-r12-baseline/release/low-reserve-fallback/`。

撤回目标 PTE 指针复用后，回收和普通换入共用页表遍历与发布。四页九轮对照的降幅为 33.5%，关闭跟踪后为 41.8%。关闭跟踪的 R12 中位数从每页 380 万降到 376 万 TSC。跟踪与汇总样本的方向不同，当前保留共用发布路径。报告见 `os/target/smp-r12-baseline/release/common-swap-publish/`。

`split-command-reclaim` 的试验路径现在在一个持锁区间内校验并解除干净缓存页映射，再用已经独占的帧在锁外复制。没有合格供体时直接复用该锁提交。换入仍在再次取得锁后校验等待者、根版本和换页槽。此实现移除了区域快照和跨锁页表根保留。九轮跟踪确认首个请求使用了回收帧。该模式首个完成分派到 PTE 发布的中位数为 151 万 TSC，供体回收发生在分派之前，也计入合计持锁。四页合计持锁降幅在两种采样中均为 35.5%。结果见 `os/target/smp-r12-baseline/release/lean-reclaim/`。

双核 COW 完整回归发现，撤回分派试验时，首个完成复制的写入者也进入同根 PTE 复查并记录了 `merge`。现在仍保存其远程上下文，并在当前缺页已发布时直接结束分派。同根另一写入者仍复查 PTE 并记录一次合并。

共享页回归允许帧分配器竞争触发 `frame-unavailable`，逐次核对取消在持锁映射之前，且该次准备没有复制或发布记录。修正后 Debug 和 Release 短矩阵通过，分别观察到 15 次和 14 次锁外初始化后的竞争帧复用。两种构建都恢复到 7,646 个空闲物理页。同一内核的双配置 SMP 并发、17 项 locality 和异步磁盘回归也通过。

当前内核在 `split-command` 下的四页九轮对照录得 37.7% 的合计持锁降幅，关闭跟踪后为 40.9%。首个 ATA 请求选择的中位数为 181 万 TSC，后续约 2.5 万。首个完成分派到 PTE 发布为 558 万 TSC，后续约 6.5 万。结果见 `os/target/smp-r12-baseline/release/current-review/`。

修正 COW 分派后，Release 内核复跑 10,000 轮。每轮各记录一次复制、同根缺页合并和远端 `INVLPG` 确认，共完成 20,000 次权限修改和 10,001 次页表根注销。空闲物理页恢复到 7,646。证据和镜像哈希见 `os/target/r12-current-review/release/cow-protection/summary.json`。

当前 Release 内核随后完成了 100,000 轮跨根换入交接。每轮各记录一次换页提交、任务恢复、独立根缺页和 futex 唤醒，换页槽保留和释放各完成 100,000 次。结束时空闲物理页恢复到 7,646，完整摘要见 `os/target/smp-r12/release/summary.json`。同一摘要中的 COW 10,000 轮也恢复到 7,646 页。

宿主按本轮夹具返回的串口日志路径流式验证清理清点。Release 换入和 COW 长跑的结束记录显示任务槽由 1 降为 0，等待记录、换页槽、换页读锁和驻留缓存均为 0。Debug 和 Release 短矩阵还验证挂起读退出时三项记录各从 1 降为 0，以及归档页用例中两项驻留缓存均被释放。

新增的重复完成回放在同一根、同一虚拟地址和同一换页槽上使用代数 1 的已消费票号，向代数 2 的在途请求注入旧完成。旧完成只产生 `stale-task` 取消，后继请求正常完成，来宾数据和物理页基线均正确。Release smoke 和独立 full replay 均通过，证据见 `os/target/smp-r12/release/split-command/full/summary.json`。

R7 混合负载对照从 `66de4ed` 构建历史 `static` 和 `steal`，并与当前按 CPU 分队的 `affinity` 策略使用同一来宾 ELF。首轮样本的计算吞吐达到 `steal` 的 93.5%，futex 恢复 p95 为 `static` 的 4.95 倍。来宾在读到已经更新的条件时可以跳过 futex 等待，导致两组实际阻塞的任务集合不同。同一任务的恢复 p95 为 1.61 倍。原始结果保存在 `os/target/smp-r12-mixed-baseline/`。

`--require-blocking` 让每条通道的两个方向每轮都实际停在 futex 上，等对端成功唤醒后才推进。宿主逐任务核对 `Ready`、调度恢复和用户态入口。四个通信任务和计算任务在测量结束前保留各自的地址空间，避免退出回收混入唤醒耗时。九轮正式对照中，每种策略的四个任务各贡献 36 个唤醒样本。futex 恢复 p95 为 R7 `static` 的 0.947 倍，达到 1.25 倍上限。计算吞吐为 R7 `steal` 的 87.8%，距离 90% 门槛差 2.2 个百分点。结果保存在 `os/target/smp-r12-mixed-blocking/`。

`--compare-futex-placement` 在当前构建中运行同一强制阻塞负载，比较常规 `affinity` 与实验策略。当任务因无期限 futex 等待被唤醒，原 CPU 正运行另一页表根且存在空闲 CPU 时，实验策略允许提前迁移，仍校验就绪代数和页表根状态。九轮对照观察到 14 次提前迁移，恢复 p95 从 1,612 万 TSC 降到 150 万 TSC，计算吞吐下降约 0.8%。结果保存在 `os/target/smp-r12-futex-placement/`。

随后同批次对比 R7 的四组九轮实验中，实验策略的计算吞吐达到 R7 `steal` 的 106.3%，恢复 p95 为 R7 `static` 的 0.124 倍，两项都通过门槛。常规 `affinity` 的计算吞吐为 88.8%，恢复 p95 为 1.026 倍。实验策略由 initramfs 的 `/etc/smp-affinity-futex` 设置为 `busy-home` 启用。结果保存在 `os/target/smp-r12-mixed-blocking-busy-home/release/`。

## 四页诊断的历史对照

50% 门槛使用相对于历史 R11 的 ATA 服务与缺页处理合计持锁时间。早期镜像的 32 页持续负载已超过门槛。提交 `2c04dd5` 的四页跟踪口径仍差 15.4 个百分点，关闭跟踪时差 9.9 个百分点。双核 4 MiB 用例首轮耗尽空闲帧，之后的换入复用前一轮换出释放的内存。首个请求的选择和回收提交仍占主要开销。全窗口持锁还包括 `SYS_SWAP_OUT` 的同步扇区写入和刷新，约占历史诊断样本全窗口持锁时间的 97%，单独记录在全窗口指标中。

等待者校验和 `Backings::take_frame` 已加入诊断计时。首轮等待者校验中位数约 67 万 TSC，缓存记录移除约 53 万至 68 万 TSC，后续等待者校验约 0.6 万至 0.8 万 TSC。通过驻留页槽索引直接取出唯一供体后，关闭跟踪的四页合计持锁降幅达到 43.2%，但跟踪样本为 29.3%，尚未达到 50% 门槛。结果见 `os/target/smp-r12-baseline/release/indexed-waiter-backing/`。回收试验仍需以合计持锁下降作为准入条件。

提交 `2c04dd5` 的内核在同一四页九轮对照中，合计持锁下降 34.6%，关闭跟踪后下降 40.1%。首个完成从分派到 PTE 发布的中位数约为 600 万 TSC，后续约为 7.5 万 TSC。结果见 `os/target/smp-r12-baseline/release/validated-kernel/`。

已登记的换入请求提交 ATA 读取时核对根、版本和换页槽。设备完成后，在根停止且持有 `RUNTIME` 时检查目标 PTE，随后的供体回收复用这次检查。四页九轮对照中，首个 ATA 请求选择的中位数从 189 万降至 153 万 TSC，合计持锁降幅达到 38.3%，关闭跟踪后为 44.4%。按同批 R11 基线计算，每次四页运行还需分别减少约 297 万和 142 万 TSC。Debug 和 Release 的 R12 短矩阵、换入调度和页面回收策略均通过。结果见 `os/target/smp-r12-baseline/release/single-waiter-validation/`。

## ATA 直接读入目标物理帧的实验

R12 的首个换入先把八个扇区读入内核 `ReadBuffer`，完成后再复制到回收得到的目标帧。独立工作树中的 `split-command-frame` 原型在 BSP 选择换入并确认唯一干净供体后，将该帧交给命令。PIO 和 deferred 模式把每个 ATA 扇区直接写入该帧，成功完成后把帧所有权交给现有换入发布路径。

命令对象必须独占记录 `ticket`、换页键和帧。PIO 处理扇区时临时借用该帧，设备成功返回整页后转移所有权。根暂时活跃时保留已读帧，短读、超时复位、重试、任务退出和调度器清理由当前所有者归还帧。目标根、根版本、换页槽和目标 PTE 仍在发布前重新验证。测试需要覆盖 deferred IRQ、取消、读错、根交接、同址重映射和最终物理页基线。

Release 四页九轮对照中，九次首个换入均记录 `swap-ata-direct`。首个完成从分派到 PTE 发布的中位数降到 278 万 TSC。回收提前进入设备启动阶段，计入该阶段后合计持锁相对 R11 下降 24.5%，关闭跟踪后下降 31.9%。该模式现已移植到模块化后的 `main` 主线（显式 opt-in `split-command-frame`），在 9 轮正式复测中全窗口 `RUNTIME` 每页持锁下降 **97.0%**、首个 `completion-dispatch-to-publish` 降至 **309 万 TSC**，但因回收前移至提交前，四页合计持锁下降为 **31.2%**（关闭跟踪 **32.2%**），因此保持显式实验开关。结果见 [r13-frame-diag-full 报告](../os/target/smp-r12-baseline/release/r13-frame-diag-full/report.md)。

## 阶段结论

2026 年 12 月 15 日以 `be0f9ba` 的内核和夹具完成 R12 阶段复验。Windows 本地 QEMU 11.1.0 TCG 的 Debug 和 Release 短矩阵均通过，覆盖跨根换入、同根写时复制、换入期间 `exec`、文件页和共享页缺页，以及 `split-command` 的挂起 I/O 清理和旧票号重放。该提交的 CI 另通过两种构建的 `fork-test` 与 R12 短矩阵。100,000 轮跨根换入和 10,000 轮写时复制的完整验证沿用前一版内核的实验记录。 [CI 记录](https://github.com/qian488/QianLab/actions/runs/49202635776/job/151363515118)

换入对照使用 Release、双 vCPU、4 MiB 来宾内存。R11 固定在 `136cc48`，由脚本添加测量补丁。R12 显式选择 `split-command`。每批以九组交替执行的 R11/R12 样本比较中位数，统计 ATA 服务与缺页处理持有 `RUNTIME` 锁的合计 TSC。

| 负载 | 跟踪设置 | 相对 R11 的合计持锁降幅 | 四页跟踪门槛 |
| --- | --- | ---: | --- |
| 四页诊断，第一批 | 开启 | 51.9% | 达到 50% |
| 四页诊断，第二批 | 开启 | 33.5% | 低于 50% |
| 四页诊断 | 关闭 | 43.9% | 对照样本 |
| 32 页持续负载 | 关闭 | 70.3% | 对照样本 |

两批四页跟踪使用相同的 R12 镜像和 R11 测量补丁。R11 两次构建的镜像哈希不同。R12 的每页中位数分别为 477 万和 462 万 TSC，R11 分别为 990 万和 695 万 TSC。32 页负载中首个换入的合计持锁下降 36.5%，随后 31 页的每页合计下降 85.5%。两批 32 页常规计时的换入吞吐相对 R11 的变动均小于 0.2%。四页性能门槛记为未稳定达到，`split-command` 继续由实验显式启用。

混合负载使用四 vCPU、32 MiB 来宾内存和强制阻塞的 futex 夹具。常规 `affinity` 的计算吞吐为 R7 `steal` 的 99.8%，futex 恢复 p95 为 R7 `static` 的 0.878 倍，两项均过线。`busy-home` 的对应结果为 73.8% 和 0.178 倍，计算吞吐低于 90% 门槛，保留为显式实验配置。

复测命令从仓库根目录串行执行。基准目录中的 `report.md`、`summary.json` 和串口日志包含构建标识与原始样本。此次短矩阵摘要保存在 `os/target/r12-closeout-be0f9ba/smp-r12/{debug,release}/smoke/summary.json`。

```powershell
python os/build.py smp-r12-test --smoke
python os/build.py smp-r12-test --release --smoke
python os/smp_r12_baseline.py --release --disk-service split-command --timed-hold diagnostic --output os/target/smp-r12-baseline/release/closeout-be0f9ba-four-page
python os/smp_r12_baseline.py --release --disk-service split-command --timed-hold sustained --output os/target/smp-r12-baseline/release/closeout-be0f9ba-32-page
python os/smp_r12_mixed_baseline.py --release --require-blocking --output os/target/smp-r12-mixed-blocking-busy-home/release/closeout-be0f9ba
```
