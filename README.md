# Qian Lab 千言实验室

**Qian Lab** 是一个从自研脚本语言 `.qian` 出发、自顶向下贯通 **编译器 → `no_std` 虚拟机 → WASM 离线游戏机 → SSA 原生 x86-64 优化器 → bare-metal x86-64 SMP 操作系统（QianOS）→ 交互式内核可视化实验台（Kernel Lab 2.0）** 的全栈可复现系统工程。

每一层机制都具备确定的输入输出、资源守恒判据（物理页 `before == after`、CRC32 磁盘校验、逐帧 FNV-1a 像素哈希）与真实 QEMU Debug/Release 自动化验收。

```text
  .qian 现代源码 (数组 / 对象 / 类型标注 / 范围循环 / 精灵 / 音效 / 存档)
        │
        ├─▶ qian-frontend (no_std + alloc) ──▶ qian-vm (no_std 字节码虚拟机)
        │         ├─▶ Desktop CLI (`qian run / debug / compile`)
        │         ├─▶ Web Playground & 离线 WASM 独立播放器 (`web/dist/player/`)
        │         └─▶ QianOS Ring-3 `/bin/vm` + 机内编译器 `/bin/qianc`
        │
        ├─▶ qian-codegen / `qian native --opt` (SSA 常量折叠 + 块预算合并 + 线性扫描寄存器分配)
        │         ├─▶ 宿主机/裸机原生 x86-64 ELF64 (QEMU RDTSC 实测 3.25× 提速)
        │         └─▶ QianOS Ring-3 机内自举编译器 `/bin/qiancc` (免 NASM/ld 直接输出 ELF64)
        │
        └─▶ QianOS (bare-metal x86-64 SMP Rust 内核, BIOS + UEFI OVMF 双固件统一引导 `0x100000`)
                  ├─▶ 1–4 vCPU 独立调度 · ACPI 2.0 XSDT/MADT · IOAPIC/LAPIC · TLB Shootdown
                  ├─▶ 按需分页 · fork COW · Swap · Clock/FIFO 淘汰 · Order 0–8 Buddy + 256B Slab
                  ├─▶ 统一 VFS · QianFS v2 (136 KiB 一级间接块 + CRC32 Redo 日志崩溃恢复)
                  ├─▶ VirtIO-Blk/Net (PCI IRQ 中断) · BGA 800×600 交互桌面 + PS/2 鼠标/键盘
                  ├─▶ 内核网络栈 (ARP/IPv4/ICMP/UDP/DNS/TCP + AIMD 多包窗口) · `poll()` / `epoll`
                  ├─▶ ELF64 动态链接器 (`dlopen` ASLR + 共享 RX 帧) · POSIX 信号 + `rlimit` 配额
                  └─▶ Ring-3 用户态系统 (`/bin/sh` · `/bin/desktop` · `/bin/httpd` · `/bin/qianc` · `/bin/qiancc`)
```

---

## 30 秒快速体验

### 1. Web Playground 与 Kernel Lab 2.0（10 大内核可视化视图 + 实时 QEMU SSE 桥）

```sh
cargo build -p qian-cli
npm ci --prefix web
npm start --prefix web
```

- **QianOS Live 交互式工作站**：打开 <http://127.0.0.1:5173/web/os-live/> 直接在浏览器拖拽 800×600 图形窗口、使用内置 `/bin/sh` 终端（含 `perf` / `play` / `uefi`），并在桌面窗口实机试玩《幽牢 · Crypt Run》《彗阵》《灯径》或用内置真实 Rust `qian_wasm.wasm` 现场编译运行自定义 `.qian` 卡带。
- **Web Playground**：打开 <http://127.0.0.1:5173/web/playground/> 试玩《灯径》《星匣》《彗阵》《幽牢》，单步查看 VM 指令/栈变化、逐帧反查源码像素与导出 `.qcart`。
- **Kernel Lab 2.0**：打开 <http://127.0.0.1:5173/web/kernel-lab/> 交互回放 10 组真实 QEMU Release 内核轨迹（双核 SMP 锁拆分泳道、3 MiB 内存压力换页、QianFS 256 扇区崩溃恢复热力图、VirtIO-Blk/Net DMA 协议栈、TCP/HTTP 状态机、Buddy+Slab 交互沙盒、R11–R37 RDTSC 火焰图与实时 SSE 串口遥测桥）。

### 2. 零后端静态门户（WASM 离线游戏机 + Kernel Lab 2.0）

```sh
rustup target add wasm32-unknown-unknown
python tools/build_player.py
python -m http.server 5180 --bind 127.0.0.1 --directory web/dist
```

