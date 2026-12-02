# Qian Lab 底层实验学习路线

沿着 `.qian` 源码、VM 指令、图形事件和 QianOS 串口日志，观察一次操作怎样改变下一层的状态。每次先写下预测，再改一个输入，用反汇编、画面或日志定位结果从哪里开始变化。以下命令从仓库根目录执行。CLI 使用 Rust，Playground 需要 Node.js 20 或更新版本，裸机章节需要 QEMU、NASM 和交叉编译工具。 [QEMU 依赖安装](../os/README.md#安装依赖)

## 1. 一次乘法怎样进入局部变量

```sh
cargo run -p qian-cli -- run examples/hello.qian
cargo run -p qian-cli -- compile examples/hello.qian -o target/learning-hello.qbc
cargo run -p qian-cli -- disasm target/learning-hello.qbc
cargo run -p qian-cli -- debug examples/hello.qian
```

1. **预测。** `6 * 7` 要先把两个数送入操作数栈，乘法再取出它们并把结果压回栈。`answer` 需要一个局部变量槽。
2. **观察。** 调试器启动后输入四次 `step`。第三步执行 `Mul`，栈从 `[Number(6), Number(7)]` 变成 `[Number(42)]`。第四步执行 `Store(0)`，栈清空，局部变量槽变成 `Number(42)`。`continue` 输出 `hello 42`，输入 `quit` 退出。
3. **改动。** 将示例复制到 `target/learning-hello.qian`，把 `7` 改为 `8`。用副本重跑上述命令，预测字节码里哪个常量变化，检查第三步的乘法结果和最终输出是否同时变成 `48`。 [CLI 命令与调试契约](../spec/cli.md#调试会话) · [源脚本](../examples/hello.qian)

## 2. 从源码定位一条绘图事件

```sh
cargo build -p qian-cli
npm start --prefix web
```

1. **预测。** 在 Playground 的示例菜单选择「像素轨道」。`move(2, x, y, 0)` 移动黄色方块，`move(3, -x, -y, 0)` 将紫色方块放到相反的坐标。`present()` 提交当前帧。 [打开 Playground](http://127.0.0.1:5173/web/playground/)
2. **观察。** 用「下一帧」推进画面。在编辑器和 VM 面板里定位 `draw_frame` 的参数与 `move` 指令。也可以在另一终端运行下方的 `run --json`，查看同一脚本的 `render.move` 和 `render.present`。前者的 `args` 依次包含方块编号和三个坐标。
3. **改动。** 在编辑器里把 `move(3, -x, -y, 0)` 改为 `move(3, -x, y, 0)`，重置并运行。检查两个方块是否沿相同高度移动。要在终端核对改动，可把编辑后的脚本另存到 `target/learning-orbit.qian`，用副本重跑 `run --json`。 [Web 操作](../web/README.md#动手修改像素轨道) · [源脚本](../web/playground/pixel-orbit.qian)

```sh
cargo run -q -p qian-cli -- run web/playground/pixel-orbit.qian --json
```

还可以让 CPU 软件渲染器处理同一份脚本。下面两条命令分别输出第 1 帧与第 16 帧的 PPM 图像。对照 Playground 的两帧，检查三个方块的位置与遮挡关系。 [软件渲染实验](16-low-level-roadmap.md#cpu-软件渲染)

```sh
cargo run -p qian-raster -- scene web/playground/pixel-orbit.qian 1 target/learning-orbit-first.ppm
cargo run -p qian-raster -- scene web/playground/pixel-orbit.qian 16 target/learning-orbit-last.ppm
```

## 3. 同一段整数循环怎样运行在 VM 和 x86-64 上

```sh
cargo run -p qian-cli -- run crates/qian-cli/tests/fixtures/native-sum.qian
cargo run -p qian-cli -- native crates/qian-cli/tests/fixtures/native-sum.qian --target qian-os -o target/learning-sum.asm
python os/build.py native-test --release --source crates/qian-cli/tests/fixtures/native-sum.qian
```

1. **预测。** 循环累加 1 到 10，两条执行路径都应得到 `55` 和退出状态 `0`。
2. **观察。** 第一条命令让 VM 执行字节码。第二条命令生成 x86-64 汇编，可搜索 `add` 和 `int 0x80`，分别定位整数运算与 QianOS 系统调用。第三条命令将原生程序汇编后装入 QEMU，以 ring 3 运行，并比较 VM 输出与 `os/target/native/release/serial.log` 中的 `native: case=0 status=0 output=55`。
3. **改动。** 复制脚本到 `target/learning-sum.qian`，把循环终点从 `10` 改为 `20`。用副本重跑 VM、生成汇编和 `native-test`，核对输出是否都是 `210`。 [裸机原生运行](../os/README.md#裸机原生程序) · [原生编译约定](../spec/cli.md#原生编译)

VM 支持函数、数组、对象、字符串和渲染调用。原生后端覆盖 `i64` 算术、比较、分支、循环和单个整数输出，QianOS 装载的原生代码与用户栈各占一页。上面的双路径对照使用两条路径都支持的整数脚本。 [语言规范](04-language-spec.md) · [原生子集](../spec/cli.md#原生编译)

## 4. 一次用户态访问怎样变成物理页

```sh
python os/build.py vmem-test
```

1. **预测。** 保留 8 个虚拟页只登记地址范围。首次读取和首次写入分别触发缺页。夹具让两次访问落在相邻的 2 MiB 区间，所以每次要安装一个数据页和一张末级页表。
2. **观察。** 打开 `os/target/vmem/debug/serial.log`，找出保留、两次 `vmem: commit` 和解除映射的顺序。每次提交后少两张空闲物理页，解除映射后归还四张。`0x601ff008` 对应的页首是 `0x601ff000`。
3. **对照。** 查找首次读取和首次写入的错误码 `0x4`、`0x6`，再找只读页写入的 `0x7`。说明每个错误码中的存在位、读写位和用户位。将初始匿名页缺页与权限错误分别对应到恢复指令和任务退出。 [缺页位与页数记录](experiments/demand-paging.md)

## 5. 物理页紧张时，什么能丢弃，什么要保存

```sh
python os/build.py file-cache-budget-test
python os/build.py memory-pressure-test
python os/build.py mixed-pressure-test
```

1. **改变预算。** `file-cache-budget-test` 在 4 MiB 来宾依次访问 A、B、A。运行前预测一页和两页预算各会装入几次。对照 `os/target/file-cache-budget/debug/budget-1.log` 和 `budget-2.log`，分别统计 `filemap: fault` 中的 `mode=new`。一页组装入 3 次，两页组装入 2 次。跟踪重新装入 A 前的 `page-cache: reclaim`，并在夹具里定位对私有 COW 写入值的检查。 [预算对照与 COW](experiments/paging-and-tlb.md#13-文件干净页与私有-cow-页)
2. **改变回收入口。** `memory-pressure-test` 用受限来宾运行归档文件页和匿名页用例。打开 `os/target/memory-pressure/debug/serial.log`，对照 `page-cache: unmap` 与 `page-cache: reclaim` 的帧地址，用 `memory: pressure reclaim retry` 找到原缺页的重试，再核对 `fs: boot` 与 `fs: complete` 的空闲页数。打开同目录的 `swap.log`，用页地址和槽号跟踪两轮自动换出与换入。 [自动回收用例](../os/README.md#内存压力实验)
3. **改变磁盘结果。** 对照同目录的 `swap-read-once.log` 与 `swap-read-permanent.log`。预测第一次读错后两组分别会恢复还是退出。在两份日志中找到同一页和槽号，检查单次读错后的 `swap: in` 和持续读错后的 `swap: discard slot=0`。
4. **混合访问。** 打开 `os/target/mixed-pressure/debug/summary.json`，对照 1、2、4 帧三种预算。运行前预测一页和两页预算下匿名页 X 会被写出几次。用 `1-automatic.log` 核对 X 的换出、换入与 `ata: write`。一页预算下会换出 3 次，换入 2 次。四页预算足以同时保留 A、B、C 和 X，自动组重试计数为 0。 [内存压力研究计划](19-memory-pressure-plan.md)

## 6. 回收策略和 I/O 等待怎样改变结果

```sh
python os/build.py page-reclaim-policy-test
python os/build.py io-scheduling-test
```

1. **改变策略。** 对四页预算下的 `A B C D E B F B` 画一张驻留表。预测访问 F 时 FIFO 和 Clock 会移除哪个页。对照 `os/target/page-reclaim-policy/debug/fifo-4.log`、`clock-4.log` 和 `summary.json`。FIFO 回收 B，Clock 保留刚再次访问的 B 并回收 C，最后一次访问 B 只有 FIFO 需要重新装入。
2. **改变 I/O 等待路径。** 打开 `os/target/io-scheduling/debug/sync.log`、`irq.log` 和 `summary.json`。预测另一任务会在读者恢复前得到多少用户态 tick。同步 PIO 对照为 0，受控 IRQ 组为 4。在 `irq.log` 中用 `ticket` 对上读者阻塞、驱动处理 IRQ 和页面映射。在 `irq-permanent-error.log` 中确认故障只结束读者。

## 7. 跟踪一次完整的内存压力实验

```sh
python os/build.py pressure-scheduling-test
python os/build.py pressure-scheduling-test --release
```

在 3 MiB 来宾中，归档页 A 和匿名页 X 已驻留，磁盘文件页 D 和匿名页 Y 尚未分配。运行前预测最后一个空闲帧用完后，读取 D、写 Y、再读 X 会依次牺牲哪些页。打开 `os/target/pressure-scheduling/debug/serial.log`，按下列顺序查找串口标记。

1. `vmem: commit pid=1 address=0x40012000 ... pages-before=1 pages-after=0` 表示写入 X 用完最后一张空闲帧。
2. `disk-file: block ticket=1 pid=1` 表示读取 D 的任务已阻塞。后面的 `ata-async: irq ticket=1` 表示设备中断已到达。
3. `user: write_byte=0x42` 与 `user: write_byte=0x57` 标出 PID 2 的计算区间。两条都在 `ata-async: release ticket=1` 前，`summary.json` 记录这段实际运行了 4 个用户态 tick。
4. `page-cache: reclaim frame=0x2de000` 和 `disk-file: map ticket=1 ... frame=0x2de000` 共享帧地址。先回收 A，随后把原帧交给 D。
5. `swap: out address=0x40012000 slot=0` 对应第一次写 Y 后把 X 保存到槽 0。
6. `swap: out address=0x40013000 slot=1` 在回读 X 的缺页后出现。此时内核换出 Y，再用 `swap: in address=0x40012000 slot=0 writable=true` 恢复 X。
7. `user: write_byte=0x53` 表示来宾已逐字节验证数据。`swap: discard slot=1` 表示解除 Y 的映射时释放其槽。最后用 `fs: complete status=0 output=4 pages=224` 核对实验退出和物理页计数。

Release 的串口和摘要在对应 `release/` 目录。设备门槛只延后驱动处理已到达的 IRQ，这个夹具的匿名页换出和读回使用同步 ATA PIO。 [综合实验判据](19-memory-pressure-plan.md#同次启动综合验证)

## 8. 匿名换入等待时谁能继续运行

用相同的匿名页和计算任务分别跑同步与 IRQ 路径。依次追踪 `CR3` 切换、现有页表项修改后的 `invlpg`，以及整页数据读回后发布映射的顺序。 [异步匿名页换入练习](21-async-swap-in.md#动手验证)

## 9. 双核任务何时交出页表和物理帧

```sh
python os/build.py smp-scheduler-test
```

先预测 BSP 何时可以再次派发 AP、何时可以回收已撤销映射的帧，再到 `os/target/smp-scheduler/debug/` 对照三个日志。

1. 在 `migrate-2cpu.log` 按任务名和序号配对 `smp-sched: dispatch` 与 `smp-sched: stop`，跟踪 `left` 如何从 CPU 0 到 CPU 1 再回到 CPU 0。用 `summary.json` 核对调度序列和校验和。
2. 在 `shootdown-timeout-2cpu.log` 依次找 `stop timeout`、`shootdown revoke`、`shootdown timeout`、`shootdown ack` 和 `shootdown reclaimed`。对比两次超时探测中的 `allocated` 与原 `frame`。再定位 AP 的 `0x4` 缺页，核对同根任务的 `L`（`0x4c`）和 `S`（`0x53`）分别出现在缺页前后。
3. 在 `process-2cpu.log` 搜索 `vector=0x81`，核对 `cpu=0` 和 `cpu=1` 上的 `SYSCALL` 陷入。用同名 `.run.json` 确认这次运行的 vCPU 数量和镜像 SHA-256。

命令加 `--release` 可在 `release/` 目录得到同样的对照。 [双核研究计划](23-smp-user-scheduling-plan.md)

## 记录一次可复现的结论

选一节实验，留下基线与改动后各一条命令、一段能够定位结果的日志，以及一句说明变化原因的话。例如，一页预算在访问 B 前丢弃 A，因此下一次读 A 会再装入一页。两份日志中的 `mode=new` 数量支持这个结论。若借助 AI 解读，先让它指出预测需要的具体字段，再用本地输出核对。 [实验记录模板](templates/experiment-log.md)
