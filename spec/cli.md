# CLI 契约草案

## 命令

```text
qian run <file.qian> [--trace] [--json]
qian compile <file.qian> -o <file.qbc>
qian native <file.qian> -o <file.asm> [--target qian-os]
qian disasm <file.qbc>
qian replay <file.qbc> <mask,mask,...>
qian repl
qian debug <file.qian> [--json]
```

## 输出约定

默认输出面向人阅读。`run --json` 的标准输出是按执行顺序排列的 NDJSON，包含 `vm.output`、`vm.emit` 和 `render.*`。前两类带 `text` 字段，渲染事件带 `args` 数组。命令级错误与 `--trace` 反汇编写入标准错误。

## 调试会话

`debug` 编译脚本并停在入口。标准输入每行接收一条命令。

| 命令 | 行为 |
| --- | --- |
| `step` | 执行一条指令 |
| `frame [mask]` | 设置当前按键值并执行到 `present()`、断点或程序结束。省略掩码时使用 0。 |
| `continue` | 执行到断点或程序结束 |
| `break <function>:<pc>` | 添加函数内指令序号断点 |
| `quit` | 结束会话 |

`debug --json` 在会话打开和每条命令结束后发送 `vm.state`。状态包括 `status`、`function`、`pc`、`instruction`、`instructions`、`stackDepth`、`callDepth`、`heapBytes`、`stack`、`locals`、已提交的 `frame` 数和布尔值 `console`。`status` 为 `paused`、`finished` 或 `error`，错误信息附在 `message` 中。`step` 和 `continue` 沿用最近一次设置的掩码。游戏机调试器的单条命令最多推进 1,000,000 条指令，达到此上限时暂停并允许继续。

在 `debug --json` 会话中，`trace frame [mask]` 或 `trace step` 会在 `vm.state` 前附加一条 `vm.trace`。`frame` 是命令结束时的已提交帧数，`buttons` 是该次执行的按键掩码。`complete` 表示本次执行提交了画面，`fromFrameStart` 表示记录从上一帧提交之后或程序入口开始。

`steps` 按执行顺序列出指令地址、函数、调用深度、源码行列和执行前后的栈。变量写入、条件判断、函数调用与返回、渲染指令和执行错误各自附带对应的细节。行列从 1 开始，编译器生成的指令可以省略行列。栈预览最多显示顶部 8 项，并附带实际深度。较长的字符串和集合会缩略，超出 JavaScript 安全整数范围的数字用十进制字符串传输。每次最多记录 8,000 条指令和约 3 MiB 的细节，触及记录上限时 `truncated` 为 `true`，脚本继续正常执行。

## 卡带回放

`qian replay` 对同一份字节码依次应用最多 4096 个十进制按键掩码，每个取值 0–31。每次 `present()` 后输出从 1 开始的帧编号、按键掩码与画面哈希。如果程序在输入序列用完前终止，回放返回运行时错误。 [游戏机规范](console.md)

## 原生编译

`qian native` 支持 `i64` 常量和局部变量、带溢出检查的加减乘与取负、整数比较、条件分支和循环。每条执行路径最多输出一个整数。编译器检查分支合流的栈类型和局部变量初始化，并附源码位置。两个目标都使用与 VM 一致的整数溢出和指令预算退出码。

- 默认目标使用 Linux x86-64 System V 调用约定。用 `nasm -f elf64` 汇编，再用 `cc` 链接。
- `qian-os` 用 `nasm -f bin` 生成可直接装载的机器码，代码与用户栈各限一页。`int 0x80` 调用编号放入 `RAX`。编号 `2` 从 `RDI` 读取一个 `i64` 结果，编号 `1` 从 `RDI` 读取退出状态。 [裸机运行命令](../os/README.md#裸机原生程序)

## 退出码

| 退出码 | 含义 |
| --- | --- |
| 0 | 成功 |
| 2 | 参数或文件错误 |
| 3 | 词法、语法或编译错误 |
| 4 | VM 运行时错误 |
| 5 | 资源预算错误 |
| 6 | 渲染或宿主环境错误 |

退出码一旦在 `0.x` 版本公开，就只能新增值，不能改变已有含义。