打开 <http://127.0.0.1:5180/> 进入统一静态门户（亦可由 `.github/workflows/pages.yml` 自动部署至 GitHub Pages）。

### 3. CLI 运行、调试与优化原生编译

```sh
cargo run -p qian-cli -- run examples/hello.qian
cargo run -p qian-cli -- debug examples/scene.qian
cargo run -p qian-cli -- native crates/qian-cli/tests/fixtures/native-sum.qian -o target/sum.asm --opt
```

### 4. 启动 QianOS 裸机系统（需安装 NASM、QEMU 与 `x86_64-unknown-none`）

```sh
rustup target add x86_64-unknown-none
rustup component add llvm-tools

# 启动 QianOS 1.0 微型计算机（图形菜单 + 持久化存档 + 原生 ELF）
python os/build.py computer --release

# 启动 QianOS 800×600 PS/2 鼠标/键盘交互式图形桌面
python os/build.py desktop --release

# 启动一体化 QianOS 发行版（2-CPU SMP + QianFS + /bin/sh + /bin/qianc + /bin/httpd）
python os/build.py distro --release

# 在 Tianocore OVMF 上执行 UEFI → 主内核链式引导验收
python os/build.py uefi-test --release

# 直接在裸机 VGA 上运行《灯径》卡带
python os/build.py run --cartridge examples/lantern.qian --release
```

---

## 核心技术里程碑（R1–R38）

| 阶段 | 核心能力 | 关键验收命令 |
| --- | --- | --- |
| **基础与虚拟游戏机 (M1–M4)** | 现代 Qian 语法、ISA 1/2 `no_std` VM、WASM 离线播放器、CPU 软光栅、32×20 像素屏/精灵/音效/16 槽确定性存档、3 款示例游戏与 2 套模板 | `cargo test --workspace` · `python tests/console-parity.py` |
| **核心内核与内存压力 (R1–R3)** | 独立页表、静态 ELF64、initramfs、进程/管道/`exec`/`fork` COW/共享内存/futex/`poll`、按需分页、ATA 异步换页、FIFO vs Clock 硬件 `A` 位淘汰 | `python os/build.py pressure-scheduling-test --release` · `swap-in-scheduling-test` |
| **多核 SMP 与无锁性能 (R4–R13)** | 1–4 vCPU 独立调度、逐核就绪队列与邮箱、每核帧缓存、页表根事务与范围 TLB Shootdown、R13 锁外直写帧（`RUNTIME` 持锁 **-97.0%**） | `python os/build.py smp-concurrency-test --release` · `smp-r12-test --release --smoke` |
| **存储与全栈系统 (R14–R19)** | BIOS 两阶段高内存引导（896 KiB 窗口）、VirtIO-Blk/Net DMA 驱动、锁外存储/网络调用、QianFS v2（136 KiB 一级间接块 + CRC32 Redo 崩溃恢复）、统一 VFS、Ring-3 `/bin/sh` | `python os/build.py qfs-test --release` · `smp-qfs-test` · `net-boot-test` |
| **内核 TCP/HTTP 服务 (R20–R22)** | RFC 793 客户端/服务端 TCP、多 MSS 分片与重组、HTTP/1.0 客户端、Ring-3 `/bin/httpd`（静态文件 + `/api/status` & `/api/files` JSON）、2-CPU SMP 锁外网络+存储并发 | `python os/build.py tcp-http-test --release` · `httpd-test` · `smp-httpd-test` |
| **现代 OS 深水区 (R23–R25)** | Order 0–8 Buddy + 256B Slab 分配器、POSIX 信号（`sigaction`/`sigreturn`/Ctrl-C `SIGINT`）、PCI IRQ 硬件中断 VirtIO + 6 槽 `poll()` Socket Reactor、ELF64 `ET_DYN` 动态链接器（共享只读 RX 物理帧） | `python os/build.py buddy-signal-test --release` · `reactor-test` · `dynlink-test` |
| **自托管编译与优化 (R26–R27)** | `qian-frontend` 全面 `no_std` 化、Ring-3 机内编译器 `/bin/qianc`、`qian native --opt`（SSA+寄存器分配实测 **3.25×** RDTSC 提速）、Kernel Lab 2.0（10 大视图 + SSE 实时 QEMU 桥） | `python os/build.py selfhost-test --release` · `native-opt-test` · `npm run test:e2e --prefix web` |
| **发行版、硬件跃迁与原生自举 (R28–R34)** | 一体化 2-CPU 发行版（`POST /api/compile`）、ACPI RSDP/MADT 动态发现与零依赖 UEFI (OVMF) 引导、IOAPIC + BGA 800×600 双窗合成器、`epoll` + DNS + 多包在途窗口 TCP、ASLR 与 `rlimit` 配额、统一 `qian-codegen`（`rbx`/`r15` 寄存器分配 + 免 NASM/ld 直出 Linux/QianOS ELF64） | `python os/build.py distro-test --release` · `hw-modern-test` · `bootstrap-test` · `security-net-test` |
| **双固件闭环与交互视觉展示 (R35–R37)** | 同一份主内核原生支持 BIOS MBR 与 Tianocore OVMF UEFI 双固件链式引导（E820+ACPI 2.0 XSDT+IOAPIC+Ring-3 `/bin/init`，`14363/14363`）；PS/2 鼠标 IRQ 12 + 8×8 点阵字体 + Z-Order 可拖拽 800×600 图形桌面 `/bin/desktop`；浏览器零安装 QianOS Live WASM 工作站 (`web/os-live/`) 与三入口静态门户 | `python os/build.py uefi-test --release` · `desktop-test --release` · `npm run test:e2e --prefix web` |
| **全栈极致性能优化与内容完善 (R38)** | `qian-vm` 扁平连续 `locals` 栈 + O(1) 调用缓存 + 零分配 `Index` + 原地栈运算（`integer-loop` **131.4M IPS / 1.93×**、`function-call` **126.5M IPS / 2.36×**、`collections` **1.65×**）；`qian-codegen` 5 寄存器分配（`rbx`/`r12`–`r15`）+ `reg+=imm`/`reg+=reg`/`cmp+jcc` 超指令融合（`.text` **421 B → 258 B, -38.7%**）；`qian-raster` 增量整数边方程；QianOS `lfb.rs` 零 MMIO 读 L1 扫描线 64-bit 突发合成器 + 交互命令终端；新增第 4 款旗舰地牢卡带《幽牢 · Crypt Run》并支持 `web/os-live/` 桌面窗口实机游玩 | `cargo bench -p qian-cli --bench vm` · `python os/build.py bootstrap-test --release` · `desktop-test --release` · `npm run test:player --prefix web` |

