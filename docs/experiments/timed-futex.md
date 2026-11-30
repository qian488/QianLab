# PIT 驱动的定时 futex

## 研究问题

普通 `futex_wait` 会等待显式唤醒。定时等待还需要把共享字比较、等待队列和 PIT 的 tick 连接起来。

## 系统调用

`int 0x80` 使用 `RAX=19` 调用 `futex_wait_timeout`。`RDI` 是共享字地址，`RSI` 是期望的 `u32` 值，`RDX` 是相对 tick 数。共享字要求自然对齐且当前页已驻留。成功唤醒返回 `0`，比较不匹配返回 `-11`（`EAGAIN`），截止 tick 到达返回 `-110`（`ETIMEDOUT`）。匹配时传入 `0` 会立即超时，`now + timeout` 溢出返回 `-22`（`EINVAL`）。[系统调用分发](../../os/src/user.rs)

调度器把匹配成功的等待者连同 `deadline = now + timeout` 加入等待队列。每次调度和每次 `futex_wake` 都会独立读取当前 tick，先处理满足 `now >= deadline` 的等待者。显式唤醒再按入队顺序选择仍在队列里的任务。所有任务阻塞时，只要有定时等待者，调度器就通过 `HLT` 等中断。PIT 以约 100 Hz 触发 IRQ 并推进时钟。[超时和唤醒逻辑](../../os/src/process.rs)

## 实验场景

父进程映射一个共享页并派生两个等待者。PID 2 等待 4 tick，PID 3 在同一个共享字上等待 40 tick，父进程通过 `wait` 等 PID 2 退出。三个进程同时阻塞时，只有 PIT IRQ 能推进实验。预计第一次截止后 PID 2 返回 `ETIMEDOUT`，同一个 tick 上的 `wake(1)` 唤醒仍有时间的 PID 3。随后父进程在相邻共享字上等待，跨过 PID 3 的原始截止时间，再唤醒原共享字，预计返回 `0`。[用户程序](../../os/tests/timed_futex/program.asm)

Debug 和 Release 均记录到以下顺序。串口中的对象编号是该次启动分配的共享区编号。

```text
futex: block pid=2 object=1 offset=0x0 value=0 deadline=4
futex: block pid=3 object=1 offset=0x0 value=0 deadline=40
process: wait parent=1 pid=2 blocked
futex: timeout pid=2 object=1 offset=0x0 deadline=4 tick=4
process: exit pid=2 status=101
futex: wake pid=1 object=1 offset=0x0 limit=1 woken=1 tick=4
process: exit pid=3 status=102
futex: timeout pid=1 object=1 offset=0x4 deadline=49 tick=49
futex: wake pid=1 object=1 offset=0x0 limit=1 woken=0
```

验证器还检查退出后的物理页计数等于启动时的计数。来宾程序在同一共享字上依次运行期望值错误、零时长和溢出时长对照，核对 `EAGAIN`、`ETIMEDOUT` 和 `EINVAL`。[宿主验证器](../../os/timed_futex_test.py)

## 复现

```sh
python os/build.py timed-futex-test
python os/build.py timed-futex-test --release
```

每次构建的启动归档和串口日志保存在 `os/target/timed-futex/` 下对应的构建目录。
