//! Tokens to the syntax tree: Lua 5.1's grammar with LuaJIT's `goto` and labels.
//!
//! The parser recurses on nesting (blocks, parentheses, constructors, functions, right-associative operators), so the
//! nesting is bounded by `Limits::syntax_depth`; left-associative chains (`a + b + c ...`) are loops and nest nothing.
//! Every node is counted against a byte budget, so a source cannot build an unbounded tree.

use luagee_core::work::{NoWork, Work, WorkSink};
use luagee_core::{Fuel, Limit, shown};

use crate::ast::{BinOp, Block, Expr, ExprKind, Field, FunctionBody, Name, Statement, UnOp};
use crate::lexer::{Lexer, SyntaxError, Token};
use crate::scope::ScopeIndex;

/// Optional native stack guard `(floor, check)` where `check(floor)` returns `true` once the
/// current native stack pointer has crossed `floor`.
pub type StackGuard = Option<(usize, fn(usize) -> bool)>;

/// A compile-time limit frontier step observed in execution order while lexing, parsing, or
/// validating a chunk.
///
/// Entries are recorded chronologically: Phase-1 (`parse`: string length and parser syntax depth)
/// steps precede Phase-2 (`validate`: checker syntax depth and function upvalues) steps. Within
/// each phase and kind, thresholds strictly increase, so scanning for the first entry exceeding a
/// tighter runtime `Limits` reproduces the exact error message and line number of a full re-parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitEvent {
    /// Lexer identifier or string literal byte length exceeding all prior lengths.
    StringLen { len: usize, line: u32 },
    /// Parser or checker effective `syntax_depth` exceeding all prior depths in that phase.
    SyntaxDepth { depth: u32, line: u32 },
    /// Function upvalue count exceeding all prior upvalue counts across the chunk.
    Upvalues { count: u8, line: u32, defined: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    Syntax(SyntaxError),
    Limit(Limit),
    StackOverflow,
}

impl From<SyntaxError> for ParseError {
    fn from(e: SyntaxError) -> Self {
        ParseError::Syntax(e)
    }
}

impl From<Limit> for ParseError {
    fn from(limit: Limit) -> Self {
        ParseError::Limit(limit)
    }
}

type Parse<T> = Result<T, ParseError>;

/// How a local declaration is captured by nested functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// Never referenced by a nested function.
    None,
    /// Captured by a nested function and read-only in Lua after initialization. Frame reads may be cached.
    Value,
    /// Captured and reassigned (or recursive `local function`): lives in a shared mutable `Cell`.
    Cell,
}

/// Tracks which local declarations a nested function captures and whether they are mutated, in compiler declaration order.
struct CaptureTracker {
    /// Per active function, its open blocks of declared names.
    functions: Vec<Vec<Vec<Name>>>,
    /// Active declarations: `(function_index, declaration_id)`.
    scope: ScopeIndex<(usize, usize)>,
    captured: Vec<bool>,
    mutated: Vec<bool>,
}

impl CaptureTracker {
    fn new() -> Self {
        Self {
            functions: vec![vec![Vec::new()]],
            scope: ScopeIndex::new(),
            captured: Vec::new(),
            mutated: Vec::new(),
        }
    }

    fn next_id(&self) -> u32 {
        self.captured.len() as u32
    }

    fn declare(&mut self, name: &Name, work: &mut impl WorkSink) -> usize {
        let id = self.captured.len();
        self.captured.push(false);
        self.mutated.push(false);
        let function = self.functions.len() - 1;
        self.scope.declare(name, (function, id), work);
        self.functions
            .last_mut()
            .expect("a function")
            .last_mut()
            .expect("a block")
            .push(name.clone());
        id
    }

    fn is_captured(&self, id: usize) -> bool {
        self.captured[id]
    }

    fn mark_mutated(&mut self, id: usize) {
        self.mutated[id] = true;
    }

    fn begin_block(&mut self) {
        self.functions
            .last_mut()
            .expect("a function")
            .push(Vec::new());
    }