---

## 目录结构

```text
crates/
  qian-vm/            no_std 字节码虚拟机与编解码器
  qian-frontend/      no_std 现代 Qian 词法/语法/类型检查与字节码前端
  qian-codegen/       no_std SSA 优化器、x86-64 直接机器码编码器与 ELF64 生成器
  qian-cli/           CLI (`run` / `debug` / `compile` / `native --opt`)
  qian-wasm/          浏览器 WebAssembly 运行时
  qian-raster/        CPU 软件光栅化与 16 色 VGA 量化器
os/
  src/                QianOS x86-64 SMP 裸机内核
  userland/           零依赖 Ring-3 用户态程序 (`/bin/sh`, `/bin/vm`, `/bin/httpd`, `/bin/reactor`, `/bin/qianc`, `/bin/qiancc`)
  export_kernel_traces.py  导出真实 QEMU Release 串口轨迹与磁盘快照至 Kernel Lab
web/
  playground/         实时调试 Playground（WebGL + 游戏机）
  player/             离线 PWA / WebAssembly 独立播放器
  os-live/            QianOS Live 浏览器 800×600 交互式工作站（真实 Rust WASM 引擎）
  kernel-lab/         QianOS Kernel Lab 2.0（10 大交互可视化视图）
  portal/             三入口静态门户首页（GitHub Pages 入口）
examples/             现代 Qian 示例游戏（《灯径》《星匣》《彗阵》《幽牢》）与创作模板
docs/                 产品规范、底层学习路线、实验设计与 R14–R31 架构文档
spec/                 CLI、卡带、语言与协议契约
```

---

## 文档导航

- **实现与验收总表**：[实现与验证状态](docs/IMPLEMENTATION_STATUS.md) · [QEMU 裸机手册](os/README.md) · [Web 与 Kernel Lab 手册](web/README.md)
- **现代内核架构文档**：[R14–R27 现代内核与工具链架构复盘](docs/31-modern-os-r14-r27.md) · [R11 地址空间事务](docs/29-address-space-transactions-plan.md) · [R12 多核缺页事务](docs/30-page-fault-transaction-plan.md)
- **学习与创作**：[底层实验学习路线](docs/20-low-level-learning-path.md) · [M4 卡带创作手册](docs/15-cartridge-guide.md) · [语言规范](docs/04-language-spec.md) · [VM 规范](docs/05-vm-spec.md)
