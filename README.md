# Qian Lab 千言实验室

Qian Lab 是一台用 `.qian` 编写游戏的虚拟游戏机，也是一个可复现的底层技术实验平台。项目的最终目的，是让使用者从同一份脚本出发，逐层观察编译器、虚拟机、渲染管线和 QianOS 如何工作，并用固定输入、串口日志和资源计数验证每个结论。Playground 可以试玩、编辑和分享卡带，并查看脚本的执行过程。QEMU 中的 Rust 内核复用同一套 Qian VM，通过 VGA 显示卡带画面。 [产品简报](docs/00-product-brief.md) · [游戏机路线图](docs/14-console-roadmap.md)

当前已完成产品闭环和 QianOS 20 项基础实验。QianOS 是研究型实验内核，当前目标是研究可观察、可复现的机制，支持范围以 QEMU 夹具和实验文档为准。

## 先读什么

想从一个可运行的例子开始，可以沿着乘法指令、WebGL 绘图事件、x86-64 程序、缺页和换页日志逐步实验。 [底层实验学习路线](docs/20-low-level-learning-path.md)

1. [产品简报](docs/00-product-brief.md) 说明目标、边界和成功指标。
2. [产品需求文档](docs/01-prd.md) 说明用户场景、功能优先级和 MVP 验收。
3. [路线图](docs/02-roadmap.md) 说明阶段、依赖和退出条件。
4. [系统架构](docs/03-architecture.md) 说明模块、数据流和接口。
5. [语言规范](docs/04-language-spec.md) 与 [VM 规范](docs/05-vm-spec.md) 是实现前必须冻结的契约。
6. [渲染规范](docs/06-rendering.md) 与 [QEMU 实验](docs/07-qemu-lab.md) 指导两个底层方向。
7. [测试计划](docs/09-test-plan.md) 和 [发布手册](docs/10-release-runbook.md) 用于交付。

## 目录约定

```text
docs/                 产品与技术文档
docs/templates/       实验、ADR、测试用例模板
spec/                 后续放置可机器校验的语言、ISA 和协议定义
crates/               Rust 实现，按模块拆分
web/                  WebGL 渲染器与浏览器 Playground
examples/             .qian 示例脚本
os/                   可选的 QEMU 裸机实验
```

## 运行脚本和调试

```sh
cargo run -p qian-cli -- run examples/hello.qian
cargo run -p qian-cli -- debug examples/scene.qian
```

示例输出 `hello 42`。在调试器中输入 `step` 执行一条指令，输入 `continue` 继续，输入 `break main:0` 注册指令地址断点。调试器显示操作数栈和局部变量。脚本支持数组、对象、可选类型标注和内置函数。 [CLI 契约](spec/cli.md) · [语言规范](docs/04-language-spec.md)

## 玩和编辑《灯径》

本地服务使用 Rust CLI 执行编辑器中的完整 Qian 脚本。页面可以逐帧运行、暂停、单步和回放 CLI 导出的事件。

```text
cargo build -p qian-cli
npm start --prefix web
```

