# R14–R27 现代内核、网络栈、自托管编译与可视化架构设计

本文档记录 QianOS 在完成 R1–R13（单/多核调度、按需分页、COW、Swap、TLB Shootdown 与锁外缺页直写帧）之后，向完整现代操作系统内核与全栈自托管工具链演进（R14–R27）的核心设计、关键不变量与验收口径。

---

## 1. 高内存两阶段引导与 DMA 堆布局（R14-A）

原 512 B 单阶段 MBR 引导器将内核限制在低端 458 KiB 窗口内，无法容纳 VirtIO 驱动、QianFS 与 TCP/IP 协议栈。

- **两阶段加载**：`os/boot.asm`（Stage 1 MBR @ `0x7c00`）仅负责从磁盘读取 `os/stage2.asm`（Stage 2 @ `0x9000`，避开 SMP AP trampoline `0x8000`）；Stage 2 采集 E820 内存图至 `0x5000`，开启 A20 与 VGA，并借助低端 16 KiB 中转缓冲在实模式/保护模式间循环将内核搬运至 `0x100000..0x1e0000`（896 KiB 窗口）。
- **恒等映射 DMA 堆**：`os/src/allocator.rs` 将低端空洞（`0x10000..0x7e000`）与内核镜像之后到 2 MiB 的空间（`align_up(__bss_end, 4096)..0x200000`）串联为 >1 MiB 的 2 MiB 以下恒等映射堆，保证 Legacy PCI VirtIO-Blk / VirtIO-Net 的 4 KiB 对齐 Split Virtqueue 与 DMA Bounce 缓冲无需额外页表翻译。
- **不变量**：物理帧池起点固定 `FIRST_FREE = 0x200000`，所有历史物理页基线（`7648` / `15840` / `224` / `480` / `7646`）保持零漂移。

---

## 2. 锁外子系统架构（R15 / R18 / R22）

为了避免慢速块设备与网络 I/O 阻塞多核调度器的全局 `RUNTIME` 锁，内核为外设与文件系统建立了独立的分级锁域：

| 锁域 | 覆盖子系统 | 系统调用号 |
| --- | --- | --- |
| `VBLK_DEVICE` | Legacy PCI VirtIO-Blk Split-Virtqueue DMA | 53–56 |
| `QFS_STATE` | QianFS v2 块分配、目录树与 Redo 日志事务 | 57–62 |
| `VNET_DEVICE` | Legacy PCI VirtIO-Net RX/TX 双队列 DMA | 64–70, 75–77 |
| `NET_STATE` | Ethernet / ARP / IPv4 / ICMP / UDP / TCP 协议栈与 6 槽连接池 | 64–70, 75–77 |

在双核/多核 `balanced-process` 模式下，上述系统调用先在短临界区内钉住调用进程页表根（`root`）并等待同根静默，随即释放 `RUNTIME` 锁，在各自独立子系统锁下完成全部用户态拷贝、DMA 传输与协议处理。`smp-httpd-test` 实测 CPU 1 跑 `/bin/httpd` 响应宿主机并发 HTTP 请求的同时，CPU 0 跑 `/bin/worker` 持续写入 QianFS 事务，零死锁、零物理页泄漏。

---

## 3. QianFS v2 与统一 VFS（R16 / R17 / R19）

- **磁盘布局（512 B 扇区）**：LBA 0 为带 CRC32 的 `QIANFS01` 超级块；LBA 1–4 为 32 项 Inode 表；LBA 5 为 4,096 位数据块位图；LBA 16 为 `QFSJRNL1` Redo 日志头（含头 CRC32 与载荷 CRC32）；LBA 17–32 为 16 扇区日志载荷区；LBA 48+ 为数据块区。
- **一级间接块与崩溃一致性**：每个 Inode 拥有 11 个直接块指针与 1 个一级间接块指针（`256 × u16`，单文件上限 `136,704 B`）。小文件采用全数据+元数据原子 Redo 日志；超过 11 块的大文件采用类 ext4 `data=ordered` 策略——先向未引用空闲块落盘数据与间接块并 `FLUSH`，再通过 3 扇区 CRC32 Redo 日志原子切换超级块/Inode/位图。冷重启挂载时：日志双 CRC 校验通过则自动重放（`status=1`）；头校验失败（撕裂写入）则安全丢弃（`status=2`）。
- **统一 POSIX 文件描述符**：`os/src/files.rs` 将只读 initramfs（`/`）、读写持久化 QianFS（`/disk/...`）、管道与 TCP Socket 统一收口到进程 FD 表，并支持从 `/disk/...` 直接 `spawn` / `exec` 静态 ELF64。

---

