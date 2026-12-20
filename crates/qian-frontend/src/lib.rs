#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap as HashMap, BTreeSet as HashSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use qian_vm::{Builtin, Bytecode, Function, Instruction, Value, ValueType};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugInfo {
    /// Metadata in the same order as the bytecode's functions.
    pub functions: Vec<FunctionDebugInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FunctionDebugInfo {
    /// One-based source positions indexed by instruction. `None` marks generated instructions.
    pub spans: Vec<Option<Span>>,
    /// Names indexed by local slot, including parameters and shadowed bindings.
    pub locals: Vec<String>,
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
#[cfg(feature = "std")]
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
    For,
    In,
    Break,
    Continue,
    Return,
    True,
    False,
    Null,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusEqual,
    MinusEqual,
    StarEqual,
    SlashEqual,
    PercentEqual,
    AmpAmp,
    PipePipe,
    Bang,
    Equal,
    EqualEqual,
    BangEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    DotDot,
    DotDotEqual,
    LeftParen,
    RightParen,
    LeftBrace,
    RightBrace,
    LeftBracket,
    RightBracket,
    Comma,
    Colon,
    Dot,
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
            if c == '0' && i + 1 < chars.len() && (chars[i + 1] == 'x' || chars[i + 1] == 'X') {
                i += 2;
                col += 2;
                let start = i;
                while i < chars.len() && chars[i].is_ascii_hexdigit() {
                    i += 1;
                    col += 1;
                }
                if i == start {
                    return Err(FrontendError {
                        message: "invalid integer".into(),
                        span,
                    });
                }
                let text: String = chars[start..i].iter().collect();
                let n = i64::from_str_radix(&text, 16).map_err(|_| FrontendError {
                    message: "invalid integer".into(),
                    span,
                })?;
                tokens.push(Token {
                    kind: TokenKind::Number(n),
                    span,
                });
                continue;
            }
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
                "for" => TokenKind::For,
                "in" => TokenKind::In,
                "break" => TokenKind::Break,
                "continue" => TokenKind::Continue,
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
            '[' => (TokenKind::LeftBracket, 1),
            ']' => (TokenKind::RightBracket, 1),
            ',' => (TokenKind::Comma, 1),
            ':' => (TokenKind::Colon, 1),
            '.' if i + 2 < chars.len() && chars[i + 1] == '.' && chars[i + 2] == '=' => {
                (TokenKind::DotDotEqual, 3)
            }
            '.' if i + 1 < chars.len() && chars[i + 1] == '.' => (TokenKind::DotDot, 2),
            '.' => (TokenKind::Dot, 1),
            ';' => (TokenKind::Semicolon, 1),
            '+' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::PlusEqual, 2),
            '+' => (TokenKind::Plus, 1),
            '-' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::MinusEqual, 2),
            '-' => (TokenKind::Minus, 1),
            '*' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::StarEqual, 2),
            '*' => (TokenKind::Star, 1),
            '/' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::SlashEqual, 2),
            '/' => (TokenKind::Slash, 1),
            '%' if i + 1 < chars.len() && chars[i + 1] == '=' => (TokenKind::PercentEqual, 2),
            '%' => (TokenKind::Percent, 1),
            '&' if i + 1 < chars.len() && chars[i + 1] == '&' => (TokenKind::AmpAmp, 2),
            '|' if i + 1 < chars.len() && chars[i + 1] == '|' => (TokenKind::PipePipe, 2),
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
        annotation: Option<ValueType>,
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
    pub param_types: Vec<Option<ValueType>>,
    pub result_type: Option<ValueType>,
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
    ForRange {
        name: String,
        start: Expr,
        end: Expr,
        inclusive: bool,
        body: Vec<Declaration>,
        span: Span,
    },
    ForEach {
        name: String,
        iterable: Expr,
        body: Vec<Declaration>,
        span: Span,
    },
    Break {
        span: Span,
    },
    Continue {
        span: Span,
    },
    Return {
        expression: Option<Expr>,
        span: Span,
    },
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
    IndexAssign {
        name: String,
        index: Box<Expr>,
        value: Box<Expr>,
        property: bool,
        span: Span,
    },
    Unary {
        op: UnaryOp,
        right: Box<Expr>,
        span: Span,
    },
    Logical {
        left: Box<Expr>,
        op: LogicalOp,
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
    Array {
        items: Vec<Expr>,
        span: Span,
    },
    Object {
        fields: Vec<(String, Expr)>,
        span: Span,
    },
    Index {
        value: Box<Expr>,
        index: Box<Expr>,
        property: bool,
        span: Span,
    },
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UnaryOp {
    Neg,
    Not,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LogicalOp {
    And,
    Or,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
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
        | Expr::IndexAssign { span, .. }
        | Expr::Unary { span, .. }
        | Expr::Logical { span, .. }
        | Expr::Binary { span, .. }
        | Expr::Call { span, .. }
        | Expr::Array { span, .. }
        | Expr::Object { span, .. }
        | Expr::Index { span, .. } => *span,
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
        let annotation = self.type_annotation()?;
        self.consume(&TokenKind::Equal, "expected `=` after variable name")?;
        let value = self.expression()?;
        let span = tok.span;
        self.consume(&TokenKind::Semicolon, "expected `;` after declaration")?;
        Ok(Declaration::Let {
            name,
            annotation,
            value,
            span,
        })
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
        let mut param_types = Vec::new();
        let mut seen = HashSet::new();
        if !self.check(&TokenKind::RightParen) {
            loop {
                let t = self.advance().clone();
                if let TokenKind::Ident(v) = t.kind {
                    if !seen.insert(v.clone()) {
                        return self.error(t.span, &format!("duplicate parameter `{v}`"));
                    }
                    params.push(v);
                    param_types.push(self.type_annotation()?);
                } else {
                    return self.error(t.span, "expected parameter name");
                };
                if !self.match_kind(&TokenKind::Comma) {
                    break;
                }
            }
        }
        self.consume(&TokenKind::RightParen, "expected `)` after parameters")?;
        let result_type = self.type_annotation()?;
        let body = self.block()?;
        Ok(Declaration::Function(FunctionDecl {
            name,
            params,
            param_types,
            result_type,
            body,
            span: tok.span,
        }))
    }

    fn type_annotation(&mut self) -> Result<Option<ValueType>, FrontendError> {
        if !self.match_kind(&TokenKind::Colon) {
            return Ok(None);
        }
        let token = self.advance().clone();
        let kind = match token.kind {
            TokenKind::Null => ValueType::Null,
            TokenKind::Ident(name) => match name.as_str() {
                "bool" => ValueType::Bool,
                "number" => ValueType::Number,
                "string" => ValueType::String,
                "array" => ValueType::Array,
                "object" => ValueType::Object,
                _ => return self.error(token.span, &format!("unknown type `{name}`")),
            },
            _ => return self.error(token.span, "expected a type name"),
        };
        Ok(Some(kind))
    }
    fn statement(&mut self) -> Result<Stmt, FrontendError> {
        if self.match_kind(&TokenKind::LeftBrace) {
            return Ok(Stmt::Block(self.block_after_open()?));
        }
        if self.match_kind(&TokenKind::If) {
            let condition = self.expression()?;
            let then_branch = self.block()?;
            let else_branch = if self.match_kind(&TokenKind::Else) {
                if self.check(&TokenKind::If) {
                    Some(vec![Declaration::Statement(self.statement()?)])
                } else {
                    Some(self.block()?)
                }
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
        if self.match_kind(&TokenKind::For) {
            let tok = self.advance().clone();
            let TokenKind::Ident(name) = tok.kind else {
                return self.error(tok.span, "expected loop variable after `for`");
            };
            self.consume(&TokenKind::In, "expected `in` after loop variable")?;
            let first = self.expression()?;
            if self.match_kind(&TokenKind::DotDot) {
                let end = self.expression()?;
                let body = self.block()?;
                return Ok(Stmt::ForRange {
                    name,
                    start: first,
                    end,
                    inclusive: false,
                    body,
                    span: tok.span,
                });
            }
            if self.match_kind(&TokenKind::DotDotEqual) {
                let end = self.expression()?;
                let body = self.block()?;
                return Ok(Stmt::ForRange {
                    name,
                    start: first,
                    end,
                    inclusive: true,
                    body,
                    span: tok.span,
                });
            }
            let body = self.block()?;
            return Ok(Stmt::ForEach {
                name,
                iterable: first,
                body,
                span: tok.span,
            });
        }
        if self.match_kind(&TokenKind::Break) {
            let span = self.previous().span;
            self.consume(&TokenKind::Semicolon, "expected `;` after `break`")?;
            return Ok(Stmt::Break { span });
        }
        if self.match_kind(&TokenKind::Continue) {
            let span = self.previous().span;
            self.consume(&TokenKind::Semicolon, "expected `;` after `continue`")?;
            return Ok(Stmt::Continue { span });
        }
        if self.match_kind(&TokenKind::Return) {
            let span = self.previous().span;
            let value = if self.check(&TokenKind::Semicolon) {
                None
            } else {
                Some(self.expression()?)
            };
            self.consume(&TokenKind::Semicolon, "expected `;` after return")?;
            return Ok(Stmt::Return {
                expression: value,
                span,
            });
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
        let expr = self.logical_or()?;
        let compound = match &self.peek().kind {
            TokenKind::Equal => Some(None),
            TokenKind::PlusEqual => Some(Some(BinaryOp::Add)),
            TokenKind::MinusEqual => Some(Some(BinaryOp::Sub)),
            TokenKind::StarEqual => Some(Some(BinaryOp::Mul)),
            TokenKind::SlashEqual => Some(Some(BinaryOp::Div)),
            TokenKind::PercentEqual => Some(Some(BinaryOp::Mod)),
            _ => None,
        };
        if let Some(op) = compound {
            self.advance();
            let target_span = expr_span(&expr);
            let value = self.assignment()?;
            match expr {
                Expr::Variable { name, span } => {
                    let rhs = match op {
                        None => value,
                        Some(binary) => Expr::Binary {
                            left: Box::new(Expr::Variable {
                                name: name.clone(),
                                span,
                            }),
                            op: binary,
                            right: Box::new(value),
                            span,
                        },
                    };
                    return Ok(Expr::Assign {
                        name,
                        value: Box::new(rhs),
                        span,
                    });
                }
                Expr::Index {
                    value: receiver,
                    index,
                    property,
                    span,
                } => {
                    if let Expr::Variable { name, .. } = *receiver {
                        let rhs = match op {
                            None => value,
                            Some(binary) if property => Expr::Binary {
                                left: Box::new(Expr::Index {
                                    value: Box::new(Expr::Variable {
                                        name: name.clone(),
                                        span,
                                    }),
                                    index: index.clone(),
                                    property: true,
                                    span,
                                }),
                                op: binary,
                                right: Box::new(value),
                                span,
                            },
                            Some(_) => {
                                return self.error(
                                    target_span,
                                    "compound assignment is not supported on computed index",
                                );
                            }
                        };
                        return Ok(Expr::IndexAssign {
                            name,
                            index,
                            value: Box::new(rhs),
                            property,
                            span,
                        });
                    }
                    return self.error(target_span, "invalid assignment target");
                }
                _ => return self.error(target_span, "invalid assignment target"),
            }
        }
        Ok(expr)
    }
    fn logical_or(&mut self) -> Result<Expr, FrontendError> {
        let mut e = self.logical_and()?;
        while self.match_kind(&TokenKind::PipePipe) {
            let r = self.logical_and()?;
            let span = expr_span(&e);
            e = Expr::Logical {
                left: Box::new(e),
                op: LogicalOp::Or,
                right: Box::new(r),
                span,
            };
        }
        Ok(e)
    }
    fn logical_and(&mut self) -> Result<Expr, FrontendError> {
        let mut e = self.equality()?;
        while self.match_kind(&TokenKind::AmpAmp) {
            let r = self.equality()?;
            let span = expr_span(&e);
            e = Expr::Logical {
                left: Box::new(e),
                op: LogicalOp::And,
                right: Box::new(r),
                span,
            };
        }
        Ok(e)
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
                TokenKind::Percent => BinaryOp::Mod,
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
        loop {
            let span = expr_span(&e);
            if self.match_kind(&TokenKind::LeftParen) {
                let arguments = self.expressions_until(&TokenKind::RightParen)?;
                self.consume(&TokenKind::RightParen, "expected `)` after arguments")?;
                e = Expr::Call {
                    callee: Box::new(e),
                    arguments,
                    span,
                };
            } else if self.match_kind(&TokenKind::LeftBracket) {
                let index = self.expression()?;
                self.consume(&TokenKind::RightBracket, "expected `]` after index")?;
                e = Expr::Index {
                    value: Box::new(e),
                    index: Box::new(index),
                    property: false,
                    span,
                };
            } else if self.match_kind(&TokenKind::Dot) {
                let token = self.advance().clone();
                let TokenKind::Ident(name) = token.kind else {
                    return self.error(token.span, "expected property name");
                };
                e = Expr::Index {
                    value: Box::new(e),
                    index: Box::new(Expr::Literal {
                        value: Value::String(name),
                        span: token.span,
                    }),
                    property: true,
                    span,
                };
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn expressions_until(&mut self, end: &TokenKind) -> Result<Vec<Expr>, FrontendError> {
        let mut items = Vec::new();
        while !self.check(end) {
            items.push(self.expression()?);
            if !self.match_kind(&TokenKind::Comma) {
                break;
            }
        }
        Ok(items)
    }

    fn object(&mut self, span: Span) -> Result<Expr, FrontendError> {
        let mut fields = Vec::new();
        let mut seen = HashSet::new();
        while !self.check(&TokenKind::RightBrace) {
            let token = self.advance().clone();
            let key = match token.kind {
                TokenKind::Ident(name) | TokenKind::String(name) => name,
                _ => return self.error(token.span, "expected an object key"),
            };
            if !seen.insert(key.clone()) {
                return self.error(token.span, &format!("duplicate object key `{key}`"));
            }
            self.consume(&TokenKind::Colon, "expected `:` after object key")?;
            fields.push((key, self.expression()?));
            if !self.match_kind(&TokenKind::Comma) {
                break;
            }
        }
        self.consume(&TokenKind::RightBrace, "expected `}` after object fields")?;
        Ok(Expr::Object { fields, span })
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
            TokenKind::LeftBracket => {
                let items = self.expressions_until(&TokenKind::RightBracket)?;
                self.consume(&TokenKind::RightBracket, "expected `]` after array items")?;
                Ok(Expr::Array {
                    items,
                    span: t.span,
                })
            }
            TokenKind::LeftBrace => self.object(t.span),
            TokenKind::LeftParen => {
                let e = self.expression()?;
                self.consume(&TokenKind::RightParen, "expected `)` after expression")?;
                Ok(e)
            }
            _ => self.error(t.span, "expected expression"),
        }
    }
    fn check(&self, k: &TokenKind) -> bool {
        core::mem::discriminant(&self.peek().kind) == core::mem::discriminant(k)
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
        let current = self.current;
        if !self.check(&TokenKind::Eof) {
            self.current += 1;
        }
        &self.tokens[current]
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

struct LoopContext {
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

struct Builder<const DEBUG: bool> {
    name: String,
    params: Vec<String>,
    code: Vec<Instruction>,
    scopes: Vec<HashMap<String, Binding>>,
    loops: Vec<LoopContext>,
    next_slot: usize,
    result_type: Option<ValueType>,
    debug: FunctionDebugInfo,
}

#[derive(Clone, Copy)]
struct Binding {
    slot: usize,
    annotation: Option<ValueType>,
}

impl<const DEBUG: bool> Builder<DEBUG> {
    fn new(name: String, params: Vec<String>, result_type: Option<ValueType>) -> Self {
        Self {
            name,
            params,
            code: Vec::new(),
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            next_slot: 0,
            result_type,
            debug: FunctionDebugInfo::default(),
        }
    }

    fn emit(&mut self, instruction: Instruction, span: Option<Span>) {
        self.code.push(instruction);
        if DEBUG {
            self.debug.spans.push(span);
        }
    }

    fn alloc_temp(&mut self, label: &str) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        if DEBUG {
            self.debug.locals.push(format!("${label}"));
        }
        slot
    }

    fn push_loop(&mut self) {
        self.loops.push(LoopContext {
            breaks: Vec::new(),
            continues: Vec::new(),
        });
    }

    fn pop_loop(&mut self, continue_target: usize, break_target: usize) {
        let context = self.loops.pop().expect("balanced loop stack");
        for patch in context.continues {
            self.code[patch] = Instruction::Jump(continue_target);
        }
        for patch in context.breaks {
            self.code[patch] = Instruction::Jump(break_target);
        }
    }

    fn define(&mut self, name: String, annotation: Option<ValueType>) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        if DEBUG {
            self.debug.locals.push(name.clone());
        }
        self.scopes
            .last_mut()
            .unwrap()
            .insert(name, Binding { slot, annotation });
        slot
    }
    fn resolve(&self, n: &str) -> Option<Binding> {
        self.scopes.iter().rev().find_map(|s| s.get(n).copied())
    }
    fn enter(&mut self) {
        self.scopes.push(HashMap::new());
    }
    fn leave(&mut self) {
        self.scopes.pop();
    }

    fn enforce_type(
        &mut self,
        actual: Option<ValueType>,
        expected: Option<ValueType>,
        span: Span,
    ) -> Result<(), FrontendError> {
        if let Some(expected) = expected {
            require_type(actual, &[expected], span)?;
            if actual.is_none() {
                self.emit(Instruction::CheckType(expected), Some(span));
            }
        }
        Ok(())
    }
}

struct Signature {
    params: Vec<Option<ValueType>>,
    result: Option<ValueType>,
}

struct Compiler<const DEBUG: bool> {
    functions: Vec<Function>,
    names: HashMap<String, Signature>,
    debug: DebugInfo,
}

impl<const DEBUG: bool> Compiler<DEBUG> {
    fn new() -> Self {
        Self {
            functions: Vec::new(),
            names: HashMap::new(),
            debug: DebugInfo::default(),
        }
    }

    fn compile(mut self, program: Program) -> Result<(Bytecode, DebugInfo), FrontendError> {
        let mut function_declarations = Vec::new();
        for declaration in &program.declarations {
            if let Declaration::Function(function) = declaration {
                if self.names.contains_key(&function.name) {
                    return Err(FrontendError {
                        message: format!("duplicate function `{}`", function.name),
                        span: function.span,
                    });
                }
                self.names.insert(
                    function.name.clone(),
                    Signature {
                        params: function.param_types.clone(),
                        result: function.result_type,
                    },
                );
                function_declarations.push(function);
            }
        }

        let entry_name = if self.names.contains_key("main") {
            "<entry>"
        } else {
            "main"
        };
        let mut main = Builder::new(entry_name.into(), Vec::new(), None);
        self.compile_declarations(&mut main, &program.declarations, true)?;
        main.emit(Instruction::Halt, None);
        self.finish_function(main);

        for function in function_declarations {
            let mut builder = Builder::new(
                function.name.clone(),
                function.params.clone(),
                function.result_type,
            );
            for (parameter, &annotation) in function.params.iter().zip(&function.param_types) {
                let slot = builder.define(parameter.clone(), annotation);
                if let Some(expected) = annotation {
                    builder.emit(Instruction::Load(slot), None);
                    builder.emit(Instruction::CheckType(expected), None);
                    builder.emit(Instruction::Pop, None);
                }
            }
            self.compile_declarations(&mut builder, &function.body, false)?;
            builder.emit(Instruction::Const(Value::Null), None);
            if let Some(expected) = function.result_type {
                builder.emit(Instruction::CheckType(expected), None);
            }
            builder.emit(Instruction::Return, None);
            self.finish_function(builder);
        }

        Ok((Bytecode::new(self.functions), self.debug))
    }

    fn finish_function(&mut self, builder: Builder<DEBUG>) {
        self.functions.push(Function {
            name: builder.name,
            params: builder.params,
            locals: builder.next_slot,
            code: builder.code,
        });
        if DEBUG {
            self.debug.functions.push(builder.debug);
        }
    }

    fn compile_declarations(
        &self,
        builder: &mut Builder<DEBUG>,
        declarations: &[Declaration],
        top_level: bool,
    ) -> Result<(), FrontendError> {
        for declaration in declarations {
            match declaration {
                Declaration::Let {
                    name,
                    value,
                    span,
                    annotation,
                } => {
                    if builder.scopes.last().unwrap().contains_key(name) {
                        return Err(FrontendError {
                            message: format!("duplicate variable `{name}`"),
                            span: *span,
                        });
                    }
                    let actual = self.compile_expression(builder, value)?;
                    builder.enforce_type(actual, *annotation, expr_span(value))?;
                    let slot = builder.define(name.clone(), *annotation);
                    builder.emit(Instruction::Store(slot), Some(*span));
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
        &self,
        builder: &mut Builder<DEBUG>,
        statement: &Stmt,
    ) -> Result<(), FrontendError> {
        match statement {
            Stmt::Block(declarations) => {
                self.compile_block(builder, declarations)?;
            }
            Stmt::Expr(expression) => {
                self.compile_expression(builder, expression)?;
                builder.emit(Instruction::Pop, Some(expr_span(expression)));
            }
            Stmt::Return { expression, span } => {
                let (actual, value_span) = if let Some(expression) = expression {
                    (
                        self.compile_expression(builder, expression)?,
                        expr_span(expression),
                    )
                } else {
                    builder.emit(Instruction::Const(Value::Null), Some(*span));
                    (Some(ValueType::Null), *span)
                };
                builder.enforce_type(actual, builder.result_type, value_span)?;
                builder.emit(Instruction::Return, Some(*span));
            }
            Stmt::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.compile_expression(builder, condition)?;
                let jump_if_false = builder.code.len();
                builder.emit(
                    Instruction::JumpIfFalse(usize::MAX),
                    Some(expr_span(condition)),
                );
                self.compile_block(builder, then_branch)?;
                if let Some(else_branch) = else_branch {
                    let jump_to_end = builder.code.len();
                    builder.emit(Instruction::Jump(usize::MAX), None);
                    let else_start = builder.code.len();
                    builder.code[jump_if_false] = Instruction::JumpIfFalse(else_start);
                    self.compile_block(builder, else_branch)?;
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
                builder.emit(
                    Instruction::JumpIfFalse(usize::MAX),
                    Some(expr_span(condition)),
                );
                builder.push_loop();
                self.compile_block(builder, body)?;
                builder.emit(Instruction::Jump(start), None);
                let end = builder.code.len();
                builder.code[jump_if_false] = Instruction::JumpIfFalse(end);
                builder.pop_loop(start, end);
            }
            Stmt::ForRange {
                name,
                start,
                end,
                inclusive,
                body,
                span,
            } => {
                builder.enter();
                let start_kind = self.compile_expression(builder, start)?;
                require_type(start_kind, &[ValueType::Number], expr_span(start))?;
                let var_slot = builder.define(name.clone(), Some(ValueType::Number));
                builder.emit(Instruction::Store(var_slot), Some(*span));

                let end_kind = self.compile_expression(builder, end)?;
                require_type(end_kind, &[ValueType::Number], expr_span(end))?;
                let end_slot = builder.alloc_temp("for_end");
                builder.emit(Instruction::Store(end_slot), None);

                let cond_start = builder.code.len();
                builder.emit(Instruction::Load(var_slot), Some(*span));
                builder.emit(Instruction::Load(end_slot), None);
                builder.emit(
                    if *inclusive {
                        Instruction::Le
                    } else {
                        Instruction::Lt
                    },
                    Some(*span),
                );
                let jump_if_false = builder.code.len();
                builder.emit(Instruction::JumpIfFalse(usize::MAX), Some(*span));

                builder.push_loop();
                self.compile_block(builder, body)?;
                let step_start = builder.code.len();
                builder.emit(Instruction::Load(var_slot), None);
                builder.emit(Instruction::Const(Value::Number(1)), None);
                builder.emit(Instruction::Add, None);
                builder.emit(Instruction::Store(var_slot), None);
                builder.emit(Instruction::Jump(cond_start), None);
                let loop_end = builder.code.len();
                builder.code[jump_if_false] = Instruction::JumpIfFalse(loop_end);
                builder.pop_loop(step_start, loop_end);
                builder.leave();
            }
            Stmt::ForEach {
                name,
                iterable,
                body,
                span,
            } => {
                builder.enter();
                let iter_kind = self.compile_expression(builder, iterable)?;
                builder.enforce_type(iter_kind, Some(ValueType::Array), expr_span(iterable))?;
                let arr_slot = builder.alloc_temp("for_arr");
                builder.emit(Instruction::Store(arr_slot), None);

                builder.emit(Instruction::Load(arr_slot), None);
                builder.emit(Instruction::Builtin(Builtin::Len), None);
                let len_slot = builder.alloc_temp("for_len");
                builder.emit(Instruction::Store(len_slot), None);

                builder.emit(Instruction::Const(Value::Number(0)), None);
                let idx_slot = builder.alloc_temp("for_idx");
                builder.emit(Instruction::Store(idx_slot), None);

                let var_slot = builder.define(name.clone(), None);

                let cond_start = builder.code.len();
                builder.emit(Instruction::Load(idx_slot), Some(*span));
                builder.emit(Instruction::Load(len_slot), None);
                builder.emit(Instruction::Lt, Some(*span));
                let jump_if_false = builder.code.len();
                builder.emit(Instruction::JumpIfFalse(usize::MAX), Some(*span));

                builder.emit(Instruction::Load(arr_slot), None);
                builder.emit(Instruction::Load(idx_slot), None);
                builder.emit(Instruction::Index, Some(*span));
                builder.emit(Instruction::Store(var_slot), Some(*span));

                builder.push_loop();
                self.compile_block(builder, body)?;
                let step_start = builder.code.len();
                builder.emit(Instruction::Load(idx_slot), None);
                builder.emit(Instruction::Const(Value::Number(1)), None);
                builder.emit(Instruction::Add, None);
                builder.emit(Instruction::Store(idx_slot), None);
                builder.emit(Instruction::Jump(cond_start), None);
                let loop_end = builder.code.len();
                builder.code[jump_if_false] = Instruction::JumpIfFalse(loop_end);
                builder.pop_loop(step_start, loop_end);
                builder.leave();
            }
            Stmt::Break { span } => {
                let Some(current) = builder.loops.last_mut() else {
                    return Err(FrontendError {
                        message: "`break` outside of loop".into(),
                        span: *span,
                    });
                };
                let patch = builder.code.len();
                current.breaks.push(patch);
                builder.emit(Instruction::Jump(usize::MAX), Some(*span));
            }
            Stmt::Continue { span } => {
                let Some(current) = builder.loops.last_mut() else {
                    return Err(FrontendError {
                        message: "`continue` outside of loop".into(),
                        span: *span,
                    });
                };
                let patch = builder.code.len();
                current.continues.push(patch);
                builder.emit(Instruction::Jump(usize::MAX), Some(*span));
            }
        }
        Ok(())
    }

    fn compile_block(
        &self,
        builder: &mut Builder<DEBUG>,
        declarations: &[Declaration],
    ) -> Result<(), FrontendError> {
        builder.enter();
        self.compile_declarations(builder, declarations, false)?;
        builder.leave();
        Ok(())
    }

    fn compile_expression(
        &self,
        builder: &mut Builder<DEBUG>,
        expression: &Expr,
    ) -> Result<Option<ValueType>, FrontendError> {
        use ValueType::*;
        let kind = match expression {
            Expr::Literal { value, span } => {
                builder.emit(Instruction::Const(value.clone()), Some(*span));
                Some(value.kind())
            }
            Expr::Variable { name, span } => {
                let binding = builder.resolve(name).ok_or_else(|| FrontendError {
                    message: format!("undefined variable `{}`", name),
                    span: *span,
                })?;
                builder.emit(Instruction::Load(binding.slot), Some(*span));
                binding.annotation
            }
            Expr::Assign { name, value, span } => {
                let binding = builder.resolve(name).ok_or_else(|| FrontendError {
                    message: format!("undefined variable `{}`", name),
                    span: *span,
                })?;
                let kind = self.compile_expression(builder, value)?;
                builder.enforce_type(kind, binding.annotation, expr_span(value))?;
                builder.emit(Instruction::Store(binding.slot), Some(*span));
                builder.emit(Instruction::Load(binding.slot), Some(*span));
                binding.annotation.or(kind)
            }
            Expr::IndexAssign {
                name,
                index,
                value,
                property,
                span,
            } => {
                let binding = builder.resolve(name).ok_or_else(|| FrontendError {
                    message: format!("undefined variable `{}`", name),
                    span: *span,
                })?;
                require_type(binding.annotation, &[Array, Object], *span)?;
                builder.emit(Instruction::Load(binding.slot), Some(*span));
                let key_kind = self.compile_expression(builder, index)?;
                let use_object =
                    *property || binding.annotation == Some(Object) || key_kind == Some(String);
                if use_object {
                    require_type(binding.annotation, &[Object], *span)?;
                    require_type(key_kind, &[String], expr_span(index))?;
                } else {
                    require_type(binding.annotation, &[Array], *span)?;
                    require_type(key_kind, &[Number], expr_span(index))?;
                }
                let val_kind = self.compile_expression(builder, value)?;
                let val_temp = builder.alloc_temp("assign_val");
                builder.emit(Instruction::Store(val_temp), None);
                builder.emit(Instruction::Load(val_temp), None);
                builder.emit(
                    Instruction::Builtin(if use_object {
                        Builtin::Set
                    } else {
                        Builtin::SetAt
                    }),
                    Some(*span),
                );
                builder.emit(Instruction::Store(binding.slot), Some(*span));
                builder.emit(Instruction::Load(val_temp), Some(*span));
                val_kind
            }
            Expr::Unary { op, right, span } => {
                let kind = self.compile_expression(builder, right)?;
                let (instruction, result) = match op {
                    UnaryOp::Neg => {
                        require_type(kind, &[Number], expr_span(right))?;
                        (Instruction::Neg, Number)
                    }
                    UnaryOp::Not => (Instruction::Not, Bool),
                };
                builder.emit(instruction, Some(*span));
                Some(result)
            }
            Expr::Logical {
                left,
                op,
                right,
                span,
            } => {
                self.compile_expression(builder, left)?;
                match op {
                    LogicalOp::And => {
                        let jump_false_1 = builder.code.len();
                        builder.emit(Instruction::JumpIfFalse(usize::MAX), Some(*span));
                        self.compile_expression(builder, right)?;
                        let jump_false_2 = builder.code.len();
                        builder.emit(Instruction::JumpIfFalse(usize::MAX), Some(*span));
                        builder.emit(Instruction::Const(Value::Bool(true)), Some(*span));
                        let jump_end = builder.code.len();
                        builder.emit(Instruction::Jump(usize::MAX), None);
                        let false_label = builder.code.len();
                        builder.emit(Instruction::Const(Value::Bool(false)), Some(*span));
                        let end = builder.code.len();
                        builder.code[jump_false_1] = Instruction::JumpIfFalse(false_label);
                        builder.code[jump_false_2] = Instruction::JumpIfFalse(false_label);
                        builder.code[jump_end] = Instruction::Jump(end);
                    }
                    LogicalOp::Or => {
                        let jump_right = builder.code.len();
                        builder.emit(Instruction::JumpIfFalse(usize::MAX), Some(*span));
                        builder.emit(Instruction::Const(Value::Bool(true)), Some(*span));
                        let jump_end_1 = builder.code.len();
                        builder.emit(Instruction::Jump(usize::MAX), None);
                        let right_label = builder.code.len();
                        self.compile_expression(builder, right)?;
                        let jump_false = builder.code.len();
                        builder.emit(Instruction::JumpIfFalse(usize::MAX), Some(*span));
                        builder.emit(Instruction::Const(Value::Bool(true)), Some(*span));
                        let jump_end_2 = builder.code.len();
                        builder.emit(Instruction::Jump(usize::MAX), None);
                        let false_label = builder.code.len();
                        builder.emit(Instruction::Const(Value::Bool(false)), Some(*span));
                        let end = builder.code.len();
                        builder.code[jump_right] = Instruction::JumpIfFalse(right_label);
                        builder.code[jump_false] = Instruction::JumpIfFalse(false_label);
                        builder.code[jump_end_1] = Instruction::Jump(end);
                        builder.code[jump_end_2] = Instruction::Jump(end);
                    }
                }
                Some(Bool)
            }
            Expr::Binary {
                left,
                op,
                right,
                span,
            } => {
                let left_kind = self.compile_expression(builder, left)?;
                let right_kind = self.compile_expression(builder, right)?;
                if !matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
                    require_type(left_kind, &[Number], expr_span(left))?;
                    require_type(right_kind, &[Number], expr_span(right))?;
                }
                if *op == BinaryOp::Mod {
                    // Lower `a % b` into `a - (a / b) * b` with temp slots so existing ISA 1/2
                    // VMs and `qian native` execute modulo with zero bytecode format changes.
                    let right_slot = builder.alloc_temp("mod_r");
                    let left_slot = builder.alloc_temp("mod_l");
                    builder.emit(Instruction::Store(right_slot), None);
                    builder.emit(Instruction::Store(left_slot), None);
                    builder.emit(Instruction::Load(left_slot), None);
                    builder.emit(Instruction::Load(left_slot), None);
                    builder.emit(Instruction::Load(right_slot), None);
                    builder.emit(Instruction::Div, Some(*span));
                    builder.emit(Instruction::Load(right_slot), None);
                    builder.emit(Instruction::Mul, Some(*span));
                    builder.emit(Instruction::Sub, Some(*span));
                    Some(Number)
                } else {
                    let (instruction, result) = match op {
                        BinaryOp::Add => (Instruction::Add, Number),
                        BinaryOp::Sub => (Instruction::Sub, Number),
                        BinaryOp::Mul => (Instruction::Mul, Number),
                        BinaryOp::Div => (Instruction::Div, Number),
                        BinaryOp::Mod => unreachable!(),
                        BinaryOp::Eq => (Instruction::Eq, Bool),
                        BinaryOp::Ne => (Instruction::Ne, Bool),
                        BinaryOp::Lt => (Instruction::Lt, Bool),
                        BinaryOp::Le => (Instruction::Le, Bool),
                        BinaryOp::Gt => (Instruction::Gt, Bool),
                        BinaryOp::Ge => (Instruction::Ge, Bool),
                    };
                    builder.emit(instruction, Some(*span));
                    Some(result)
                }
            }
            Expr::Call {
                callee,
                arguments,
                span,
            } => {
                let Expr::Variable { name, .. } = callee.as_ref() else {
                    return Err(FrontendError {
                        message: "only named functions are callable".into(),
                        span: *span,
                    });
                };
                self.compile_call(builder, name, arguments, *span)?
            }
            Expr::Array { items, span } => {
                for item in items {
                    self.compile_expression(builder, item)?;
                }
                builder.emit(Instruction::Array(items.len()), Some(*span));
                Some(Array)
            }
            Expr::Object { fields, span } => {
                for (_, value) in fields {
                    self.compile_expression(builder, value)?;
                }
                builder.emit(
                    Instruction::Object(fields.iter().map(|(name, _)| name.clone()).collect()),
                    Some(*span),
                );
                Some(Object)
            }
            Expr::Index {
                value, index, span, ..
            } => {
                let receiver = self.compile_expression(builder, value)?;
                require_type(receiver, &[Array, Object], expr_span(value))?;
                let key = self.compile_expression(builder, index)?;
                let expected: &[ValueType] = match receiver {
                    Some(Array) => &[Number],
                    Some(Object) => &[String],
                    _ => &[Number, String],
                };
                require_type(key, expected, expr_span(index))?;
                builder.emit(Instruction::Index, Some(*span));
                None
            }
        };
        Ok(kind)
    }

    fn compile_call(
        &self,
        builder: &mut Builder<DEBUG>,
        name: &str,
        arguments: &[Expr],
        span: Span,
    ) -> Result<Option<ValueType>, FrontendError> {
        let kinds = arguments
            .iter()
            .map(|argument| self.compile_expression(builder, argument))
            .collect::<Result<Vec<_>, _>>()?;
        let argc = arguments.len();
        let (instruction, result) = match name {
            "print" => (Instruction::Print(argc), Some(ValueType::Null)),
            "emit" => (Instruction::Emit(argc), Some(ValueType::Null)),
            "clock" => {
                require_arity(name, argc, 0, span)?;
                (
                    Instruction::Builtin(Builtin::Clock),
                    Some(ValueType::Number),
                )
            }
            "clear" | "cube" | "rotate" | "color" => (
                Instruction::Render(name.into(), argc),
                Some(ValueType::Null),
            ),
            _ => {
                if let Some(signature) = self.names.get(name) {
                    require_arity(name, argc, signature.params.len(), span)?;
                    for ((argument, kind), expected) in
                        arguments.iter().zip(kinds).zip(&signature.params)
                    {
                        if let Some(expected) = expected {
                            require_type(kind, &[*expected], expr_span(argument))?;
                        }
                    }
                    (Instruction::Call(name.into(), argc), signature.result)
                } else if let Some(function) = Builtin::named(name) {
                    let expected = function.arguments();
                    require_arity(name, argc, expected.len(), span)?;
                    for ((argument, kind), expected) in arguments.iter().zip(kinds).zip(expected) {
                        require_type(kind, expected, expr_span(argument))?;
                    }
                    (Instruction::Builtin(function), Some(function.result()))
                } else if name == "sprite" {
                    require_arity(name, argc, 3, span)?;
                    require_type(kinds[0], &[ValueType::Number], expr_span(&arguments[0]))?;
                    require_type(kinds[1], &[ValueType::Number], expr_span(&arguments[1]))?;
                    require_type(kinds[2], &[ValueType::Array], expr_span(&arguments[2]))?;
                    (
                        Instruction::Render(name.into(), argc),
                        Some(ValueType::Null),
                    )
                } else {
                    let expected = match name {
                        "move" => 4,
                        "pixel" => 3,
                        "tone" => 2,
                        "screen" => 1,
                        "present" => 0,
                        _ => {
                            return Err(FrontendError {
                                message: format!("undefined function `{name}`"),
                                span,
                            });
                        }
                    };
                    require_arity(name, argc, expected, span)?;
                    for (argument, kind) in arguments.iter().zip(kinds) {
                        require_type(kind, &[ValueType::Number], expr_span(argument))?;
                    }
                    (
                        Instruction::Render(name.into(), argc),
                        Some(ValueType::Null),
                    )
                }
            }
        };
        builder.emit(instruction, Some(span));
        Ok(result)
    }
}

fn require_arity(
    name: &str,
    actual: usize,
    expected: usize,
    span: Span,
) -> Result<(), FrontendError> {
    if actual == expected {
        return Ok(());
    }
    Err(FrontendError {
        message: format!("function `{name}` expects {expected} arguments, got {actual}"),
        span,
    })
}

fn require_type(
    actual: Option<ValueType>,
    expected: &[ValueType],
    span: Span,
) -> Result<(), FrontendError> {
    if let Some(actual) = actual {
        if !expected.is_empty() && !expected.contains(&actual) {
            let expected = expected
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" or ");
            return Err(FrontendError {
                message: format!("expected {expected}, got {actual}"),
                span,
            });
        }
    }
    Ok(())
}

pub fn compile(source: &str) -> Result<Bytecode, FrontendError> {
    let (bytecode, _) = Compiler::<false>::new().compile(parse(source)?)?;
    Ok(bytecode)
}

/// Compiles source with a separate map for debuggers to inspect its bytecode.
pub fn compile_with_debug(source: &str) -> Result<(Bytecode, DebugInfo), FrontendError> {
    Compiler::<true>::new().compile(parse(source)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str) -> Result<qian_vm::Vm, qian_vm::VmError> {
        let bytecode = compile(source).unwrap();
        let mut encoded = Vec::new();
        bytecode.encode(&mut encoded).unwrap();
        let decoded = Bytecode::decode_bytes(&encoded).unwrap();
        assert_eq!(decoded, bytecode);
        let mut vm = qian_vm::Vm::default();
        vm.run(&decoded)?;
        Ok(vm)
    }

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
    fn debug_positions_and_names_follow_bytecode_instruction_and_slot_order() {
        let source = concat!(
            "fn choose(value: number): number {\n",
            "  let total = value;\n",
            "  if\n",
            "    total <= 0 {\n",
            "    let total = 1;\n",
            "    return total;\n",
            "  } else {\n",
            "    total =\n",
            "      abs(total);\n",
            "    return\n",
            "      total;\n",
            "  }\n",
            "}\n",
            "let result = choose(2);\n",
            "while result < 3 {\n",
            "  result = choose(result);\n",
            "}\n",
            "print(result);\n",
        );
        let (bytecode, debug) = compile_with_debug(source).unwrap();
        let ordinary = compile(source).unwrap();
        let mut ordinary_bytes = Vec::new();
        let mut debug_bytes = Vec::new();
        ordinary.encode(&mut ordinary_bytes).unwrap();
        bytecode.encode(&mut debug_bytes).unwrap();
        assert_eq!(ordinary_bytes, debug_bytes);
        assert_eq!(debug.functions.len(), bytecode.functions.len());
        for (function, metadata) in bytecode.functions.iter().zip(&debug.functions) {
            assert_eq!(metadata.spans.len(), function.code.len());
            assert_eq!(metadata.locals.len(), function.locals);
        }

        let entry = &debug.functions[0];
        let choose = &debug.functions[1];
        assert_eq!(entry.locals, ["result"]);
        assert_eq!(choose.locals, ["value", "total", "total"]);

        let location = |line, column| Some(Span { line, column });
        assert_eq!(
            entry.spans,
            [
                location(14, 21), // Argument to choose.
                location(14, 14), // Call.
                location(14, 5),  // Store the new binding.
                location(15, 7),
                location(15, 16),
                location(15, 7),
                location(15, 7), // Branch on the loop condition.
                location(16, 19),
                location(16, 12),
                location(16, 3), // Store the assignment target.
                location(16, 3),
                location(16, 3),
                None, // Loop back edge.
                location(18, 7),
                location(18, 1),
                location(18, 1),
                None, // Halt.
            ]
        );
        assert_eq!(
            choose.spans,
            [
                None, // Parameter type check prologue.
                None,
                None,
                location(2, 15),
                location(2, 7),
                location(4, 5),
                location(4, 14),
                location(4, 5),
                location(4, 5), // Branch on the if condition.
                location(5, 17),
                location(5, 9),
                location(6, 12),
                location(6, 12), // Check the type of the unannotated local.
                location(6, 5),  // Return keyword.
                None,            // Branch over the else body.
                location(9, 11),
                location(9, 7),
                location(8, 5),
                location(8, 5),
                location(8, 5),
                location(11, 7),
                location(11, 7),
                location(10, 5),
                None, // Implicit return and its type check.
                None,
                None,
            ]
        );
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

    #[test]
    fn collections_round_trip_with_preserved_evaluation_order_and_value_semantics() {
        let vm = run(r#"
            fn field(name) { print(name); return name; }
            let original = {z: field("first"), a: field("second"), "nested": [10, {x: 3}, true]};
            let updated = set(original, "nested", push(original.nested, 42));
            print(original["nested"][1].x);
            print(len(original.nested), len(updated.nested), updated.nested[3]);
            print(keys(original), has(original, "a"), original.missing);
            print(type(updated), str([1, false]), len("é"), abs(-9), min(2, 6), max(3, 1));
            print({a: [true, 1]} == {a: [true, 1]});
            let replacement = set_at(updated.nested, 0, 99);
            print(replacement[0], updated.nested[0]);
            print(clock() < clock());
        "#)
        .unwrap();
        assert_eq!(
            vm.output,
            [
                "first",
                "second",
                "3",
                "3 4 42",
                "[\"a\",\"nested\",\"z\"] true null",
                "object [1,false] 1 9 2 3",
                "true",
                "99 10",
                "true",
            ]
        );
    }

    #[test]
    fn static_type_errors_report_operand_or_argument_span() {
        for (source, line, column, message) in [
            (
                "let x: number = \"wrong\";",
                1,
                17,
                "expected number, got string",
            ),
            (
                "let value: string = \"x\";\nprint(value + 2);",
                2,
                7,
                "expected number, got string",
            ),
            (
                "fn f(x: number): number { return x; }\nf(true);",
                2,
                3,
                "expected number, got bool",
            ),
            (
                "fn f(): bool { return 1; }",
                1,
                23,
                "expected bool, got number",
            ),
            ("[1][\"key\"];", 1, 5, "expected number, got string"),
            ("[1][true];", 1, 5, "expected number, got bool"),
            (
                "len(1);",
                1,
                5,
                "expected string or array or object, got number",
            ),
        ] {
            let error = compile(source).unwrap_err();
            assert_eq!(error.span, Span { line, column }, "{source}");
            assert_eq!(error.message, message, "{source}");
        }
    }

    #[test]
    fn dynamic_values_are_checked_at_typed_boundaries() {
        let vm = run(r#"
            fn echo(x) { return x; }
            fn double(n: number): number { return n * 2; }
            let changing = 42;
            changing = "text";
            let typed: number = echo(21);
            print(changing, double(typed));
        "#)
        .unwrap();
        assert_eq!(vm.output, ["text 42"]);

        for source in [
            "fn echo(x) { return x; } let v: number = echo(false);",
            "fn echo(x) { return x; } let v: number = 1; v = echo(false);",
            "fn f(x: number) { return x; } let dynamic = false; f(dynamic);",
            "fn echo(x) { return x; } fn f(): number { return echo(false); } f();",
        ] {
            assert_eq!(run(source).err().unwrap().0, "expected number, got bool");
        }
        assert_eq!(
            run("print([10][-1]);").err().unwrap().0,
            "array index -1 out of bounds"
        );
        assert_eq!(
            run("let dynamic = 1; print(len(dynamic));")
                .err()
                .unwrap()
                .0,
            "len expects (string or array or object)"
        );
    }

    #[test]
    fn new_render_calls_keep_the_existing_event_format() {
        let vm = run("move(1, 2, 3, 4); present();").unwrap();
        assert_eq!(
            vm.events,
            [
                r#"{"type":"render.move","args":[1,2,3,4]}"#,
                r#"{"type":"render.present","args":[]}"#,
            ]
        );
    }

    #[test]
    fn console_calls_round_trip_with_frame_order_and_held_buttons() {
        use qian_vm::{DisplayCommand, Execution, Vm};

        let bytecode = compile(
            "print(buttons(), frame()); screen(0); pixel(31, 19, 15); present();
             print(buttons(), frame()); present(); print(buttons(), frame());",
        )
        .unwrap();
        let mut encoded = Vec::new();
        bytecode.encode(&mut encoded).unwrap();
        let bytecode = Bytecode::decode_bytes(&encoded).unwrap();
        let mut vm = Vm::default();
        vm.set_display_capture(true);
        let mut execution = Execution::start(&bytecode).unwrap();

        while execution.frame() == 0 {
            assert!(execution.step(&mut vm).unwrap().is_none());
        }
        assert_eq!(
            vm.drain_display().collect::<Vec<_>>(),
            [
                DisplayCommand::Screen(0),
                DisplayCommand::Pixel {
                    x: 31,
                    y: 19,
                    color: 15,
                },
                DisplayCommand::Present,
            ]
        );
        execution.set_buttons(0b1111_0001);
        vm.capture_render_events = false;
        while execution.step(&mut vm).unwrap().is_none() {}
        assert_eq!(execution.frame(), 2);
        assert_eq!(vm.output, ["0 0", "17 1", "17 2"]);
        assert_eq!(vm.take_display(), [DisplayCommand::Present]);
        assert_eq!(
            vm.events,
            [
                r#"{"type":"render.screen","args":[0]}"#,
                r#"{"type":"render.pixel","args":[31,19,15]}"#,
                r#"{"type":"render.present","args":[]}"#,
            ]
        );
    }

    #[test]
    fn console_calls_reject_invalid_arguments() {
        for (source, message) in [
            ("frame(1);", "function `frame` expects 0 arguments, got 1"),
            (
                "pixel(1, 2);",
                "function `pixel` expects 3 arguments, got 2",
            ),
            ("screen(true);", "expected number, got bool"),
        ] {
            assert_eq!(compile(source).unwrap_err().message, message);
        }

        for (source, message) in [
            ("pixel(-1, 0, 1);", "pixel x must be an integer in 0..31"),
            ("pixel(32, 0, 1);", "pixel x must be an integer in 0..31"),
            ("pixel(0, 20, 1);", "pixel y must be an integer in 0..19"),
            (
                "pixel(0, 0, 16);",
                "pixel color must be an integer in 0..15",
            ),
            ("screen(16);", "screen color must be an integer in 0..15"),
            (
                "fn color_value(c) { return c; } screen(color_value(false));",
                "screen color must be an integer in 0..15",
            ),
            (
                "tone(4001, 50);",
                "tone frequency must be an integer in 0..4000",
            ),
            (
                "tone(440, 0);",
                "tone duration must be an integer in 1..1000",
            ),
            ("save(16, 1);", "save slot must be an integer in 0..15"),
            ("load(-1);", "save slot must be an integer in 0..15"),
            (
                "sprite(0, 0, [\"z\"]);",
                "invalid sprite pixel `z` (expected 0-9, a-f, or .)",
            ),
        ] {
            assert_eq!(run(source).err().unwrap().0, message);
        }
    }

    #[test]
    fn console_m3_sprite_tone_and_save_slots_round_trip() {
        use qian_vm::{format_save_slots, parse_save_slots, DisplayCommand, Execution, Vm};

        let source = concat!(
            "let prev = load(0);\n",
            "save(0, prev + 10);\n",
            "screen(0);\n",
            "sprite(1, 2, [\".e\", \"f.\"]);\n",
            "tone(880, 75);\n",
            "present();\n",
            "print(load(0));\n",
        );
        let bytecode = compile(source).unwrap();
        let mut execution = Execution::start(&bytecode).unwrap();
        execution.set_save_slots(parse_save_slots("5").unwrap());
        let mut vm = Vm::default();
        vm.set_display_capture(true);
        while execution.step(&mut vm).unwrap().is_none() {}
        assert_eq!(vm.output, ["15"]);
        assert_eq!(execution.save_slots()[0], 15);
        assert!(format_save_slots(execution.save_slots()).starts_with("15,0,0,"));
        assert_eq!(
            vm.take_display(),
            [
                DisplayCommand::Screen(0),
                DisplayCommand::Pixel {
                    x: 2,
                    y: 2,
                    color: 14,
                },
                DisplayCommand::Pixel {
                    x: 1,
                    y: 3,
                    color: 15,
                },
                DisplayCommand::Tone {
                    freq: 880,
                    duration_ms: 75,
                },
                DisplayCommand::Present,
            ]
        );
    }

    #[test]
    fn modern_qian_operators_control_flow_and_indexed_assignment() {
        let vm = run(concat!(
            "fn touch(label) { print(label); return true; }\n",
            "let sum = 0;\n",
            "for i in 1..=10 {\n",
            "  if i % 2 == 0 { continue; }\n",
            "  if i > 7 { break; }\n",
            "  sum += i;\n",
            "}\n",
            "let arr = [10, 20, 30];\n",
            "arr[1] = 25;\n",
            "let total = 0;\n",
            "for v in arr { total += v; }\n",
            "let st = { hp: 0x10, tag: \"ok\" };\n",
            "st.hp -= 6;\n",
            "st.hp *= 2;\n",
            "st.hp %= 15;\n",
            "let a = false && touch(\"never-and\");\n",
            "let b = true || touch(\"never-or\");\n",
            "let c = true && touch(\"ran-and\");\n",
            "let tier = \"\";\n",
            "if sum < 10 { tier = \"low\"; } else if sum == 16 { tier = \"exact\"; } else { tier = \"high\"; }\n",
            "print(sum, total, st.hp, a, b, c, tier);\n",
        ))
        .unwrap();
        assert_eq!(vm.output, ["ran-and", "16 65 5 false true true exact"]);
    }

    #[test]
    fn modern_qian_rejects_invalid_loop_controls_and_hex() {
        assert_eq!(
            compile("break;").unwrap_err().message,
            "`break` outside of loop"
        );
        assert_eq!(
            compile("continue;").unwrap_err().message,
            "`continue` outside of loop"
        );
        assert_eq!(
            compile("let x = 0x;").unwrap_err().message,
            "invalid integer"
        );
        assert_eq!(
            compile("let x: number = 1; x[0] = 2;").unwrap_err().message,
            "expected array or object, got number"
        );
    }
}
