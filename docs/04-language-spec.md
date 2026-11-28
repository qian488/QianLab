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
- `array`，元素可以是任意 Qian 值
- `object`，使用字符串作为键

函数通过名称调用。编译器检查字面量和带标注的值，拒绝可确定的类型错误。无标注变量可以在赋值时改变类型。动态值进入带标注的变量、参数或返回值时，由虚拟机检查其实际类型。数组和对象的标注检查集合类型，元素和字段的类型由各次取值决定。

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
let_decl     = "let" , identifier , type_annotation? , "=" , expression , ";" ;
fn_decl      = "fn" , identifier , "(" , parameters? , ")" , type_annotation? , block ;
parameters   = parameter , ("," , parameter)* ;
parameter    = identifier , type_annotation? ;
type_annotation = ":" , ("null" | "bool" | "number" | "string" | "array" | "object") ;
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
call         = primary , ("(" , arguments? , ")" | "[" , expression , "]" | "." , identifier)* ;
primary      = number | string | "true" | "false" | "null" | identifier
             | "(" , expression , ")" | array | object ;
array        = "[" , arguments? , "]" ;
arguments    = expression , ("," , expression)* , ","? ;
object       = "{" , (field , ("," , field)* , ","?)? , "}" ;
field        = (identifier | string) , ":" , expression ;
```

## 作用域与函数

块创建词法作用域。名称解析从当前作用域向外查找。重复声明、读取未声明名称和不可调用值都必须产生稳定诊断。函数调用建立新调用帧，参数按值传递，递归受最大深度限制。

## 数组和对象

下标从零开始，数组下标越界时执行报错。用 `obj.name` 或 `obj["name"]` 读取对象字段，缺失的字段返回 `null`。对象字段值按照源码顺序求值，`keys` 按字符串顺序返回键。数组和对象按内容比较，更新函数返回新的集合。语句开头的花括号标记语句块，独立的对象表达式可写成 `({name: "Qian"});`。

```qian
fn total(values: array): number {
  return values[0] + values[1];
}

let demo: object = {values: push([19], 23)};
print(total(demo.values));
```

## 标准库

| 函数 | 用途 |
| --- | --- |
| `print(...)`、`emit(...)` | 写入宿主的文本输出和事件列表 |
| `clock()` | 返回当前程序已执行的指令数，含本次调用指令 |
| `len(value)` | 返回字符串的 Unicode 标量数、数组长度或对象的键数 |
| `push(array, value)`、`set_at(array, index, value)` | 返回追加元素或替换指定下标元素后的数组 |
| `keys(object)`、`has(object, key)` | 返回排序后的键数组或检查键是否存在 |
| `set(object, key, value)` | 返回写入该字段后的对象 |
| `str(value)`、`type(value)` | 返回值的文本表示或类型名称 |
| `abs(number)`、`min(a, b)`、`max(a, b)` | 返回绝对值、较小值和较大值 |

## 兼容性规则

字节码格式版本仍为 1。集合指令、类型检查指令和新内置函数使用 ISA 2。虚拟机仍可执行现有的 ISA 1 文件，编译器也会为仅使用原有指令的脚本生成 ISA 1。

