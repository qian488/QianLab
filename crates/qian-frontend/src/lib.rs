use std::collections::HashMap;
use std::fmt;
use qian_vm::{Bytecode, Function, Instruction, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span { pub line: usize, pub column: usize }

#[derive(Clone, Debug, PartialEq)]
pub struct FrontendError { pub message: String, pub span: Span }
impl fmt::Display for FrontendError { fn fmt(&self, f:&mut fmt::Formatter<'_>)->fmt::Result { write!(f, "{}:{}: {}", self.span.line, self.span.column, self.message) } }
impl std::error::Error for FrontendError {}

#[derive(Clone, Debug, PartialEq)]
enum TokenKind { Number(i64), String(String), Ident(String), Let, Fn, If, Else, While, Return, True, False, Null, Plus, Minus, Star, Slash, Bang, Equal, EqualEqual, BangEqual, Less, LessEqual, Greater, GreaterEqual, LeftParen, RightParen, LeftBrace, RightBrace, Comma, Semicolon, Eof }
#[derive(Clone, Debug)] struct Token { kind: TokenKind, span: Span }

fn lex(source: &str) -> Result<Vec<Token>, FrontendError> {
    let chars: Vec<char> = source.chars().collect(); let mut i=0; let mut line=1; let mut col=1; let mut tokens=Vec::new();
    while i<chars.len() {
        let c=chars[i]; if c==' '||c=='\t'||c=='\r' { i+=1; col+=1; continue; } if c=='\n' { i+=1; line+=1; col=1; continue; }
        let span=Span{line,column:col};
        if c=='/' && i+1<chars.len() && chars[i+1]=='/' { while i<chars.len()&&chars[i]!='\n'{i+=1;col+=1;} continue; }
        if c.is_ascii_digit() { let start=i; while i<chars.len()&&chars[i].is_ascii_digit(){i+=1;col+=1;} let text:String=chars[start..i].iter().collect(); let n=text.parse().map_err(|_|FrontendError{message:"invalid integer".into(),span})?; tokens.push(Token{kind:TokenKind::Number(n),span}); continue; }
        if c.is_ascii_alphabetic()||c=='_' { let start=i; while i<chars.len()&&(chars[i].is_ascii_alphanumeric()||chars[i]=='_'){i+=1;col+=1;} let text:String=chars[start..i].iter().collect(); let kind=match text.as_str(){"let"=>TokenKind::Let,"fn"=>TokenKind::Fn,"if"=>TokenKind::If,"else"=>TokenKind::Else,"while"=>TokenKind::While,"return"=>TokenKind::Return,"true"=>TokenKind::True,"false"=>TokenKind::False,"null"=>TokenKind::Null,_=>TokenKind::Ident(text)}; tokens.push(Token{kind,span}); continue; }
        if c=='"' { i+=1; col+=1; let mut out=String::new(); let mut closed=false; while i<chars.len(){let ch=chars[i]; if ch=='"'{i+=1;col+=1;closed=true;break;} if ch=='\\'{ if i+1>=chars.len(){break;} let esc=chars[i+1]; match esc{'n'=>out.push('\n'),'r'=>out.push('\r'),'t'=>out.push('\t'),'"'=>out.push('"'),'\\'=>out.push('\\'),_=>return Err(FrontendError{message:format!("unknown escape \\{}",esc),span})}; i+=2;col+=2; } else { if ch=='\n'{line+=1;col=1;}else{col+=1;} out.push(ch);i+=1; } } if !closed{return Err(FrontendError{message:"unterminated string".into(),span});} tokens.push(Token{kind:TokenKind::String(out),span}); continue; }
        let (kind,advance)=match c {'('=>(TokenKind::LeftParen,1),')'=>(TokenKind::RightParen,1),'{'=> (TokenKind::LeftBrace,1),'}'=>(TokenKind::RightBrace,1),','=>(TokenKind::Comma,1),';'=>(TokenKind::Semicolon,1),'+'=>(TokenKind::Plus,1),'-'=>(TokenKind::Minus,1),'*'=>(TokenKind::Star,1),'/'=>(TokenKind::Slash,1),'!' if i+1<chars.len()&&chars[i+1]=='='=>(TokenKind::BangEqual,2),'!'=>(TokenKind::Bang,1),'=' if i+1<chars.len()&&chars[i+1]=='='=>(TokenKind::EqualEqual,2),'='=>(TokenKind::Equal,1),'<' if i+1<chars.len()&&chars[i+1]=='='=>(TokenKind::LessEqual,2),'<'=>(TokenKind::Less,1),'>' if i+1<chars.len()&&chars[i+1]=='='=>(TokenKind::GreaterEqual,2),'>'=>(TokenKind::Greater,1),_=>return Err(FrontendError{message:format!("unexpected character `{}`",c),span})}; i+=advance; col+=advance; tokens.push(Token{kind,span});
    }
    tokens.push(Token{kind:TokenKind::Eof,span:Span{line,column:col}}); Ok(tokens)
}

#[derive(Clone, Debug, PartialEq)] pub struct Program { pub declarations: Vec<Declaration> }
#[derive(Clone, Debug, PartialEq)] pub enum Declaration { Let{name:String, value:Expr, span:Span}, Function(FunctionDecl), Statement(Stmt) }
#[derive(Clone, Debug, PartialEq)] pub struct FunctionDecl { pub name:String, pub params:Vec<String>, pub body:Vec<Declaration>, pub span:Span }
#[derive(Clone, Debug, PartialEq)] pub enum Stmt { Block(Vec<Declaration>), If{condition:Expr, then_branch:Vec<Declaration>, else_branch:Option<Vec<Declaration>>}, While{condition:Expr, body:Vec<Declaration>}, Return(Option<Expr>), Expr(Expr) }
#[derive(Clone, Debug, PartialEq)] pub enum Expr { Literal(Value), Variable(String), Assign(String,Box<Expr>), Unary{op:UnaryOp,right:Box<Expr>}, Binary{left:Box<Expr>,op:BinaryOp,right:Box<Expr>}, Call{callee:Box<Expr>,arguments:Vec<Expr>} }
#[derive(Clone, Copy, Debug, PartialEq)] pub enum UnaryOp { Neg, Not }
#[derive(Clone, Copy, Debug, PartialEq)] pub enum BinaryOp { Add,Sub,Mul,Div,Eq,Ne,Lt,Le,Gt,Ge }

struct Parser { tokens:Vec<Token>, current:usize }
impl Parser {
    fn new(tokens:Vec<Token>)->Self{Self{tokens,current:0}}
    fn parse(mut self)->Result<Program,FrontendError>{let mut declarations=Vec::new();while !self.check(&TokenKind::Eof){declarations.push(self.declaration()?);}Ok(Program{declarations})}
    fn declaration(&mut self)->Result<Declaration,FrontendError>{if self.match_kind(&TokenKind::Let){self.let_decl()}else if self.match_kind(&TokenKind::Fn){self.fn_decl()}else{Ok(Declaration::Statement(self.statement()?))}}
    fn let_decl(&mut self)->Result<Declaration,FrontendError>{let tok=self.advance().clone();let name=if let TokenKind::Ident(v)=tok.kind{v}else{return self.error(tok.span,"expected identifier after let")};self.consume(&TokenKind::Equal,"expected `=` after variable name")?;let value=self.expression()?;let span=tok.span;self.consume(&TokenKind::Semicolon,"expected `;` after declaration")?;Ok(Declaration::Let{name,value,span})}
    fn fn_decl(&mut self)->Result<Declaration,FrontendError>{let tok=self.advance().clone();let name=if let TokenKind::Ident(v)=tok.kind{v}else{return self.error(tok.span,"expected function name")};self.consume(&TokenKind::LeftParen,"expected `(` after function name")?;let mut params=Vec::new();if !self.check(&TokenKind::RightParen){loop{let t=self.advance().clone();if let TokenKind::Ident(v)=t.kind{params.push(v)}else{return self.error(t.span,"expected parameter name")};if !self.match_kind(&TokenKind::Comma){break;}}}self.consume(&TokenKind::RightParen,"expected `)` after parameters")?;let body=self.block()?;Ok(Declaration::Function(FunctionDecl{name,params,body,span:tok.span}))}
    fn statement(&mut self)->Result<Stmt,FrontendError>{if self.match_kind(&TokenKind::LeftBrace){return Ok(Stmt::Block(self.block_after_open()?));}if self.match_kind(&TokenKind::If){let condition=self.expression()?;let then_branch=self.block()?;let else_branch=if self.match_kind(&TokenKind::Else){Some(self.block()?)}else{None};return Ok(Stmt::If{condition,then_branch,else_branch});}if self.match_kind(&TokenKind::While){let condition=self.expression()?;let body=self.block()?;return Ok(Stmt::While{condition,body});}if self.match_kind(&TokenKind::Return){let value=if self.check(&TokenKind::Semicolon){None}else{Some(self.expression()?)};self.consume(&TokenKind::Semicolon,"expected `;` after return")?;return Ok(Stmt::Return(value));}let e=self.expression()?;self.consume(&TokenKind::Semicolon,"expected `;` after expression")?;Ok(Stmt::Expr(e))}
    fn block(&mut self)->Result<Vec<Declaration>,FrontendError>{self.consume(&TokenKind::LeftBrace,"expected `{`")?;self.block_after_open()}
    fn block_after_open(&mut self)->Result<Vec<Declaration>,FrontendError>{let mut items=Vec::new();while !self.check(&TokenKind::RightBrace)&&!self.check(&TokenKind::Eof){items.push(self.declaration()?);}self.consume(&TokenKind::RightBrace,"expected `}` after block")?;Ok(items)}
    fn expression(&mut self)->Result<Expr,FrontendError>{self.assignment()}
    fn assignment(&mut self)->Result<Expr,FrontendError>{let expr=self.equality()?;if self.match_kind(&TokenKind::Equal){let value=self.assignment()?;if let Expr::Variable(n)=expr{return Ok(Expr::Assign(n,Box::new(value)));}return self.error(self.previous().span,"invalid assignment target");}Ok(expr)}
    fn equality(&mut self)->Result<Expr,FrontendError>{let mut e=self.comparison()?;while self.match_any(&[TokenKind::EqualEqual,TokenKind::BangEqual]){let op=if matches!(&self.previous().kind,&TokenKind::EqualEqual){BinaryOp::Eq}else{BinaryOp::Ne};let r=self.comparison()?;e=Expr::Binary{left:Box::new(e),op,right:Box::new(r)};}Ok(e)}
    fn comparison(&mut self)->Result<Expr,FrontendError>{let mut e=self.term()?;loop{let op=match &self.peek().kind{TokenKind::Less=>BinaryOp::Lt,TokenKind::LessEqual=>BinaryOp::Le,TokenKind::Greater=>BinaryOp::Gt,TokenKind::GreaterEqual=>BinaryOp::Ge,_=>break};self.advance();let r=self.term()?;e=Expr::Binary{left:Box::new(e),op,right:Box::new(r)};}Ok(e)}
    fn term(&mut self)->Result<Expr,FrontendError>{let mut e=self.factor()?;loop{let op=match &self.peek().kind{TokenKind::Plus=>BinaryOp::Add,TokenKind::Minus=>BinaryOp::Sub,_=>break};self.advance();let r=self.factor()?;e=Expr::Binary{left:Box::new(e),op,right:Box::new(r)};}Ok(e)}
    fn factor(&mut self)->Result<Expr,FrontendError>{let mut e=self.unary()?;loop{let op=match &self.peek().kind{TokenKind::Star=>BinaryOp::Mul,TokenKind::Slash=>BinaryOp::Div,_=>break};self.advance();let r=self.unary()?;e=Expr::Binary{left:Box::new(e),op,right:Box::new(r)};}Ok(e)}
    fn unary(&mut self)->Result<Expr,FrontendError>{if self.match_kind(&TokenKind::Bang){return Ok(Expr::Unary{op:UnaryOp::Not,right:Box::new(self.unary()?)});}if self.match_kind(&TokenKind::Minus){return Ok(Expr::Unary{op:UnaryOp::Neg,right:Box::new(self.unary()?)});}self.call()}
    fn call(&mut self)->Result<Expr,FrontendError>{let mut e=self.primary()?;while self.match_kind(&TokenKind::LeftParen){let mut args=Vec::new();if !self.check(&TokenKind::RightParen){loop{args.push(self.expression()?);if !self.match_kind(&TokenKind::Comma){break;}}}self.consume(&TokenKind::RightParen,"expected `)` after arguments")?;e=Expr::Call{callee:Box::new(e),arguments:args};}Ok(e)}
    fn primary(&mut self)->Result<Expr,FrontendError>{let t=self.advance().clone();match t.kind{TokenKind::Number(n)=>Ok(Expr::Literal(Value::Number(n))),TokenKind::String(s)=>Ok(Expr::Literal(Value::String(s))),TokenKind::True=>Ok(Expr::Literal(Value::Bool(true))),TokenKind::False=>Ok(Expr::Literal(Value::Bool(false))),TokenKind::Null=>Ok(Expr::Literal(Value::Null)),TokenKind::Ident(n)=>Ok(Expr::Variable(n)),TokenKind::LeftParen=>{let e=self.expression()?;self.consume(&TokenKind::RightParen,"expected `)` after expression")?;Ok(e)},_=>self.error(t.span,"expected expression")}}
    fn check(&self,k:&TokenKind)->bool{std::mem::discriminant(&self.peek().kind)==std::mem::discriminant(k)}
    fn match_kind(&mut self,k:&TokenKind)->bool{if self.check(k){self.current+=1;true}else{false}}
    fn match_any(&mut self,ks:&[TokenKind])->bool{for k in ks{if self.check(k){self.current+=1;return true;}}false}
    fn consume(&mut self,k:&TokenKind,msg:&str)->Result<Token,FrontendError>{if self.check(k){Ok(self.advance().clone())}else{self.error(self.peek().span,msg)}}
    fn advance(&mut self)->&Token{if !self.check(&TokenKind::Eof){self.current+=1;}self.previous()}
    fn previous(&self)->&Token{&self.tokens[self.current.saturating_sub(1)]}
    fn peek(&self)->&Token{&self.tokens[self.current]}
    fn error<T>(&self,span:Span,msg:&str)->Result<T,FrontendError>{Err(FrontendError{message:msg.into(),span})}
}

pub fn parse(source:&str)->Result<Program,FrontendError>{Parser::new(lex(source)?).parse()}

struct Builder { name:String, params:Vec<String>, code:Vec<Instruction>, scopes:Vec<HashMap<String,usize>>, next_slot:usize }
impl Builder {
    fn new(name:String,params:Vec<String>)->Self{let mut b=Self{name,params:params.clone(),code:Vec::new(),scopes:vec![HashMap::new()],next_slot:0};for p in params{b.define(p);}b}
    fn define(&mut self,n:String)->usize{let s=self.next_slot;self.next_slot+=1;self.scopes.last_mut().unwrap().insert(n,s);s}
    fn resolve(&self,n:&str)->Option<usize>{self.scopes.iter().rev().find_map(|s|s.get(n).copied())}
    fn enter(&mut self){self.scopes.push(HashMap::new());}fn leave(&mut self){self.scopes.pop();}
}
struct Compiler { functions:Vec<Function>, names:HashMap<String,usize>, errors:Vec<FrontendError> }
impl Compiler {
    fn new()->Self{Self{functions:Vec::new(),names:HashMap::new(),errors:Vec::new()}}
    fn compile(mut self,p:Program)->Result<Bytecode,FrontendError>{let mut fn_decls=Vec::new();for d in &p.declarations{if let Declaration::Function(f)=d{if self.names.contains_key(&f.name){return Err(FrontendError{message:format!("duplicate function `{}`",f.name),span:f.span});}self.names.insert(f.name.clone(),self.functions.len()+1);fn_decls.push(f.clone());}}self.functions.push(Function{name:"main".into(),params:vec![],locals:0,code:Vec::new()});let mut main=Builder::new("main".into(),vec![]);self.decls(&mut main,&p.declarations,true)?;main.code.push(Instruction::Halt);self.functions[0]=Function{name:main.name,params:main.params,locals:main.next_slot,code:main.code};for f in fn_decls{let mut b=Builder::new(f.name.clone(),f.params.clone());self.decls(&mut b,&f.body,false)?;b.code.push(Instruction::Const(Value::Null));b.code.push(Instruction::Return);self.functions.push(Function{name:b.name,params:b.params,locals:b.next_slot,code:b.code});}if self.errors.is_empty(){Ok(Bytecode::new(self.functions))}else{Err(self.errors.remove(0))}}
    fn decls(&mut self,b:&mut Builder,ds:&[Declaration],top:bool)->Result<(),FrontendError>{for d in ds{match d{Declaration::Let{name,value,span}=>{self.expr(b,value)?;let slot=b.define(name.clone());b.code.push(Instruction::Store(slot));},Declaration::Function(f)=>{if !top{return Err(FrontendError{message:"nested function declarations are not supported".into(),span:f.span});}},Declaration::Statement(s)=>self.stmt(b,s)?}}Ok(())}
    fn stmt(&mut self,b:&mut Builder,s:&Stmt)->Result<(),FrontendError>{match s{Stmt::Block(ds)=>{b.enter();self.decls(b,ds,false)?;b.leave();},Stmt::Expr(e)=>{self.expr(b,e)?;b.code.push(Instruction::Pop);},Stmt::Return(e)=>{if let Some(v)=e{self.expr(b,v)?;}else{b.code.push(Instruction::Const(Value::Null));}b.code.push(Instruction::Return);},Stmt::If{condition,then_branch,else_branch}=>{self.expr(b,condition)?;let jf=b.code.len();b.code.push(Instruction::JumpIfFalse(usize::MAX));self.stmt(b,&Stmt::Block(then_branch.clone()))?;if let Some(es)=else_branch{let j=b.code.len();b.code.push(Instruction::Jump(usize::MAX));let target=b.code.len();b.code[jf]=Instruction::JumpIfFalse(target);self.stmt(b,&Stmt::Block(es.clone()))?;let end=b.code.len();b.code[j]=Instruction::Jump(end);}else{let target=b.code.len();b.code[jf]=Instruction::JumpIfFalse(target);}},Stmt::While{condition,body}=>{let start=b.code.len();self.expr(b,condition)?;let jf=b.code.len();b.code.push(Instruction::JumpIfFalse(usize::MAX));self.stmt(b,&Stmt::Block(body.clone()))?;b.code.push(Instruction::Jump(start));let end=b.code.len();b.code[jf]=Instruction::JumpIfFalse(end);}}Ok(())}
    fn expr(&mut self,b:&mut Builder,e:&Expr)->Result<(),FrontendError>{let fallback=Span{line:1,column:1};match e{Expr::Literal(v)=>b.code.push(Instruction::Const(v.clone())),Expr::Variable(n)=>{let slot=b.resolve(n).ok_or_else(||FrontendError{message:format!("undefined variable `{}`",n),span:fallback})?;b.code.push(Instruction::Load(slot));},Expr::Assign(n,v)=>{self.expr(b,v)?;let slot=b.resolve(n).ok_or_else(||FrontendError{message:format!("undefined variable `{}`",n),span:fallback})?;b.code.push(Instruction::Store(slot));b.code.push(Instruction::Load(slot));},Expr::Unary{op,right}=>{self.expr(b,right)?;b.code.push(match op{UnaryOp::Neg=>Instruction::Neg,UnaryOp::Not=>Instruction::Not});},Expr::Binary{left,op,right}=>{self.expr(b,left)?;self.expr(b,right)?;b.code.push(match op{BinaryOp::Add=>Instruction::Add,BinaryOp::Sub=>Instruction::Sub,BinaryOp::Mul=>Instruction::Mul,BinaryOp::Div=>Instruction::Div,BinaryOp::Eq=>Instruction::Eq,BinaryOp::Ne=>Instruction::Ne,BinaryOp::Lt=>Instruction::Lt,BinaryOp::Le=>Instruction::Le,BinaryOp::Gt=>Instruction::Gt,BinaryOp::Ge=>Instruction::Ge});},Expr::Call{callee,arguments}=>{let name=if let Expr::Variable(n)=callee.as_ref(){n.clone()}else{return Err(FrontendError{message:"only named functions are callable".into(),span:fallback})};for a in arguments{self.expr(b,a)?;}match name.as_str(){"print"=>b.code.push(Instruction::Print(arguments.len())),"emit"=>b.code.push(Instruction::Emit(arguments.len())),"clock"=>{if !arguments.is_empty(){return Err(FrontendError{message:"clock expects no arguments".into(),span:fallback});}b.code.push(Instruction::Const(Value::Number(0)));},"clear"|"cube"|"rotate"|"color"=>b.code.push(Instruction::Render(name,arguments.len())),_=>b.code.push(Instruction::Call(name,arguments.len()))}}Ok(())}
}

pub fn compile(source:&str)->Result<Bytecode,FrontendError>{let p=parse(source)?;Compiler::new().compile(p)}

#[cfg(test)]
mod tests {use super::*;#[test]fn parse_and_compile(){let b=compile("fn fib(n) { if n <= 1 { return n; } return fib(n-1)+fib(n-2); } let x=fib(6); print(x);").unwrap();assert!(b.functions.len()>=2);}#[test]fn locations(){let e=parse("let x = ;").unwrap_err();assert_eq!(e.span.line,1);}}