    fn end_block(&mut self, work: &mut impl WorkSink) {
        let block = self
            .functions
            .last_mut()
            .expect("a function")
            .pop()
            .expect("a block");
        for name in block.iter().rev() {
            self.scope.end(name, work);
        }
    }

    fn begin_function(&mut self, params: &[Name], work: &mut impl WorkSink) {
        self.functions.push(vec![Vec::new()]);
        for param in params {
            self.declare(param, work);
        }
    }

    fn end_function(&mut self, work: &mut impl WorkSink) {
        self.end_block(work);
        self.functions.pop();
    }

    fn reference(&mut self, name: &Name, work: &mut impl WorkSink) {
        let current = self.functions.len() - 1;
        work.visit(Work::Names, 1);
        if let Some(&(function, id)) = self.scope.innermost(name)
            && function != current
        {
            self.captured[id] = true;
        }
    }

    fn mutate(&mut self, name: &Name) {
        if let Some(&(_, id)) = self.scope.innermost(name) {
            self.mutated[id] = true;
        }
    }

    fn into_modes(self) -> Vec<CaptureMode> {
        self.captured
            .into_iter()
            .zip(self.mutated)
            .map(|(cap, mut_)| match (cap, mut_) {
                (false, _) => CaptureMode::None,
                (true, false) => CaptureMode::Value,
                (true, true) => CaptureMode::Cell,
            })
            .collect()
    }
}

struct Parser<'a, 'f, W: WorkSink> {
    lexer: Lexer<'a>,
    /// The fuel of the call that compiles, which each token read spends.
    fuel: &'f mut Fuel,
    token: Token,
    /// The line of `token`.
    line: u32,
    /// The line of the token before `token`.
    last_line: u32,
    /// The source text of `token`, which syntax errors show.
    text: &'a [u8],
    ahead: Option<(Token, u32, &'a [u8])>,
    depth: u32,
    max_depth: u32,
    max_depth_seen: u32,
    limit_events: Vec<LimitEvent>,
    records: bool,
    stack_guard: StackGuard,
    /// Bytes of tree the parser may still build.
    budget: usize,
    captures: CaptureTracker,
    work: W,
}

/// The bytes a node is counted as.
const NODE: usize = 64;

/// The fuel each token costs, spent as the lexer reads it: lexing, parsing and compiling take some 60 to 260 ns a token
/// whatever its length (the dearest are new names and strings, which the heap interns, and chains of fields and
/// operators), where the quarter fuel a byte that a source pays besides covers only reading its bytes. Eight keeps the
/// dearest source in `examples/compile_price.rs` within the ~35 ns a fuel the audit allows.
pub const TOKEN_FUEL: u64 = 8;

#[derive(Debug)]
pub struct ParsedChunk {
    pub block: Block,
    /// Capture modes in compiler declaration order.
    pub captured: Vec<CaptureMode>,
    pub end_line: u32,
    /// How much of the budget the tree took.
    pub size: usize,
    /// Peak parser nesting depth reached while parsing this chunk.
    pub max_depth: u32,
    /// Peak byte length of any identifier or string literal scanned in this chunk.
    pub max_string: usize,
    /// Ordered compile-time limit frontier (Phase-1 lex/parse steps, extended by Phase-2 check steps).
    /// Populated only by [`crate::parse_and_check`] for ahead-of-time compilation; empty on runtime parses.
    pub limit_events: Vec<LimitEvent>,
}

/// Parses a chunk and resolves the locals captured by nested functions.
pub fn parse(
    source: &[u8],
    max_depth: u32,
    max_string: usize,
    budget: usize,
    fuel: &mut Fuel,
) -> Parse<ParsedChunk> {
    parse_with_work(source, max_depth, max_string, budget, fuel, NoWork)
}

/// Parses a chunk, reporting token and scope-lookup work units to `work`.
pub fn parse_with_work<W: WorkSink>(
    source: &[u8],
    max_depth: u32,
    max_string: usize,
    budget: usize,
    fuel: &mut Fuel,
    work: W,
) -> Parse<ParsedChunk> {
    parse_with_work_and_stack_guard(source, max_depth, max_string, budget, fuel, work, None)
}

/// Parses a chunk with optional native stack-floor protection at every recursive parser entry.
pub fn parse_with_work_and_stack_guard<W: WorkSink>(
    source: &[u8],
    max_depth: u32,
    max_string: usize,
    budget: usize,
    fuel: &mut Fuel,
    work: W,
    stack_guard: StackGuard,
) -> Parse<ParsedChunk> {
    parse_recording(
        source,
        max_depth,
        max_string,
        budget,
        fuel,
        work,
        stack_guard,
        false,
    )
}

/// Parses a chunk with optional stack-floor protection and opt-in [`ParsedChunk::limit_events`] recording.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_recording<W: WorkSink>(
    source: &[u8],
    max_depth: u32,
    max_string: usize,
    budget: usize,
    fuel: &mut Fuel,
    mut work: W,
    stack_guard: StackGuard,
    records: bool,
) -> Parse<ParsedChunk> {
    let mut lexer = Lexer::new(source, max_string);
    lexer.records = records;
    let token = read_token(&mut lexer, fuel, &mut work)?;
    let line = lexer.line;
    let text = lexer.text();
    let mut limit_events = Vec::new();
    if records {
        push_string_events(&mut limit_events, &mut lexer);
    }
    let mut parser = Parser {
        lexer,
        fuel,
        token,
        line,
        last_line: line,
        text,
        ahead: None,
        depth: 0,
        max_depth,
        max_depth_seen: 0,
        limit_events,
        records,
        stack_guard,
        budget,
        captures: CaptureTracker::new(),
        work,
    };
    let block = parser.block_contents()?;
    parser.captures.end_function(&mut parser.work);
    if parser.token != Token::Eof {
        return Err(parser.error_near("'<eof>' expected"));
    }
    Ok(ParsedChunk {
        block,
        captured: parser.captures.into_modes(),
        end_line: parser.line,
        size: budget - parser.budget,
        max_depth: parser.max_depth_seen,
        max_string: parser.lexer.max_string_seen,
        limit_events: parser.limit_events,
    })
}

