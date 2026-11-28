use qian_vm::{Bytecode, Function, Instruction, Value};
use std::collections::HashMap;
use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrontendError {
    pub message: String,
    pub span: Span,
}
impl fmt::Display for FrontendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: {}",
            self.span.line, self.span.column, self.message
        )
    }
}
impl std::error::Error for FrontendError {}

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    Number(i64),
    String(String),
    Ident(String),
    Let,
    Fn,
    If,
    Else,
    While,
    Return,
    True,
    False,
    Null,
    Plus,
    Minus,
    Star,
    Slash,
    Bang,
    Equal,
    EqualEqual,
    BangEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    LeftParen,
    RightParen,
    LeftBrace,
    RightBrace,
    Comma,
    Semicolon,
    Eof,
}
#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    span: Span,
}

fn lex(source: &str) -> Result<Vec<Token>, FrontendError> {
    let chars: Vec<char> = source.chars().collect();
    let mut i = 0;
    let mut line = 1;
    let mut col = 1;
    let mut tokens = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            col += 1;
            continue;
        }
        if c == '\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        let span = Span { line, column: col };
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
                col += 1;
            }
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
                col += 1;
            }
            let text: String = chars[start..i].iter().collect();
            let n = text.parse().map_err(|_| FrontendError {
                message: "invalid integer".into(),
                span,
            })?;
            tokens.push(Token {
                kind: TokenKind::Number(n),
                span,
            });
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
                col += 1;
            }
            let text: String = chars[start..i].iter().collect();
            let kind = match text.as_str() {
                "let" => TokenKind::Let,
                "fn" => TokenKind::Fn,
                "if" => TokenKind::If,
                "else" => TokenKind::Else,
                "while" => TokenKind::While,
                "return" => TokenKind::Return,
                "true" => TokenKind::True,
                "false" => TokenKind::False,
                "null" => TokenKind::Null,
                _ => TokenKind::Ident(text),
            };
            tokens.push(Token { kind, span });
            continue;
        }
        if c == '"' {
            i += 1;
            col += 1;
            let mut out = String::new();
            let mut closed = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '"' {
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                if ch == '\\' {
                    if i + 1 >= chars.len() {
                        break;
                    }
                    let esc = chars[i + 1];
                    match esc {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        _ => {
                            return Err(FrontendError {
                                message: format!("unknown escape \\{}", esc),
                                span,
                            })
                        }
                    };
                    i += 2;
                    col += 2;
                } else {
                    if ch == '\n' {
                        line += 1;
                        col = 1;
                    } else {
                        col += 1;
                    }
                    out.push(ch);
                    i += 1;
                }
            }
            if !closed {
                return Err(FrontendError {
                    message: "unterminated string".into(),
                    span,
                });
            }
            tokens.push(Token {
                kind: TokenKind::String(out),
                span,
            });
            continue;
        }
        let (kind, advance) = match c {
            '(' => (TokenKind::LeftParen, 1),
            ')' => (TokenKind::RightParen, 1),
            '{' => (TokenKind::LeftBrace, 1),
            '}' => (TokenKind::RightBrace, 1),
            ',' => (TokenKind::Comma, 1),
            ';' => (TokenKind::Semicolon, 1),
            '+' => (TokenKind::Plus, 1),
            '-' => (TokenKind::Minus, 1),
            '*' => (TokenKind::Star, 1),
            '/' => (TokenKind::Slash, 1),
            '!' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::BangEqual, 2),
            '!' => (TokenKind::Bang, 1),
            '=' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::EqualEqual, 2),
            '=' => (TokenKind::Equal, 1),
            '<' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::LessEqual, 2),
            '<' => (TokenKind::Less, 1),
            '>' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::GreaterEqual, 2),
            '>' => (TokenKind::Greater, 1),
            _ => {
                return Err(FrontendError {
                    message: format!("unexpected character `{}`", c),
                    span,
                })
            }
        };
        i += advance;
        col += advance;
        tokens.push(Token { kind, span });
    }
    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span { line, column: col },
    });
    Ok(tokens)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub declarations: Vec<Declaration>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Declaration {
    Let {
        name: String,
        value: Expr,
        span: Span,
    },
    Function(FunctionDecl),
    Statement(Stmt),
}
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionDecl {
    pub name: String,
    pub params: Vec<String>,
    pub body: Vec<Declaration>,
    pub span: Span,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Block(Vec<Declaration>),
    If {
        condition: Expr,
        then_branch: Vec<Declaration>,
        else_branch: Option<Vec<Declaration>>,
    },
    While {
        condition: Expr,
        body: Vec<Declaration>,
    },
    Return(Option<Expr>),
    Expr(Expr),
}
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Literal {
        value: Value,
        span: Span,
    },
    Variable {
        name: String,
        span: Span,
    },
    Assign {
        name: String,
        value: Box<Expr>,
        span: Span,
    },
    Unary {
        op: UnaryOp,
        right: Box<Expr>,
        span: Span,
    },
    Binary {
        left: Box<Expr>,
        op: BinaryOp,
        right: Box<Expr>,
        span: Span,
    },
    Call {
        callee: Box<Expr>,
        arguments: Vec<Expr>,
        span: Span,
    },
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UnaryOp {
    Neg,
    Not,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn expr_span(expression: &Expr) -> Span {
    match expression {
        Expr::Literal { span, .. }
        | Expr::Variable { span, .. }
        | Expr::Assign { span, .. }
        | Expr::Unary { span, .. }
        | Expr::Binary { span, .. }
        | Expr::Call { span, .. } => *span,
    }
}

struct Parser {
    tokens: Vec<Token>,
    current: usize,
}
impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, current: 0 }
    }
    fn parse(mut self) -> Result<Program, FrontendError> {
        let mut declarations = Vec::new();
        while !self.check(&TokenKind::Eof) {
            declarations.push(self.declaration()?);
        }
        Ok(Program { declarations })
    }
    fn declaration(&mut self) -> Result<Declaration, FrontendError> {
        if self.match_kind(&TokenKind::Let) {
            self.let_decl()
        } else if self.match_kind(&TokenKind::Fn) {
            self.fn_decl()
        } else {
            Ok(Declaration::Statement(self.statement()?))
        }
    }
    fn let_decl(&mut self) -> Result<Declaration, FrontendError> {
        let tok = self.advance().clone();
        let name = if let TokenKind::Ident(v) = tok.kind {
            v
        } else {
            return self.error(tok.span, "expected identifier after let");
        };
        self.consume(&TokenKind::Equal, "expected `=` after variable name")?;
        let value = self.expression()?;
        let span = tok.span;
        self.consume(&TokenKind::Semicolon, "expected `;` after declaration")?;
        Ok(Declaration::Let { name, value, span })
    }
    fn fn_decl(&mut self) -> Result<Declaration, FrontendError> {
        let tok = self.advance().clone();
        let name = if let TokenKind::Ident(v) = tok.kind {
            v
        } else {
            return self.error(tok.span, "expected function name");
        };
        self.consume(&TokenKind::LeftParen, "expected `(` after function name")?;
        let mut params = Vec::new();
        if !self.check(&TokenKind::RightParen) {
            loop {
                let t = self.advance().clone();
                if let TokenKind::Ident(v) = t.kind {
                    params.push(v)
                } else {
                    return self.error(t.span, "expected parameter name");
                };
                if !self.match_kind(&TokenKind::Comma) {
                    break;
                }
            }
        }
        self.consume(&TokenKind::RightParen, "expected `)` after parameters")?;
        let body = self.block()?;
        Ok(Declaration::Function(FunctionDecl {
            name,
            params,
            body,
            span: tok.span,
        }))
    }
    fn statement(&mut self) -> Result<Stmt, FrontendError> {
        if self.match_kind(&TokenKind::LeftBrace) {
            return Ok(Stmt::Block(self.block_after_open()?));
        }
        if self.match_kind(&TokenKind::If) {
            let condition = self.expression()?;
            let then_branch = self.block()?;
            let else_branch = if self.match_kind(&TokenKind::Else) {
                Some(self.block()?)
            } else {
                None
            };
            return Ok(Stmt::If {
                condition,
                then_branch,
                else_branch,
            });
        }
        if self.match_kind(&TokenKind::While) {
            let condition = self.expression()?;
            let body = self.block()?;
            return Ok(Stmt::While { condition, body });
        }
        if self.match_kind(&TokenKind::Return) {
            let value = if self.check(&TokenKind::Semicolon) {
                None
            } else {
                Some(self.expression()?)
            };
            self.consume(&TokenKind::Semicolon, "expected `;` after return")?;
            return Ok(Stmt::Return(value));
        }
        let e = self.expression()?;
        self.consume(&TokenKind::Semicolon, "expected `;` after expression")?;
        Ok(Stmt::Expr(e))
    }
    fn block(&mut self) -> Result<Vec<Declaration>, FrontendError> {
        self.consume(&TokenKind::LeftBrace, "expected `{`")?;
        self.block_after_open()
    }
    fn block_after_open(&mut self) -> Result<Vec<Declaration>, FrontendError> {
        let mut items = Vec::new();
        while !self.check(&TokenKind::RightBrace) && !self.check(&TokenKind::Eof) {
            items.push(self.declaration()?);
        }
        self.consume(&TokenKind::RightBrace, "expected `}` after block")?;
        Ok(items)
    }
    fn expression(&mut self) -> Result<Expr, FrontendError> {
        self.assignment()
    }
    fn assignment(&mut self) -> Result<Expr, FrontendError> {
        let expr = self.equality()?;
        if self.match_kind(&TokenKind::Equal) {
            let value = self.assignment()?;
            if let Expr::Variable { name, span } = expr {
                return Ok(Expr::Assign {
                    name,
                    value: Box::new(value),
                    span,
                });
            }
            return self.error(self.previous().span, "invalid assignment target");
        }
        Ok(expr)
    }
    fn equality(&mut self) -> Result<Expr, FrontendError> {
        let mut e = self.comparison()?;
        while self.match_any(&[TokenKind::EqualEqual, TokenKind::BangEqual]) {
            let op = if matches!(&self.previous().kind, &TokenKind::EqualEqual) {
                BinaryOp::Eq
            } else {
                BinaryOp::Ne
            };
            let r = self.comparison()?;
            let span = expr_span(&e);
            e = Expr::Binary {
                left: Box::new(e),
                op,
                right: Box::new(r),
                span,
            };
        }
        Ok(e)
    }
    fn comparison(&mut self) -> Result<Expr, FrontendError> {
        let mut e = self.term()?;
        loop {
            let op = match &self.peek().kind {
                TokenKind::Less => BinaryOp::Lt,
                TokenKind::LessEqual => BinaryOp::Le,
                TokenKind::Greater => BinaryOp::Gt,
                TokenKind::GreaterEqual => BinaryOp::Ge,
                _ => break,
            };
            self.advance();
            let r = self.term()?;
            let span = expr_span(&e);
            e = Expr::Binary {
                left: Box::new(e),
                op,
                right: Box::new(r),
                span,
            };
        }
        Ok(e)
    }
    fn term(&mut self) -> Result<Expr, FrontendError> {
        let mut e = self.factor()?;
        loop {
            let op = match &self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.advance();
            let r = self.factor()?;
            let span = expr_span(&e);
            e = Expr::Binary {
                left: Box::new(e),
                op,
                right: Box::new(r),
                span,
            };
        }
        Ok(e)
    }
    fn factor(&mut self) -> Result<Expr, FrontendError> {
        let mut e = self.unary()?;
        loop {
            let op = match &self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                _ => break,
            };
            self.advance();
            let r = self.unary()?;
            let span = expr_span(&e);
            e = Expr::Binary {
                left: Box::new(e),
                op,
                right: Box::new(r),
                span,
            };
        }
        Ok(e)
    }
    fn unary(&mut self) -> Result<Expr, FrontendError> {
        if self.match_kind(&TokenKind::Bang) {
            let span = self.previous().span;
            return Ok(Expr::Unary {
                op: UnaryOp::Not,
                right: Box::new(self.unary()?),
                span,
            });
        }
        if self.match_kind(&TokenKind::Minus) {
            let span = self.previous().span;
            return Ok(Expr::Unary {
                op: UnaryOp::Neg,
                right: Box::new(self.unary()?),
                span,
            });
        }
        self.call()
    }
    fn call(&mut self) -> Result<Expr, FrontendError> {
        let mut e = self.primary()?;
        while self.match_kind(&TokenKind::LeftParen) {
            let span = expr_span(&e);
            let mut args = Vec::new();
            if !self.check(&TokenKind::RightParen) {
                loop {
                    args.push(self.expression()?);
                    if !self.match_kind(&TokenKind::Comma) {
                        break;
                    }
                }
            }
            self.consume(&TokenKind::RightParen, "expected `)` after arguments")?;
            e = Expr::Call {
                callee: Box::new(e),
                arguments: args,
                span,
            };
        }
        Ok(e)
    }
    fn primary(&mut self) -> Result<Expr, FrontendError> {
        let t = self.advance().clone();
        match t.kind {
            TokenKind::Number(n) => Ok(Expr::Literal {
                value: Value::Number(n),
                span: t.span,
            }),
            TokenKind::String(s) => Ok(Expr::Literal {
                value: Value::String(s),
                span: t.span,
            }),
            TokenKind::True => Ok(Expr::Literal {
                value: Value::Bool(true),
                span: t.span,
            }),
            TokenKind::False => Ok(Expr::Literal {
                value: Value::Bool(false),
                span: t.span,
            }),
            TokenKind::Null => Ok(Expr::Literal {
                value: Value::Null,
                span: t.span,
            }),
            TokenKind::Ident(n) => Ok(Expr::Variable {
                name: n,
                span: t.span,
            }),
            TokenKind::LeftParen => {
                let e = self.expression()?;
                self.consume(&TokenKind::RightParen, "expected `)` after expression")?;
                Ok(e)
            }
            _ => self.error(t.span, "expected expression"),
        }
    }
    fn check(&self, k: &TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(k)
    }
    fn match_kind(&mut self, k: &TokenKind) -> bool {
        if self.check(k) {
            self.current += 1;
            true
        } else {
            false
        }
    }
    fn match_any(&mut self, ks: &[TokenKind]) -> bool {
        for k in ks {
            if self.check(k) {
                self.current += 1;
                return true;
            }
        }
        false
    }
    fn consume(&mut self, k: &TokenKind, msg: &str) -> Result<Token, FrontendError> {
        if self.check(k) {
            Ok(self.advance().clone())
        } else {
            self.error(self.peek().span, msg)
        }
    }
    fn advance(&mut self) -> &Token {
        if !self.check(&TokenKind::Eof) {
            self.current += 1;
        }
        self.previous()
    }
    fn previous(&self) -> &Token {
        &self.tokens[self.current.saturating_sub(1)]
    }
    fn peek(&self) -> &Token {
        &self.tokens[self.current]
    }
    fn error<T>(&self, span: Span, msg: &str) -> Result<T, FrontendError> {
        Err(FrontendError {
            message: msg.into(),
            span,
        })
    }
}

