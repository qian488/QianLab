# CLI 契约草案

## 命令

```text
qian run <file.qian> [--trace] [--json]
qian compile <file.qian> -o <file.qbc>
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

## 卡带回放

`qian replay` 对同一份字节码依次应用最多 4096 个十进制按键掩码，每个取值 0–31。每次 `present()` 后输出从 1 开始的帧编号、按键掩码与画面哈希。如果程序在输入序列用完前终止，回放返回运行时错误。 [游戏机规范](console.md)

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