fn push_string_events(events: &mut Vec<LimitEvent>, lexer: &mut Lexer<'_>) {
    for (len, line) in lexer.take_string_events() {
        match events.last_mut() {
            Some(LimitEvent::StringLen {
                len: prev,
                line: prev_line,
            }) if *prev_line == line => *prev = len,
            _ => events.push(LimitEvent::StringLen { len, line }),
        }
    }
}

/// The next token, its price paid before the lexer reads it: a source that the call cannot pay for stops being read
/// at the token that cannot be paid.
fn read_token(lexer: &mut Lexer<'_>, fuel: &mut Fuel, work: &mut impl WorkSink) -> Parse<Token> {
    fuel.spend(TOKEN_FUEL)?;
    Ok(lexer.next_token(work)?)
}

fn binary_op(token: &Token) -> Option<(BinOp, u8, u8)> {
    Some(match token {
        Token::Or => (BinOp::Or, 1, 1),
        Token::And => (BinOp::And, 2, 2),
        Token::Less => (BinOp::Lt, 3, 3),
        Token::Greater => (BinOp::Gt, 3, 3),
        Token::LessEqual => (BinOp::Le, 3, 3),
        Token::GreaterEqual => (BinOp::Ge, 3, 3),
        Token::NotEqual => (BinOp::Ne, 3, 3),
        Token::Equal => (BinOp::Eq, 3, 3),
        Token::Concat => (BinOp::Concat, 5, 4),
        Token::Plus => (BinOp::Add, 6, 6),
        Token::Minus => (BinOp::Sub, 6, 6),
        Token::Star => (BinOp::Mul, 7, 7),
        Token::Slash => (BinOp::Div, 7, 7),
        Token::Percent => (BinOp::Mod, 7, 7),
        Token::Caret => (BinOp::Pow, 10, 9),
        _ => return None,
    })
}

const UNARY_PRIORITY: u8 = 8;