pub fn parse(source: &str) -> Result<Program, FrontendError> {
    Parser::new(lex(source)?).parse()
}

struct Builder {
    name: String,
    params: Vec<String>,
    code: Vec<Instruction>,
    scopes: Vec<HashMap<String, usize>>,
    next_slot: usize,
}
impl Builder {
    fn new(name: String, params: Vec<String>) -> Self {
        let mut b = Self {
            name,
            params: params.clone(),
            code: Vec::new(),
            scopes: vec![HashMap::new()],
            next_slot: 0,
        };
        for p in params {
            b.define(p);
        }
        b
    }
    fn define(&mut self, n: String) -> usize {
        let s = self.next_slot;
        self.next_slot += 1;
        self.scopes.last_mut().unwrap().insert(n, s);
        s
    }
    fn resolve(&self, n: &str) -> Option<usize> {
        self.scopes.iter().rev().find_map(|s| s.get(n).copied())
    }
    fn enter(&mut self) {
        self.scopes.push(HashMap::new());
    }
    fn leave(&mut self) {
        self.scopes.pop();
    }
}
struct Compiler {
    functions: Vec<Function>,
    names: HashMap<String, usize>,
}

impl Compiler {
    fn new() -> Self {
        Self {
            functions: Vec::new(),
            names: HashMap::new(),
        }
    }

