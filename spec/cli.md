# CLI 契约草案

## 命令

```text
qian run <file.qian> [--trace]
qian compile <file.qian> -o <file.qbc>
qian disasm <file.qbc>
qian repl
qian debug <file.qian>
```

## 输出约定

默认输出面向人阅读。`--json` 输出结构化诊断和事件，字段名与 `docs/03-architecture.md` 一致。标准错误输出诊断，标准输出输出脚本结果或反汇编内容。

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