impl<W: WorkSink> Parser<'_, '_, W> {
    fn advance(&mut self) -> Parse<()> {
        self.last_line = self.line;
        match self.ahead.take() {
            Some((token, line, text)) => {
                self.token = token;
                self.line = line;
                self.text = text;
            }
            None => {
                self.token = read_token(&mut self.lexer, self.fuel, &mut self.work)?;
                if self.records {
                    push_string_events(&mut self.limit_events, &mut self.lexer);
                }
                self.line = self.lexer.line;
                self.text = self.lexer.text();
            }
        }
        Ok(())
    }

    fn peek(&mut self) -> Parse<&Token> {
        if self.ahead.is_none() {
            let token = read_token(&mut self.lexer, self.fuel, &mut self.work)?;
            if self.records {
                push_string_events(&mut self.limit_events, &mut self.lexer);
            }
            self.ahead = Some((token, self.lexer.line, self.lexer.text()));
        }
        Ok(&self.ahead.as_ref().expect("a token ahead").0)
    }

    fn error_near(&self, message: &str) -> ParseError {
        ParseError::Syntax(SyntaxError {
            line: self.line,
            message: format!("{message} near '{}'", self.near()),
        })
    }

    /// The current token as LuaJIT's messages show it: a name or a number as written, a quoted string within its
    /// quotes with its escapes decoded, a long string as written.
    fn near(&self) -> String {
        match &self.token {
            Token::Eof => "<eof>".into(),
            Token::String(s) => match self.text.first() {
                Some(&quote @ (b'"' | b'\'')) => {
                    let mut text = vec![quote];
                    text.extend_from_slice(&s[..s.len().min(64)]);
                    text.push(quote);
                    shown(&text)
                }
                _ => shown(self.text),
            },
            _ => shown(self.text),
        }
    }

    fn expect(&mut self, token: Token, what: &str) -> Parse<()> {
        if self.token != token {
            return Err(self.error_near(&format!("'{what}' expected")));
        }
        self.advance()
    }

    /// Expects the closing token of a construct opened at `line`.
    fn expect_match(&mut self, token: Token, what: &str, opener: &str, line: u32) -> Parse<()> {
        if self.token == token {
            return self.advance();
        }
        if line == self.line {
            Err(self.error_near(&format!("'{what}' expected")))
        } else {
            Err(self.error_near(&format!(
                "'{what}' expected (to close '{opener}' at line {line})"
            )))
        }
    }

    fn name(&mut self) -> Parse<Name> {
        match std::mem::replace(&mut self.token, Token::Eof) {
            Token::Name(n) => {
                self.charge(n.len())?;
                self.advance()?;
                Ok(n)
            }
            other => {
                self.token = other;
                Err(self.error_near("'<name>' expected"))
            }
        }
    }

    fn charge(&mut self, bytes: usize) -> Parse<()> {
        self.budget = self
            .budget
            .checked_sub(bytes + NODE)
            .ok_or(ParseError::Limit(Limit::Memory))?;
        Ok(())
    }

    fn enter(&mut self) -> Parse<()> {
        self.depth += 1;
        if self.depth > self.max_depth_seen {
            self.max_depth_seen = self.depth;
            if self.records {
                let line = self.depth_line();
                match self.limit_events.last_mut() {
                    Some(LimitEvent::SyntaxDepth {
                        depth: prev,
                        line: prev_line,
                    }) if *prev_line == line => *prev = self.depth,
                    _ => self.limit_events.push(LimitEvent::SyntaxDepth {
                        depth: self.depth,
                        line,
                    }),
                }
            }
        }
        if self.depth > self.max_depth {
            return Err(ParseError::Syntax(SyntaxError {
                line: self.depth_line(),
                message: "chunk has too many syntax levels".into(),
            }));
        }
        if let Some((floor, below)) = self.stack_guard
            && below(floor)
        {
            return Err(ParseError::StackOverflow);
        }
        Ok(())
    }

