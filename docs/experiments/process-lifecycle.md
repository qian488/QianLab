# 从路径启动子进程并等待退出

## 实验问题

只读 initramfs 已经能按路径装载 `/bin/init`。这一实验把装载入口交给用户进程，观察内核怎样创建子进程、暂停等待它的父进程，并在子进程退出或发生故障后恢复父进程。一个受键盘输入控制的子进程用来区分等待已经退出的进程和真正阻塞。 [initramfs 与文件读取实验](initramfs.md)

## 内核怎样交付结果

`spawn` 进入 `int 0x80` 后，内核校验用户路径所在的页，把路径复制进内核缓冲区，并保存系统调用后的用户上下文。调度器按路径在归档中找到 ELF，验证并映射到新的页表，再分配 PID。子进程有自己的栈、寄存器和文件描述符表。父进程下一次被调度时，从 `int 0x80` 后继续，`RAX` 带回新 PID 或错误码。 [系统调用实现](../../os/src/user.rs) · [调度与回收](../../os/src/process.rs)

`wait(pid)` 只接受调用者自己的直接子进程。子进程仍在运行时，父进程移出就绪队列。子进程结束时，调度器先切回内核页表并释放用户页，再保存退出状态。如果父进程正等这个 PID，调度器把结果写进父进程保存的 `RAX` 并恢复其就绪状态。如果父进程稍后才调用 `wait`，它会当场取走已经保存的状态。取走状态后该槽位可再分配，PID 继续递增。 [页表释放](../../os/src/memory.rs) · [进程实现](../../os/src/process.rs)

```mermaid
sequenceDiagram
    participant P as 父进程
    participant K as 内核调度器
    participant C as 子进程
    P->>K: wait(pid)
    K->>K: 保存父进程上下文并标记为等待
    C->>K: exit(43)
    K->>K: 释放子进程用户页
    K->>K: 将 43 写入父进程保存的 RAX
    K-->>P: 恢复并返回 43
```

进程表最多有 8 个槽位，包含 `/bin/init` 和待回收状态。普通子进程结束时，它仍存活或待回收的后代归入 `/bin/init`。本实验镜像以 `/bin/init` 退出作为结束条件，随后释放表中仍持有的所有用户页。 [进程表和清理逻辑](../../os/src/process.rs)

## 系统调用约定

调用号和返回值使用 `RAX`。路径以绝对 UTF-8 路径传入，最长 256 字节，长度字段按字节计。

| 编号 | 调用 | 参数 | 结果 |
| --- | --- | --- | --- |
| `7` | `spawn` | `RDI` 路径地址，`RSI` 长度 | 正整数 PID 或负错误码 |
| `8` | `wait` | `RDI` 指定 PID | 普通退出状态或负错误码 |

`spawn` 在文件缺失、ELF 无效、缓冲区无效时分别返回 `ENOENT`、`ENOEXEC`、`EFAULT`。进程表耗尽返回 `EAGAIN`，物理页耗尽返回 `ENOMEM`。`wait` 在 PID 不属于调用者或已回收时返回 `ECHILD`。用户态异常使用 `EIO` 表示，超出有符号返回值范围的正常退出状态使用 `EOVERFLOW` 表示。 [系统调用入口](../../os/src/user.rs) · [错误和退出状态处理](../../os/src/process.rs)

## 对照实验与判据

宿主将各个测试 ELF 放进同一个启动归档。PID 1 先等待第二个孩子，再等待第一个。QEMU 驱动在日志同时显示 PID 3 等键盘、PID 1 等 PID 3 后，才向 PS/2 控制器送入 `a`。随后 PID 5 创建两个子进程并退出。驱动在 PID 1 收养并等待 PID 7 后送入 `b`。按键的注入时机由状态记录决定。 [父进程](../../os/tests/process/parent.asm) · [子进程](../../os/tests/process/child.asm) · [宿主验证](../../os/process_test.py)

| 实验条件 | 判据 |
| --- | --- |
| PID 3 等键盘，PID 1 等 PID 3 | 注入按键后 PID 3 恢复并以 `43` 退出，PID 1 收到 `43` |
| PID 2 早已退出 | PID 1 随后立即取走 `42`，重复等待返回 `ECHILD` |
| PID 3 尝试等待兄弟进程 PID 2 | 返回 `ECHILD`，PID 1 仍能回收 PID 2 |
| PID 4 触发 `#UD` | 内核记录异常，父进程收到 `EIO` 并继续 |
| 父子在各自地址空间使用相同的虚拟地址 | 父进程恢复后私有数据、寄存器、XMM 和栈值保持原值。子进程打开同一文件从 `A` 开始读，父进程已有描述符继续读到 `B` |
| PID 5 退出时，PID 6 已结束，PID 7 仍在等键盘 | 两者归入 PID 1。PID 1 立即取走 PID 6 的 `42`，再阻塞等待 PID 7。注入 `b` 后得到 `47` |
| PID 8 仍在等键盘时 PID 1 退出 | 内核释放 PID 8 的页，空闲物理页数回到启动前 |

```sh
python os/build.py process-test
python os/build.py process-test --release
```

Debug 和 Release 均观察到阻塞等待、立即等待、故障回收、孤儿进程接管和存活子进程清理。父进程以状态 `0` 退出并输出 `4242`，可用物理页恢复到 7,648。串口日志在 `os/target/process/debug/serial.log` 和 `os/target/process/release/serial.log`。 [运行入口](../../os/README.md#按路径启动子进程)