    fn compile(mut self, program: Program) -> Result<Bytecode, FrontendError> {
        let mut function_declarations = Vec::new();
        for declaration in &program.declarations {
            if let Declaration::Function(function) = declaration {
                if self.names.contains_key(&function.name) {
                    return Err(FrontendError {
                        message: format!("duplicate function `{}`", function.name),
                        span: function.span,
                    });
                }
                self.names
                    .insert(function.name.clone(), self.functions.len() + 1);
                function_declarations.push(function.clone());
            }
        }

        let mut main = Builder::new("main".into(), Vec::new());
        self.compile_declarations(&mut main, &program.declarations, true)?;
        main.code.push(Instruction::Halt);
        self.functions.push(Function {
            name: main.name,
            params: main.params,
            locals: main.next_slot,
            code: main.code,
        });

        for function in function_declarations {
            let mut builder = Builder::new(function.name.clone(), function.params.clone());
            self.compile_declarations(&mut builder, &function.body, false)?;
            builder.code.push(Instruction::Const(Value::Null));
            builder.code.push(Instruction::Return);
            self.functions.push(Function {
                name: builder.name,
                params: builder.params,
                locals: builder.next_slot,
                code: builder.code,
            });
        }

        Ok(Bytecode::new(self.functions))
    }

    fn compile_declarations(
        &mut self,
        builder: &mut Builder,
        declarations: &[Declaration],
        top_level: bool,
    ) -> Result<(), FrontendError> {
        for declaration in declarations {
            match declaration {
                Declaration::Let { name, value, .. } => {
                    self.compile_expression(builder, value)?;
                    let slot = builder.define(name.clone());
                    builder.code.push(Instruction::Store(slot));
                }
                Declaration::Function(function) => {
                    if !top_level {
                        return Err(FrontendError {
                            message: "nested function declarations are not supported".into(),
                            span: function.span,
                        });
                    }
                }
                Declaration::Statement(statement) => self.compile_statement(builder, statement)?,
            }
        }
        Ok(())
    }