在 [Playground](http://127.0.0.1:5173/) 打开原创迷宫《灯径》，点击运行，按空格开始。用方向键或 WASD 收集三盏灯并走到出口。点击「下载 .qian」可分享编辑后的卡带。示例菜单也可以打开原有 WebGL 动画。 [Web 使用说明](web/README.md) · [游戏源码](examples/lantern.qian)

暂停后打开「逐帧解释」，可以查看按键、变量变化、条件判断和绘制结果。点行号看源码，展开该行可查看 VM 指令和执行前后的栈。 [用一次右移查看执行过程](web/README.md#逐帧解释)

## 分发独立播放器

```sh
rustup target add wasm32-unknown-unknown
python tools/build_player.py
python -m http.server 5180 --bind 127.0.0.1 --directory web/dist
```

[独立播放器](http://127.0.0.1:5180/player/) 可打开 .qian、.qbc 和 .qcart。编译与执行都在浏览器内完成。看到「可离线游玩」后，可以断网刷新并载入本地卡带。生成的 `web/dist/player/` 可直接放到静态 HTTPS 站点。 [卡带规范](spec/console.md)

## 启动 QEMU 裸机实验

```sh
python os/build.py run --cartridge
```

内核从 BIOS 镜像启动，用同一套 Qian VM 运行《灯径》，画面输出到 VGA。可指定自己的 `.qian` 或预编译的 `.qbc`。 [安装与操作](os/README.md) · [游戏机规范](spec/console.md) · [产品路线图](docs/14-console-roadmap.md)

## 继续探索底层

裸机内核可以分配物理页、维护页表，并运行两个有独立地址空间的 ring 3 程序。原生编译器把 Qian 整数脚本转换为 Linux x86-64 汇编。CPU 软件渲染器可以将旋转立方体或 `.qian` 场景的指定帧输出成 PPM。 [底层实验路线](docs/16-low-level-roadmap.md) · [裸机内存管理设计](docs/17-kernel-memory-design.md)

QianOS 的 20 项基础实验覆盖用户线程、同步、ATA 与分页，以及两个 vCPU 之间的内存顺序和 TLB 失效。可从命令索引找到每组实验的复现入口和串口日志。 [QianOS 实验索引](os/README.md#qianos-实验索引)

内存压力实验覆盖干净归档页自动回收、私有匿名页换入换出、1／2／4 页预算下的混合负载，以及回收策略和磁盘等待的对照。四页预算的策略夹具中，FIFO 装入 7 次，Clock 装入 6 次。综合实验在一次 3 MiB 的 QEMU 启动中观察到计算任务在 IRQ 等待期间运行 4 个用户态 tick，随后内核回收归档页、安装磁盘文件页并换回匿名页，结束时归还全部 224 张物理页。 [复现与日志](os/README.md#内存压力实验) · [综合实验读法](docs/20-low-level-learning-path.md#7-跟踪一次完整的内存压力实验)

```sh
python os/build.py memory-test --release
python os/build.py native-test --release
python os/build.py scheduler-test --release
python os/build.py keyboard-test --release
python os/build.py elf-test --release
python os/build.py fs-test --release
python os/build.py process-test --release
python os/build.py pipe-test --release
python os/build.py exec-test --release
python os/build.py vmem-test --release
python os/build.py fork-test --release
python os/build.py shmem-test --release
python os/build.py futex-test --release
python os/build.py timed-futex-test --release
python os/build.py atomic-lock-test --release
python os/build.py poll-test --release
python os/build.py descriptor-test --release
python os/build.py file-mapping-test --release
python os/build.py runtime-disk-test --release
cargo run -p qian-cli -- native crates/qian-cli/tests/fixtures/native-sum.qian -o target/sum.asm
cargo run -p qian-raster -- scene web/playground/pixel-orbit.qian 16 target/orbit.ppm
```

原生汇编在 Linux x86-64 上用 `nasm -f elf64 target/sum.asm -o target/sum.o` 和 `cc target/sum.o -o target/sum` 构建。运行 `./target/sum` 输出 `55`。 [命令契约](spec/cli.md) · [验证结果](docs/IMPLEMENTATION_STATUS.md#底层实验)

`native-test` 会让同一份 Qian 脚本在 VM 和裸机内核的 ring 3 中运行，并核对输出及退出状态。在 Linux x86-64 上加 `--linux` 可同时核对原生 ELF。测试还验证用户态缺页和非法指令之后，内核能回收页并运行下一段程序。 [裸机原生实验](os/README.md#裸机原生程序)

`scheduler-test` 用 PIT 抢占两个独立的用户任务，验证任务切换时的寄存器、栈和私有页，以及其中一个任务缺页后的继续执行。 [单核抢占调度](os/README.md#单核抢占调度)

`keyboard-test` 验证用户任务可在读取键盘时阻塞，并由 PS/2 按键中断唤醒。 [阻塞式键盘读取](os/README.md#阻塞式键盘读取)

`elf-test` 验证静态 ELF64 的入口、跨页段、`.bss` 清零、页权限和分配失败回收。用 `run --elf` 可以加载独立链接的 QianOS 用户程序。 [静态 ELF64 程序](os/README.md#静态-elf64-程序)

`fs-test` 从只读 initramfs 启动 `/bin/init`，验证用户程序按路径打开文件、跨页读取并关闭文件描述符。 [实验与原理](docs/experiments/initramfs.md)

`process-test` 验证 `/bin/init` 能按路径启动子进程、等待指定 PID，并在子进程退出或发生异常后恢复运行。 [进程生命周期实验](docs/experiments/process-lifecycle.md)

`pipe-test` 验证两个用户进程通过匿名管道交换有序字节，满管道和空管道触发阻塞，对端关闭或退出后内核结束等待。 [匿名管道实验](docs/experiments/anonymous-pipe.md)

`exec-test` 用两种 QEMU 内存配置检验地址空间替换、参数栈、描述符延续，以及 ELF 装载中途耗尽物理页后的恢复。 [进程映像实验](docs/experiments/exec.md)

`vmem-test` 验证首次读写如何触发物理页分配与原指令重试，并对照只读写入、撤销后的访问和匿名页取指。 [按需分页实验](docs/experiments/demand-paging.md)

`fork-test` 验证父子进程共享已有物理页、写入时分离、共享文件偏移，以及物理页不足时的创建回滚。 [写时复制实验](docs/experiments/fork-cow.md)

`shmem-test` 对照共享区与私有区的父子写入，验证按需分配、同一物理帧的复用，以及 `unmap` 和 `exec` 引起的对象回收。 [共享内存实验](docs/experiments/shared-memory.md)

`futex-test` 控制共享内存上的发布与等待顺序，验证按条件入队、限量唤醒和等待键隔离。 [同步实验](docs/experiments/futex.md)

六项后续实验覆盖 PIT 驱动的等待超时、用户态原子锁、多描述符就绪、管线重定向、文件按需分页和运行期磁盘读取。 [命令与实验文档](os/README.md#同步内存与设备实验)