## 4. PCI IRQ 异步网络栈、RFC 793 TCP 与 `poll()` Reactor（R18 / R20 / R21 / R24）

- **驱动与硬件中断**：`os/src/virtio_net.rs` 枚举 `0x1af4:0x1000`，初始化 RX/TX 双 256 项 Split Virtqueue；R24 在 `os/src/interrupts.rs` 解除 8259 PIC IRQ 9–11 屏蔽并注册向量 41–43 的 PCI 中断处理函数，触发真实硬件中断计数与接收唤醒。
- **协议栈**：`os/src/net.rs` 实现 ARP 缓存、ICMP Echo、UDP、客户端 TCP（`SYN_SENT → ESTABLISHED → CLOSED` + HTTP/1.0 下载）与 6 槽位被动打开服务端 TCP 池（`LISTEN → SYN_RCVD → ESTABLISHED → FIN_WAIT_1 → FIN_WAIT_2 → CLOSED`，≤1,440 B MSS 分片发送与重传）。
- **Reactor 模型**：TCP 监听套接字与已接受连接均封装为 `OpenBacking::TcpSocket` 暴露为标准 FD，用户态 `/bin/reactor` 通过单进程 `poll()` 循环同时服务 3 路宿主机并发连接。

---

## 5. Buddy + Slab 分配器、POSIX 信号与 ELF64 动态链接（R23 / R25）

- **Order 0–8 Buddy + 256B Slab（`os/src/buddy.rs`）**：管理 256 页（1 MiB）按 2 的幂次分裂/合并，256B Slab 从 Buddy 申请单页并在全部 16 个槽位释放后自动整页归还 Buddy 触发递归合并。
- **POSIX 信号与跳板帧**：`SYS_KILL`（71）、`SYS_SIGACTION`（72）、`SYS_SIGRETURN`（73）在用户态栈构造包含全部通用寄存器、RIP/RFLAGS 与信号编号的恢复帧，处理器返回时通过用户态跳板调用 `sigreturn` 零破坏恢复上下文；PS/2 键盘驱动识别 `Ctrl+C` 并向前台进程投递 `SIGINT`（退出码 `130`）。
- **ELF64 动态链接器（`os/src/elf.rs` / `os/src/process.rs`）**：解析真实 `rust-lld -flavor gnu -shared` 链接的 `ET_DYN` 共享库（`PT_DYNAMIC`、`DT_SYMTAB`、`DT_STRTAB`、`DT_RELA`），支持 `R_X86_64_RELATIVE`、`GLOB_DAT`、`JUMP_SLOT` 重定位；多个独立 CR3 进程通过 `SYS_DLOPEN`（78）/ `SYS_DLSYM`（79）共享同一批只读 RX 物理帧，同时各自拥有隔离的私有 `.data`/`.got` 重定位页。

---

## 6. 机内自托管编译与 SSA 原生优化器（R26）

- **`no_std` 前端与 `/bin/qianc`**：消除 `crates/qian-frontend` 与 `crates/qian-vm` 编码器中的 `std` 依赖，在 `os/userland/src/bin/qianc.rs` 编译出 Ring-3 机内编译器，可在 QianOS 内直接将 4,113 B 的 `examples/comet.qian` 编译为 `/disk/bin/comet.qbc` 并交由 `/bin/vm` 渲染（终帧 FNV-1a `d24ada7e` 与桌面 CLI/WASM 逐位一致）。
- **`qian native --opt`**：在 `crates/qian-cli/src/native.rs` 引入基本块级 SSA 常量折叠、代数恒等化简（`+0` / `*1`）、死代码消除、基本块指令预算合并（基准中预算检查 `52 → 10`，减少 81%）以及基于生命周期活跃度的线性扫描寄存器分配（将最热局部变量钉在 `rbx` / `r15`）。在 QEMU 裸机实测 `fib(14) + 2100` 累加基准，RDTSC 周期从 `33,957,475` 降至 `10,463,955`（**3.25× 提速**），数学结果 `2204327` 完全一致。

---

## 7. Kernel Lab 2.0 可视化实验台（R27）

`os/export_kernel_traces.py` 直接消费上述全部真实 QEMU Release 串口日志、RDTSC 基准 JSON 与 6 份 QianFS 磁盘镜像，生成 `web/kernel-lab/data/traces.json`。前端 [web/kernel-lab/](../web/kernel-lab/index.html) 提供 10 大零后端交互视图（含 Buddy+Slab 256 页沙盒、断电/丢包故障注入、FIFO/Clock/LRU 三列对比、R11–R26 火焰图）以及 `web/server.mjs` 的 `/api/qemu/stream` Server-Sent Events 实时串口遥测桥，由 15 项 Node 单测与 12 项 Playwright Chromium E2E 持续守护。
