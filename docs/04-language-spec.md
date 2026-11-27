# Qian 语言规范草案

## 设计目标

语言优先服务于编译器和 VM 教学。值模型小，语义确定，错误位置可追踪。

## 示例

```qian
fn fib(n) {
  if n <= 1 {
    return n;
  }
  return fib(n - 1) + fib(n - 2);
}

let answer = fib(8);
print(answer);
```

## 最小值类型

- `null`
- `bool`
- `number`，第一版使用有符号 64 位整数
- `string`
- `function`

类型错误在运行前尽量报告。第一版允许动态值，但编译器必须拒绝明确不可能的操作。

## 词法规则

- 标识符由字母或下划线开头，可包含数字。
- 数字是十进制整数。
- 字符串使用双引号，支持 `\\` 和 `\"`。
- `//` 到行尾是注释。
- 关键字包括 `let`、`fn`、`if`、`else`、`while`、`return`、`true`、`false` 和 `null`。

## EBNF

```ebnf
program      = declaration* ;
declaration  = let_decl | fn_decl | statement ;
let_decl     = "let" , identifier , "=" , expression , ";" ;
fn_decl      = "fn" , identifier , "(" , parameters? , ")" , block ;
statement    = block | if_stmt | while_stmt | return_stmt | expression_stmt ;
block        = "{" , declaration* , "}" ;
if_stmt      = "if" , expression , block , ("else" , block)? ;
while_stmt    = "while" , expression , block ;
return_stmt  = "return" , expression? , ";" ;
expression_stmt = expression , ";" ;
expression   = assignment ;
assignment   = identifier , "=" , assignment | equality ;
equality     = comparison , (("==" | "!=") , comparison)* ;
comparison   = term , (("<" | "<=" | ">" | ">=") , term)* ;
term         = factor , (("+" | "-") , factor)* ;
factor       = unary , (("*" | "/") , unary)* ;
unary        = ("!" | "-")? , call ;
call         = primary , ("(" , arguments? , ")")* ;
primary      = number | string | "true" | "false" | "null" | identifier | "(" , expression , ")" ;
```

## 作用域与函数

块创建词法作用域。名称解析从当前作用域向外查找。重复声明、读取未声明名称和不可调用值都必须产生稳定诊断。函数调用建立新调用帧，参数按值传递，递归受最大深度限制。

## 标准库最小集

`print(value)` 输出文本，`emit(event)` 产生结构化事件，`clock()` 返回单调递增的逻辑时间。标准库调用属于 VM 宿主能力，必须在沙箱策略中显式启用。

## 兼容性规则

语言版本写入字节码头。语法扩展必须有新版本或向后兼容证明。任何改变求值顺序的修改都必须新增语义测试。

