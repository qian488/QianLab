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

## 不变量

- 指令指针始终指向合法指令边界。
- 任何指令执行前后，栈高度符合其签名。
- 局部槽和堆句柄不能越界。
- 资源预算耗尽时停止并返回可诊断错误。

## 调试协议

每条指令可产生 `before`、`after`、`error` 事件。调试器支持暂停、继续、单步、断点、读取栈和读取局部变量。事件包含字节码偏移和源位置映射。

## 字节码格式

头部包含魔数 `QBC0`、格式版本、ISA 版本、常量表长度、函数表长度和入口偏移。编码采用小端序。格式不兼容时必须拒绝加载。