    fn depth_line(&self) -> u32 {
        self.line
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn block_ends(&self) -> bool {
        matches!(
            self.token,
            Token::Eof | Token::End | Token::Else | Token::Elseif | Token::Until
        )
    }

    fn block(&mut self) -> Parse<Block> {
        self.captures.begin_block();
        let block = self.block_contents()?;
        self.captures.end_block(&mut self.work);
        Ok(block)
    }

    fn block_contents(&mut self) -> Parse<Block> {
        self.enter()?;
        let mut block = Block::default();
        loop {
            while self.token == Token::Semicolon {
                self.advance()?;
            }
            if self.block_ends() {
                break;
            }
            if self.token == Token::Return {
                let line = self.line;
                self.advance()?;
                let values = if self.block_ends() || self.token == Token::Semicolon {
                    Vec::new()
                } else {
                    self.expr_list()?
                };
                while self.token == Token::Semicolon {
                    self.advance()?;
                }
                // What closes the block comes next: whoever opened it says what was expected otherwise.
                block.ret = Some((values, line));
                break;
            }
            let statement = self.statement()?;
            let last = matches!(statement, Statement::Break { .. });
            block.statements.push(statement);
            // In Lua 5.1, as LuaJIT keeps it, `break` ends its block as `return` does.
            if last {
                while self.token == Token::Semicolon {
                    self.advance()?;
                }
                break;
            }
        }
        self.leave();
        Ok(block)
    }

    fn statement(&mut self) -> Parse<Statement> {
        self.charge(0)?;
        let line = self.line;
        // `goto` is a keyword only before a name, as in LuaJIT: `goto = 1` assigns a variable.
        let is_goto = matches!(&self.token, Token::Name(n) if **n == *b"goto")
            && matches!(self.peek()?, Token::Name(_));
        match self.token {
            Token::If => self.if_statement(line),
            Token::While => {
                self.advance()?;
                let condition = self.expr()?;
                self.expect(Token::Do, "do")?;
                let body = self.block()?;
                self.expect_match(Token::End, "end", "while", line)?;
                Ok(Statement::While { condition, body })
            }
            Token::Do => {
                self.advance()?;
                let body = self.block()?;
                self.expect_match(Token::End, "end", "do", line)?;
                Ok(Statement::Do(body))
            }
            Token::For => self.for_statement(line),
            Token::Repeat => {
                self.advance()?;
                self.captures.begin_block();
                let body = self.block_contents()?;
                self.expect_match(Token::Until, "until", "repeat", line)?;
                let condition = self.expr()?;
                self.captures.end_block(&mut self.work);
                Ok(Statement::Repeat { body, condition })
            }
            Token::Function => {
                self.advance()?;
                let root = self.name()?;
                self.captures.reference(&root, &mut self.work);
                let mut target = Expr {
                    kind: ExprKind::Name(root),
                    line,
                };
                let mut method = false;
                while !method && matches!(self.token, Token::Dot | Token::Colon) {
                    method = self.token == Token::Colon;
                    self.advance()?;
                    let key_line = self.line;
                    let key = self.name()?;
                    let key = Expr {
                        kind: ExprKind::String(key),
                        line: key_line,
                    };
                    target = Expr {
                        kind: ExprKind::Index(Box::new(target), Box::new(key)),
                        line,
                    };
                }
                let body = self.function_body(method, line)?;
                if let ExprKind::Name(name) = &target.kind {
                    self.captures.mutate(name);
                }
                let value = Expr {
                    kind: ExprKind::Function(Box::new(body)),
                    line,
                };
                Ok(Statement::Assign {
                    targets: vec![target],
                    values: vec![value],
                    line,
                })
            }
            Token::Local => {
                self.advance()?;
                if self.token == Token::Function {
                    self.advance()?;
                    let name = self.name()?;
                    let id = self.captures.declare(&name, &mut self.work);
                    let body = self.function_body(false, line)?;
                    if self.captures.is_captured(id) {
                        // A self-referential local function captures its binding before assignment.
                        self.captures.mark_mutated(id);
                    }
                    return Ok(Statement::LocalFunction {
                        name,
                        body: Box::new(body),
                        decl: id as u32,
                    });
                }
                let mut names = vec![self.name()?];
                while self.token == Token::Comma {
                    self.advance()?;
                    names.push(self.name()?);
                }
                let values = if self.token == Token::Assign {
                    self.advance()?;
                    self.expr_list()?
                } else {
                    Vec::new()
                };
                let first_decl = self.captures.next_id();
                for name in &names {
                    self.captures.declare(name, &mut self.work);
                }
                Ok(Statement::Local {
                    names,
                    values,
                    line,
                    first_decl,
                })
            }
            Token::DoubleColon => {
                self.advance()?;
                let name = self.name()?;
                self.expect(Token::DoubleColon, "::")?;
                Ok(Statement::Label { name, line })
            }
            Token::Break => {
                self.advance()?;
                Ok(Statement::Break { line })
            }
            Token::Name(_) if is_goto => {
                self.advance()?;
                let label = self.name()?;
                Ok(Statement::Goto { label, line })
            }
            _ => self.expression_statement(line),
        }
    }

    fn if_statement(&mut self, line: u32) -> Parse<Statement> {
        let mut arms = Vec::new();
        let mut otherwise = None;
        self.advance()?;
        let condition = self.expr()?;
        self.expect(Token::Then, "then")?;
        arms.push((condition, self.block()?));
        loop {
            match self.token {
                Token::Elseif => {
                    self.advance()?;
                    let condition = self.expr()?;
                    self.expect(Token::Then, "then")?;
                    arms.push((condition, self.block()?));
                }
                Token::Else => {
                    self.advance()?;
                    otherwise = Some(self.block()?);
                    self.expect_match(Token::End, "end", "if", line)?;
                    break;
                }
                _ => {
                    self.expect_match(Token::End, "end", "if", line)?;
                    break;
                }
            }
        }
        Ok(Statement::If { arms, otherwise })
    }

    fn for_statement(&mut self, line: u32) -> Parse<Statement> {
        self.advance()?;
        let first = self.name()?;
        match self.token {
            Token::Assign => {
                self.advance()?;
                let start = self.expr()?;
                self.expect(Token::Comma, ",")?;
                let limit = self.expr()?;
                let step = if self.token == Token::Comma {
                    self.advance()?;
                    Some(self.expr()?)
                } else {
                    None
                };
                self.expect(Token::Do, "do")?;
                self.captures.begin_block();
                let decl = self.captures.declare(&first, &mut self.work) as u32;
                let body = self.block()?;
                self.captures.end_block(&mut self.work);
                self.expect_match(Token::End, "end", "for", line)?;
                Ok(Statement::NumericFor {
                    var: first,
                    start,
                    limit,
                    step,
                    body,
                    line,
                    decl,
                })
            }
            Token::Comma | Token::In => {
                let mut names = vec![first];
                while self.token == Token::Comma {
                    self.advance()?;
                    names.push(self.name()?);
                }
                self.expect(Token::In, "in")?;
                let call_line = self.line;
                let values = self.expr_list()?;
                self.expect(Token::Do, "do")?;
                self.captures.begin_block();
                let first_decl = self.captures.next_id();
                for name in &names {
                    self.captures.declare(name, &mut self.work);
                }
                let body = self.block()?;
                self.captures.end_block(&mut self.work);
                self.expect_match(Token::End, "end", "for", line)?;
                Ok(Statement::GenericFor {
                    names,
                    values,
                    body,
                    line,
                    call_line,
                    first_decl,
                })
            }
            _ => Err(self.error_near("'=' or 'in' expected")),
        }
    }

    /// A call, or an assignment: as in LuaJIT, each target must be a variable when the token after it is read, and
    /// a variable not followed by `,` wants `=`.
    fn expression_statement(&mut self, line: u32) -> Parse<Statement> {
        let first = self.suffixed_expr()?;
        if matches!(first.kind, ExprKind::Call(..) | ExprKind::Method(..)) {
            return Ok(Statement::Call(first));
        }
        let mut targets = vec![first];
        loop {
            let target = targets.last().expect("a target");
            if !matches!(target.kind, ExprKind::Name(_) | ExprKind::Index(..)) {
                return Err(self.error_near("syntax error"));
            }
            if self.token != Token::Comma {
                break;
            }
            self.advance()?;
            targets.push(self.suffixed_expr()?);
        }
        self.expect(Token::Assign, "=")?;
        for target in &targets {
            if let ExprKind::Name(name) = &target.kind {
                self.captures.mutate(name);
            }
        }
        let values = self.expr_list()?;
        Ok(Statement::Assign {
            targets,
            values,
            line,
        })
    }

    fn function_body(&mut self, method: bool, line: u32) -> Parse<FunctionBody> {
        self.enter()?;
        let mut params: Vec<Name> = Vec::new();
        if method {
            params.push(b"self".as_slice().into());
        }
        let mut vararg = false;
        self.expect(Token::LeftParen, "(")?;
        if self.token != Token::RightParen {
            loop {
                match self.token {
                    Token::Dots => {
                        self.advance()?;
                        vararg = true;
                        break;
                    }
                    Token::Name(_) => params.push(self.name()?),
                    _ => return Err(self.error_near("'<name>' expected")),
                }
                if self.token != Token::Comma {
                    break;
                }
                self.advance()?;
            }
        }
        self.expect(Token::RightParen, ")")?;
        let first_decl = self.captures.next_id();
        self.captures.begin_function(&params, &mut self.work);
        let body = self.block_contents()?;
        self.captures.end_function(&mut self.work);
        let end_line = self.line;
        self.expect_match(Token::End, "end", "function", line)?;
        self.leave();
        Ok(FunctionBody {
            params,
            vararg,
            body,
            line,
            end_line,
            first_decl,
        })
    }

    fn expr_list(&mut self) -> Parse<Vec<Expr>> {
        let mut list = vec![self.expr()?];
        while self.token == Token::Comma {
            self.advance()?;
            list.push(self.expr()?);
        }
        Ok(list)
    }

    fn expr(&mut self) -> Parse<Expr> {
        self.subexpr(0)
    }

    fn subexpr(&mut self, limit: u8) -> Parse<Expr> {
        self.enter()?;
        self.charge(0)?;
        let line = self.line;
        let unary = match self.token {
            Token::Not => Some(UnOp::Not),
            Token::Minus => Some(UnOp::Neg),
            Token::Hash => Some(UnOp::Len),
            _ => None,
        };
        let mut left = if let Some(op) = unary {
            self.advance()?;
            let operand = self.subexpr(UNARY_PRIORITY)?;
            Expr {
                kind: ExprKind::Unary(op, Box::new(operand)),
                line,
            }
        } else {
            self.simple_expr()?
        };
        while let Some((op, left_priority, right_priority)) = binary_op(&self.token) {
            if left_priority <= limit {
                break;
            }
            let op_line = self.line;
            self.advance()?;
            self.charge(0)?;
            let right = self.subexpr(right_priority)?;
            left = Expr {
                kind: ExprKind::Binary(op, Box::new(left), Box::new(right)),
                line: op_line,
            };
        }
        self.leave();
        Ok(left)
    }

    fn simple_expr(&mut self) -> Parse<Expr> {
        let line = self.line;
        let kind = match &self.token {
            Token::Number(n) => ExprKind::Number(*n),
            Token::String(_) => {
                let Token::String(s) = std::mem::replace(&mut self.token, Token::Eof) else {
                    unreachable!()
                };
                self.charge(s.len())?;
                ExprKind::String(s)
            }
            Token::Nil => ExprKind::Nil,
            Token::True => ExprKind::True,
            Token::False => ExprKind::False,
            Token::Dots => ExprKind::Dots,
            Token::LeftBrace => return self.table(),
            Token::Function => {
                self.advance()?;
                let body = self.function_body(false, line)?;
                return Ok(Expr {
                    kind: ExprKind::Function(Box::new(body)),
                    line,
                });
            }
            _ => return self.suffixed_expr(),
        };
        self.advance()?;
        Ok(Expr { kind, line })
    }

    fn primary_expr(&mut self) -> Parse<Expr> {
        let line = self.line;
        match self.token {
            Token::Name(_) => {
                let name = self.name()?;
                self.captures.reference(&name, &mut self.work);
                Ok(Expr {
                    kind: ExprKind::Name(name),
                    line,
                })
            }
            Token::LeftParen => {
                self.advance()?;
                let inner = self.expr()?;
                self.expect_match(Token::RightParen, ")", "(", line)?;
                Ok(Expr {
                    kind: ExprKind::Paren(Box::new(inner)),
                    line,
                })
            }
            _ => Err(self.error_near("unexpected symbol")),
        }
    }

    fn suffixed_expr(&mut self) -> Parse<Expr> {
        let mut expr = self.primary_expr()?;
        loop {
            self.charge(0)?;
            let line = self.line;
            match self.token {
                Token::Dot => {
                    self.advance()?;
                    let key_line = self.line;
                    let key = Expr {
                        kind: ExprKind::String(self.name()?),
                        line: key_line,
                    };
                    expr = Expr {
                        kind: ExprKind::Index(Box::new(expr), Box::new(key)),
                        line,
                    };
                }
                Token::LeftBracket => {
                    self.advance()?;
                    let key = self.expr()?;
                    self.expect(Token::RightBracket, "]")?;
                    expr = Expr {
                        kind: ExprKind::Index(Box::new(expr), Box::new(key)),
                        line,
                    };
                }
                Token::Colon => {
                    self.advance()?;
                    let name = self.name()?;
                    let args = self.call_args()?;
                    expr = Expr {
                        kind: ExprKind::Method(Box::new(expr), name, args),
                        line,
                    };
                }
                Token::LeftParen | Token::String(_) | Token::LeftBrace => {
                    let args = self.call_args()?;
                    expr = Expr {
                        kind: ExprKind::Call(Box::new(expr), args),
                        line,
                    };
                }
                _ => return Ok(expr),
            }
        }
    }

    fn call_args(&mut self) -> Parse<Vec<Expr>> {
        let line = self.line;
        match self.token {
            Token::String(_) => {
                let Token::String(s) = std::mem::replace(&mut self.token, Token::Eof) else {
                    unreachable!()
                };
                self.charge(s.len())?;
                self.advance()?;
                Ok(vec![Expr {
                    kind: ExprKind::String(s),
                    line,
                }])
            }
            Token::LeftBrace => Ok(vec![self.table()?]),
            Token::LeftParen => {
                if line != self.last_line {
                    return Err(self.error_near("ambiguous syntax (function call x new statement)"));
                }
                self.advance()?;
                let args = if self.token == Token::RightParen {
                    Vec::new()
                } else {
                    self.expr_list()?
                };
                self.expect_match(Token::RightParen, ")", "(", line)?;
                Ok(args)
            }
            _ => Err(self.error_near("function arguments expected")),
        }
    }

    fn table(&mut self) -> Parse<Expr> {
        self.enter()?;
        let line = self.line;
        self.expect(Token::LeftBrace, "{")?;
        let mut fields = Vec::new();
        while self.token != Token::RightBrace {
            self.charge(0)?;
            let keyed_name = matches!(self.token, Token::Name(_)) && *self.peek()? == Token::Assign;
            let field = match self.token {
                Token::LeftBracket => {
                    self.advance()?;
                    let key = self.expr()?;
                    self.expect(Token::RightBracket, "]")?;
                    self.expect(Token::Assign, "=")?;
                    Field::Keyed(key, self.expr()?)
                }
                Token::Name(_) if keyed_name => {
                    let key_line = self.line;
                    let key = Expr {
                        kind: ExprKind::String(self.name()?),
                        line: key_line,
                    };
                    self.advance()?;
                    Field::Keyed(key, self.expr()?)
                }
                _ => Field::Positional(self.expr()?),
            };
            fields.push(field);
            match self.token {
                Token::Comma | Token::Semicolon => self.advance()?,
                _ => break,
            }
        }
        self.expect_match(Token::RightBrace, "}", "{", line)?;
        self.leave();
        Ok(Expr {
            kind: ExprKind::Table(fields),
            line,
        })
    }
}
