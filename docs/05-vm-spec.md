# Qian VM 与字节码规范草案

## 执行模型

Qian VM 是基于操作数栈的确定性虚拟机。每个调用帧包含指令指针、局部变量槽和返回地址。堆对象由句柄引用，第一版采用显式引用计数或简单 tracing collector，具体选择记录在 ADR 中。

## 核心状态

```text
VmState {
  bytecode_version
  instruction_pointer
  value_stack
  call_stack
  locals
  heap
  resource_budget
}
```

## 指令集 v0

| 指令 | 栈行为 | 说明 |
| --- | --- | --- |
| `CONST k` | `-> value` | 压入常量表项 |
| `POP` | `value ->` | 丢弃栈顶 |
| `LOAD slot` | `-> value` | 读取局部变量 |
| `STORE slot` | `value ->` | 写入局部变量 |
| `ADD` | `a b -> a+b` | 整数加法 |
| `SUB` | `a b -> a-b` | 整数减法 |
| `MUL` | `a b -> a*b` | 整数乘法 |
| `DIV` | `a b -> a/b` | 除零报错 |
| `EQ` | `a b -> bool` | 相等比较 |
| `JUMP addr` | `->` | 无条件跳转 |
| `JUMP_IF_FALSE addr` | `bool ->` | 条件跳转 |
| `CALL argc` | `fn args -> result` | 建立调用帧 |
| `RETURN` | `value -> result` | 返回调用者 |
| `PRINT` | `value ->` | 宿主输出 |
| `EMIT kind` | `value ->` | 发出结构化事件 |
| `HALT` | `->` | 正常结束 |
| `ARRAY count` | `values -> array` | 按求值顺序收集元素 |
| `OBJECT keys` | `values -> object` | 将操作数与指令携带的字段名配对 |
| `INDEX` | `collection key -> value` | 读取数组元素或对象字段 |
| `BUILTIN name` | `args -> result` | 执行内置函数 |
| `CHECK_TYPE type` | `value -> value` | 校验栈顶值的类型 |

## 不变量

- 指令指针始终指向合法指令边界。
- 任何指令执行前后，栈高度符合其签名。
- 局部槽和堆句柄不能越界。
- 资源预算耗尽时停止并返回可诊断错误。
- 每个数组和对象最多嵌套 128 层，其展开值总数最多为 65,536，字符串和键的 UTF-8 总字节数最多为 16 MiB。超过限制时执行返回资源错误。

## 堆使用估算

`Execution::heap_bytes()` 统计当前操作数栈和所有调用帧中的字符串、数组元素槽、对象键值槽及其文本。共享集合的内容只计算一次。该估算只反映当前可达值的有效载荷，分配器开销和预留容量属于宿主的内存统计。

## 调试协议

可恢复的 `Execution` 支持单条指令推进。快照包含函数名、函数内指令序号、下一条指令、操作数栈与当前调用帧的局部变量。CLI 在每次调试命令结束时发送快照。 [调试会话契约](../spec/cli.md#调试会话)

## 字节码格式

头部依次包含魔数 `QBC0`、格式版本、ISA 版本、入口函数序号、函数数量。编码采用小端序。格式版本 1 支持 ISA 1 和 ISA 2，后者追加集合、类型检查和内置函数指令。虚拟机可通过 `Bytecode::decode_bytes` 从内存中的字节片段解码两种 ISA，该接口也可用于 `no_std` 宿主。