    fn compile_statement(
        &mut self,
        builder: &mut Builder,
        statement: &Stmt,
    ) -> Result<(), FrontendError> {
        match statement {
            Stmt::Block(declarations) => {
                builder.enter();
                self.compile_declarations(builder, declarations, false)?;
                builder.leave();
            }
            Stmt::Expr(expression) => {
                self.compile_expression(builder, expression)?;
                builder.code.push(Instruction::Pop);
            }
            Stmt::Return(expression) => {
                if let Some(expression) = expression {
                    self.compile_expression(builder, expression)?;
                } else {
                    builder.code.push(Instruction::Const(Value::Null));
                }
                builder.code.push(Instruction::Return);
            }
            Stmt::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.compile_expression(builder, condition)?;
                let jump_if_false = builder.code.len();
                builder.code.push(Instruction::JumpIfFalse(usize::MAX));
                self.compile_statement(builder, &Stmt::Block(then_branch.clone()))?;
                if let Some(else_branch) = else_branch {
                    let jump_to_end = builder.code.len();
                    builder.code.push(Instruction::Jump(usize::MAX));
                    let else_start = builder.code.len();
                    builder.code[jump_if_false] = Instruction::JumpIfFalse(else_start);
                    self.compile_statement(builder, &Stmt::Block(else_branch.clone()))?;
                    let end = builder.code.len();
                    builder.code[jump_to_end] = Instruction::Jump(end);
                } else {
                    let end = builder.code.len();
                    builder.code[jump_if_false] = Instruction::JumpIfFalse(end);
                }
            }
            Stmt::While { condition, body } => {
                let start = builder.code.len();
                self.compile_expression(builder, condition)?;
                let jump_if_false = builder.code.len();
                builder.code.push(Instruction::JumpIfFalse(usize::MAX));
                self.compile_statement(builder, &Stmt::Block(body.clone()))?;
                builder.code.push(Instruction::Jump(start));
                let end = builder.code.len();
                builder.code[jump_if_false] = Instruction::JumpIfFalse(end);
            }
        }
        Ok(())
    }

    fn compile_expression(
        &mut self,
        builder: &mut Builder,
        expression: &Expr,
    ) -> Result<(), FrontendError> {
        match expression {
            Expr::Literal { value, .. } => builder.code.push(Instruction::Const(value.clone())),
            Expr::Variable { name, span } => {
                let slot = builder.resolve(name).ok_or_else(|| FrontendError {
                    message: format!("undefined variable `{}`", name),
                    span: *span,
                })?;
                builder.code.push(Instruction::Load(slot));
            }
            Expr::Assign { name, value, span } => {
                self.compile_expression(builder, value)?;
                let slot = builder.resolve(name).ok_or_else(|| FrontendError {
                    message: format!("undefined variable `{}`", name),
                    span: *span,
                })?;
                builder.code.push(Instruction::Store(slot));
                builder.code.push(Instruction::Load(slot));
            }
            Expr::Unary { op, right, .. } => {
                self.compile_expression(builder, right)?;
                builder.code.push(match op {
                    UnaryOp::Neg => Instruction::Neg,
                    UnaryOp::Not => Instruction::Not,
                });
            }
            Expr::Binary {
                left, op, right, ..
            } => {
                self.compile_expression(builder, left)?;
                self.compile_expression(builder, right)?;
                builder.code.push(match op {
                    BinaryOp::Add => Instruction::Add,
                    BinaryOp::Sub => Instruction::Sub,
                    BinaryOp::Mul => Instruction::Mul,
                    BinaryOp::Div => Instruction::Div,
                    BinaryOp::Eq => Instruction::Eq,
                    BinaryOp::Ne => Instruction::Ne,
                    BinaryOp::Lt => Instruction::Lt,
                    BinaryOp::Le => Instruction::Le,
                    BinaryOp::Gt => Instruction::Gt,
                    BinaryOp::Ge => Instruction::Ge,
                });
            }
            Expr::Call {
                callee,
                arguments,
                span,
            } => {
                let name = if let Expr::Variable { name, .. } = callee.as_ref() {
                    name.clone()
                } else {
                    return Err(FrontendError {
                        message: "only named functions are callable".into(),
                        span: *span,
                    });
                };
                for argument in arguments {
                    self.compile_expression(builder, argument)?;
                }
                match name.as_str() {
                    "print" => builder.code.push(Instruction::Print(arguments.len())),
                    "emit" => builder.code.push(Instruction::Emit(arguments.len())),
                    "clock" => {
                        if !arguments.is_empty() {
                            return Err(FrontendError {
                                message: "clock expects no arguments".into(),
                                span: *span,
                            });
                        }
                        builder.code.push(Instruction::Const(Value::Number(0)));
                    }
                    "clear" | "cube" | "rotate" | "color" => {
                        builder
                            .code
                            .push(Instruction::Render(name, arguments.len()));
                    }
                    _ => {
                        if !self.names.contains_key(&name) {
                            return Err(FrontendError {
                                message: format!("undefined function `{}`", name),
                                span: *span,
                            });
                        }
                        builder.code.push(Instruction::Call(name, arguments.len()));
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn compile(source: &str) -> Result<Bytecode, FrontendError> {
    let p = parse(source)?;
    Compiler::new().compile(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_and_compile() {
        let b=compile("fn fib(n) { if n <= 1 { return n; } return fib(n-1)+fib(n-2); } let x=fib(6); print(x);").unwrap();
        assert!(b.functions.len() >= 2);
    }
    #[test]
    fn locations() {
        let e = parse("let x = ;").unwrap_err();
        assert_eq!(e.span.line, 1);
    }

    #[test]
    fn undefined_variable_reports_its_source_location() {
        let error = compile("let x = 1;\nprint(missing);\n").unwrap_err();
        assert_eq!(error.message, "undefined variable `missing`");
        assert_eq!(error.span, Span { line: 2, column: 7 });
    }

    #[test]
    fn block_bindings_do_not_escape_their_scope() {
        let error = compile("if true { let hidden = 7; }\nprint(hidden);\n").unwrap_err();
        assert_eq!(error.message, "undefined variable `hidden`");
        assert_eq!(error.span, Span { line: 2, column: 7 });
    }

    #[test]
    fn recursive_calls_compile_and_unknown_calls_are_rejected() {
        let recursive = compile(
            "fn count(n) { if n <= 0 { return 0; } return count(n - 1); }\nprint(count(3));",
        )
        .unwrap();
        assert_eq!(recursive.functions.len(), 2);
        let mut vm = qian_vm::Vm::default();
        vm.run(&recursive).unwrap();
        assert_eq!(vm.output, vec!["0"]);

        let error = compile("missing();\n").unwrap_err();
        assert_eq!(error.message, "undefined function `missing`");
        assert_eq!(error.span, Span { line: 1, column: 1 });
    }

    #[test]
    fn while_loops_and_shadowed_bindings_execute_in_the_expected_scope() {
        let bytecode = compile(
            "let i = 0;\nwhile i < 3 { i = i + 1; }\nlet value = 10;\n{ let value = 20; print(value); }\nprint(i, value);",
        )
        .unwrap();
        let mut vm = qian_vm::Vm::default();
        vm.run(&bytecode).unwrap();
        assert_eq!(vm.output, vec!["20", "3 10"]);
    }
}
