# dup2 与两级管道重定向

## 实验问题

独立程序只用约定好的输入和输出描述符编号。启动者怎样把其中一个程序的输出接到另一个程序的输入，并在新 ELF 启动后保持这条连接？ [进程映像实验](exec.md) · [匿名管道实验](anonymous-pipe.md)

## 调用约定

`int 0x80` 使用 `RAX=21` 调用 `dup2(oldfd, newfd)`，参数分别放在 `RDI`、`RSI`。有效槽位为 0 到 7。成功返回 `newfd`，无效源或越界目标返回 `EBADF`。源与目标相同且已打开时直接返回该编号。目标原来打开时，内核复制对源对象的引用，更新目标槽位，再释放被替换的引用。无效调用在变更任何槽位前返回。

对文件，两个描述符指向同一个打开文件记录，因而共享偏移。对管道，每个描述符持有同一环形缓冲区的读端或写端引用。`fork` 复制子进程的描述符表并增加各对象的引用数，`exec` 替换页表和寄存器但保留这张表。退出和显式 `close` 都减少引用数，最后一个写端关闭才会在读端缓冲区耗尽后产生 EOF。 [描述符与文件偏移](../../os/src/files.rs) · [引用计数与调度](../../os/src/process.rs)

## 两级对照

```mermaid
flowchart LR
    A["PID 2 /bin/producer<br/>fd 1 写入 qian!"] --> P0["管道 0"]
    P0 --> B["PID 3 /bin/upper<br/>fd 0 读取，fd 1 写入 QIAN!"]
    B --> P1["管道 1"]
    P1 --> C["PID 1 /bin/init<br/>fd 4 读取"]
```

父进程先验证文件重定向。分别打开 `ABC` 和 `XYZ` 后，先从 fd 0 读到 `A`。无效重定向后仍从 fd 1 读到 `X`。将 fd 0 复制到 fd 1 后，交替读取两个槽依次得到 `B`、`C`。再将已经指向同一对象的两个槽重定向一次，仍保持 EOF。

随后父进程建立两个管道并创建两个子进程。PID 2 先用第一个管道写端替换另一个管道写端，再把同一引用放进 fd 1。PID 3 将第一个管道读端重定向至 fd 0，将第二个管道写端重定向至 fd 1。各进程关闭多余引用后，两个子进程各自 `exec`。第一级写出 `qian!`，第二级读到 EOF 后把前四字节转成大写。父进程在第二个管道核对 `QIAN!` 和 EOF，再分别收集退出状态 `31`、`32`。 [父子进程编排](../../os/tests/descriptor/parent.asm) · [重定向后的独立程序](../../os/tests/descriptor/stage.asm)

同一套生产者与转换程序运行两次，只改变父进程关闭管道 0 的 fd 3 的时机。

| 父进程的操作 | 串口观测 |
| --- | --- |
| 建好子进程后关闭 fd 3 | 普通路径中，生产者退出时最后一个写端关闭。PID 3 读走五字节后，下一次读取直接得到 EOF |
| 保留 fd 3 并等待按键 | 生产者退出且 PID 3 读空后，仍有一个写端，PID 3 的下一次读取阻塞。宿主注入 `a`，父进程关闭 fd 3，内核记录 `writers=0`，随后唤醒 PID 3 并返回 `0` |

Debug 和 Release 的两个对照均记录两次页表根替换、每条管道各传输五字节及所有端点归零。两种对照均得到 `QIAN!`、状态 `0` 与输出 `2132`，可用物理页恢复至 7,648。 [宿主验证](../../os/descriptor_test.py)

```sh
python os/build.py descriptor-test
python os/build.py descriptor-test --release
```

串口日志位于 `os/target/descriptor/{debug,release}/{close-early,retain-writer}/serial.log`。
