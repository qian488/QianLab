# 文件映射与按需分页

把同一个 initramfs 文件放进两个进程的地址空间，两个进程可以使用不同的虚拟地址读取同一个物理页。实验还让一个进程修改私有映射，观测 CPU 如何用缺页异常把共享的文件原页与私有副本分开。

## 从描述符到物理页

`open` 找到只读归档中的文件，打开文件描述持有文件字节和顺序读取偏移。`map_file` 取出文件的静态字节，并用显式偏移建立虚拟区间。之后关闭描述符，映射继续持有文件 backing。对同一个归档条目的任意一次打开都会找到同一份静态字节。现有映射按这个身份选择 backing，每个 backing 的帧表使用文件内的页编号。 [描述符](../../os/src/files.rs) · [映射区间](../../os/src/vmem.rs) · [文件 backing](../../os/src/memory/backings.rs)

保留区间时只添内核元数据。CPU 第一次读到空 PTE 时产生 `#PF`，内核取得故障地址对应的文件偏移。第一位访问者获得一个新物理帧，内核复制该页覆盖的文件字节并对页尾补零。随后映射同一文件页的进程从 backing 获得相同的帧号。串口 `filemap: fault` 记录虚拟地址、文件偏移、backing 编号、帧号和分配前后的页数。 [缺页分配](../../os/src/memory.rs)

私有可写映射先把文件帧作为只读页装入 PTE，并设置内核软件位 `COW`。写入该 PTE 时，CPU 报告 `#PF` 错误码 `0x7`。内核复制文件页，将写入者的 PTE 指向可写副本，再从原指令恢复。若第一次访问就是写入，指令先触发缺页装入原页，再触发写保护异常。文件 backing 持有原帧引用，所以即使只有一处用户映射，写入也会分配私有副本。`fork` 同时继承 backing 引用和已装入的页，已分离的可写副本继续遵循普通 `fork` COW 规则。 [COW、页表与帧引用](../../os/src/memory.rs) · [fork 原理](fork-cow.md)

完整 `unmap` 释放区间内的 PTE 和空页表，进程退出与 `exec` 替换也回收原地址空间。每个区间释放一个 backing 引用，最后一个区间离开后归还所有缓存的文件帧。 [区间释放](../../os/src/vmem.rs) · [进程映像](../../os/src/user.rs)

## ABI 和边界

initramfs 进程在 `RAX` 中传 `22` 并执行 `int 0x80`。成功时 `RAX` 返回指定的虚拟地址。 [系统调用入口](../../os/src/user.rs)

| 寄存器 | 参数 | 取值 |
| --- | --- | --- |
| `RDI` | `address` | 4 KiB 对齐的用户虚拟地址 |
| `RSI` | `length` | 4 KiB 到 256 KiB，按页对齐 |
| `RDX` | `prot` | `1` 表示读，`3` 表示读写，两者都是 NX |
| `R10` | `fd` | 已打开的 initramfs 常规文件描述符 |
| `R8` | `offset` | 4 KiB 对齐的文件字节偏移 |
| `R9` | `flags` | `0` 表示私有映射，`1` 表示共享只读映射 |

关闭的描述符和管道返回 `EBADF`。请求共享写权限返回 `EACCES`。无效范围、对齐或选项返回 `EINVAL`，与已保留区间或已有页重叠返回 `EEXIST`，元数据槽不足返回 `ENOMEM`。`unmap` 使用 syscall `14`，地址和长度必须等于原区间。

末个部分页复制到 EOF 并补零。整页的文件偏移达到或超过 EOF 时，首次访问无法完成缺页处理，进程按现有未处理 `#PF` 路径退出，父进程的 `wait` 返回 `-5`。同样的退出结果适用于对只读映射执行写入。 [缺页异常路径](../../os/src/process.rs)

## QEMU 对照

归档包含 4,101 字节。父进程把文件映射到横跨 2 MiB 边界的两个虚拟页，关闭描述符后依次读出两个页的内容。子进程通过另一次 `open` 从偏移 `0x1000` 起映射一页，映射地址使用 `0x70400000`。串口应先记录父进程第二页 `mode=new`，然后记录子进程 `mode=reuse`，两个事件的帧号相等。子进程写入后记录一次 `cow: write ... mode=copy`，父进程再次读到原页字节和零尾。 [汇编夹具](../../os/tests/file_mapping/program.asm) · [宿主验证](../../os/file_mapping_test.py)

| 对照 | 可观测结果 |
| --- | --- |
| 子进程在只读页上写入 | `#PF 0x7`，没有该进程的 COW 事件，父进程收到 `-5` |
| 子进程读取整页位于 EOF 后的映射 | `#PF 0x4`，没有该页的文件帧安装事件，父进程收到 `-5` |
| 父进程解除最后一个区间 | `refs=0` 时 backing 归还两页，进程退出后空闲页恢复到开机值 |

```sh
python os/build.py file-mapping-test
python os/build.py file-mapping-test --release
```

每个配置保存归档、ELF、`serial.log` 和 `qemu.stderr.log` 到 `os/target/file-mapping/debug/` 或 `os/target/file-mapping/release/`。
