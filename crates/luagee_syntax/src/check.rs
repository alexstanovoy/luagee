//! Single-pass static validation of a parsed Lua chunk, enforcing the same semantic rules, limits, and error
//! wording as `luagee`'s bytecode compiler without constructing an interpreter or parsing twice.
//!
//! One intentional exception exists for extreme functions with more than `65,280` distinct constants or more than
//! `65,536` field and global accesses: in the bytecode compiler, constants past the inline-constant range
//! (`0..65,280`) are materialized into a temporary register on demand, and once the `65,536`-entry inline-cache
//! site table is exhausted a captured table field access likewise copies the table into a temporary register,
//! whereas this validator avoids duplicating the interpreter's constant-table and inline-cache tables.

use std::collections::{BTreeMap, BTreeSet};

use luagee_core::fuel::{compile_capture, compile_goto_propagate};
use luagee_core::work::NoWork;
use luagee_core::{Fuel, Limit, Limits, shown};

use crate::ast::{BinOp, Block, Expr, ExprKind, Field, FunctionBody, Name, Statement, UnOp};
use crate::lexer::SyntaxError;
use crate::parser::{
    CaptureMode, LimitEvent, ParseError, ParsedChunk, StackGuard, parse_recording,
};
use crate::scope::ScopeIndex;

/// The registers a function may use (Lua 5.1's limit is 250).
pub const MAX_REGISTERS: u32 = 250;
/// The locals a function may have active at once (LuaJIT's and Lua 5.1's limit).
pub const MAX_LOCALS: usize = 200;
/// Values a table constructor flushes at once, matching `luagee::compiler`.
const FIELDS_PER_FLUSH: u32 = 50;

/// Result of parsing and statically validating a chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    /// Source starts with `0x1b` (bytecode, disallowed in sandbox).
    Bytecode,
    /// Syntax or semantic validation error with line and LuaJIT-compatible wording.
    Syntax(SyntaxError),
    /// Hard resource limit hit during parsing (memory or fuel).
    Limit(Limit),
    /// Native stack floor reached during recursive parsing or validation.
    StackOverflow,
}

impl From<ParseError> for CheckError {
    fn from(error: ParseError) -> Self {
        match error {
            ParseError::Syntax(syntax) => CheckError::Syntax(syntax),
            ParseError::Limit(limit) => CheckError::Limit(limit),
            ParseError::StackOverflow => CheckError::StackOverflow,
        }
    }
}

impl From<SyntaxError> for CheckError {
    fn from(syntax: SyntaxError) -> Self {
        CheckError::Syntax(syntax)
    }
}

impl CheckError {
    /// Formats a syntax or bytecode error with the chunk's short name, matching `luagee`'s exact message strings.
    /// Returns `None` for `CheckError::Limit`.
    #[must_use]
    pub fn format_for_chunk(&self, chunk: &str) -> Option<(u32, String)> {
        match self {
            CheckError::Bytecode => Some((
                0,
                format!("{chunk}: cannot load bytecode: only source text is accepted"),
            )),
            CheckError::Syntax(error) => Some((
                error.line,
                format!("{chunk}:{}: {}", error.line, error.message),
            )),
            CheckError::Limit(_) | CheckError::StackOverflow => None,
        }
    }
}

/// Parses and validates `source` in a single pass under `limits` and `fuel`, returning the AST, capture metadata,
/// and ordered compile-time limit frontier on success. Token, upvalue-capture, and `goto`-propagation work are
/// charged directly against `fuel`.
pub fn parse_and_check(
    source: &[u8],
    limits: &Limits,
    fuel: &mut Fuel,
) -> Result<ParsedChunk, CheckError> {
    check_recording(source, limits, fuel, None, true)
}

/// Parses and validates `source` with optional native stack-floor protection at every recursive
/// parser and semantic checker entry, without recording compile-time limit frontiers.
pub fn parse_and_check_with_stack_guard(
    source: &[u8],
    limits: &Limits,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
) -> Result<ParsedChunk, CheckError> {
    check_recording(source, limits, fuel, stack_guard, false)
}

fn check_recording(
    source: &[u8],
    limits: &Limits,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
    records: bool,
) -> Result<ParsedChunk, CheckError> {
    if source.first() == Some(&0x1b) {
        return Err(CheckError::Bytecode);
    }
    let mut chunk = parse_recording(
        source,
        limits.syntax_depth,
        limits.string_length,
        limits.memory,
        fuel,
        NoWork,
        stack_guard,
        records,
    )?;
    let check_events = validate_inner(
        &chunk,
        limits.syntax_depth,
        limits.function_upvalues,
        fuel,
        stack_guard,
        chunk.max_depth,
        records,
    )?;
    if records {
        chunk.limit_events.extend(check_events);
    }
    Ok(chunk)
}

/// Validates all compile-time semantic rules and limits on an already-parsed chunk, charging upvalue-capture and
/// `goto`-propagation fuel against `fuel`.
pub fn validate(
    chunk: &ParsedChunk,
    max_depth: u32,
    max_upvalues: u8,
    fuel: &mut Fuel,
) -> Result<(), CheckError> {
    validate_with_stack_guard(chunk, max_depth, max_upvalues, fuel, None)
}

/// Validates a parsed chunk with optional native stack-floor protection.
pub fn validate_with_stack_guard(
    chunk: &ParsedChunk,
    max_depth: u32,
    max_upvalues: u8,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
) -> Result<(), CheckError> {
    validate_inner(chunk, max_depth, max_upvalues, fuel, stack_guard, 0, false).map(|_| ())
}

fn validate_inner(
    chunk: &ParsedChunk,
    max_depth: u32,
    max_upvalues: u8,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
    initial_syntax_depth: u32,
    records: bool,
) -> Result<Vec<LimitEvent>, CheckError> {
    let mut checker = Checker {
        functions: Vec::new(),
        scope: ScopeIndex::new(),
        captured: &chunk.captured,
        declared: 0,
        depth: 0,
        max_depth,
        max_upvalues: usize::from(max_upvalues),
        max_syntax_depth_seen: initial_syntax_depth,
        max_upvalues_seen: 0,
        limit_events: Vec::new(),
        records,
        stack_guard,
        goto_order: 0,
        fuel,
    };
    checker.function(&[], true, &chunk.block, 0)?;
    debug_assert_eq!(
        checker.declared,
        checker.captured.len(),
        "capture tracker matched every declaration"
    );
    Ok(checker.limit_events)
}

struct LocalVar {
    name: Name,
    register: u8,
    capture: CaptureMode,
}

struct PendingGoto {
    order: usize,
    active: usize,
    line: u32,
}

struct BlockState {
    active: usize,
    free: u32,
    is_loop: bool,
    is_repeat: bool,
    labels: BTreeSet<Name>,
    gotos: BTreeMap<Name, Vec<PendingGoto>>,
}

struct FunctionState {
    upvalues: BTreeSet<Name>,
    locals: Vec<LocalVar>,
    blocks: Vec<BlockState>,
    free: u32,
    line: u32,
    defined: u32,
    vararg: bool,
}

impl FunctionState {
    fn new(vararg: bool, line: u32) -> Self {
        Self {
            upvalues: BTreeSet::new(),
            locals: Vec::new(),
            blocks: Vec::new(),
            free: 0,
            line,
            defined: line,
            vararg,
        }
    }
}

#[derive(Clone, Copy)]
enum Var {
    Local(u8, bool),
    Upvalue(bool),
    Global,
}

#[derive(Clone, Copy)]
enum Want {
    Fixed(u8),
    All,
}

#[derive(Clone, Copy)]
enum KeyKind {
    Const,
    Reg(u8),
}

struct Checker<'c, 'f> {
    functions: Vec<FunctionState>,
    scope: ScopeIndex<(usize, usize)>,
    captured: &'c [CaptureMode],
    declared: usize,
    depth: u32,
    max_depth: u32,
    max_upvalues: usize,
    max_syntax_depth_seen: u32,
    max_upvalues_seen: u8,
    limit_events: Vec<LimitEvent>,
    records: bool,
    stack_guard: StackGuard,
    goto_order: usize,
    fuel: &'f mut Fuel,
}

fn is_arith(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow
    )
}

fn is_constant(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Nil
        | ExprKind::True
        | ExprKind::False
        | ExprKind::Number(_)
        | ExprKind::String(_) => true,
        ExprKind::Unary(UnOp::Neg, inner) => matches!(inner.kind, ExprKind::Number(_)),
        _ => false,
    }
}

impl Checker<'_, '_> {
    fn f(&mut self) -> &mut FunctionState {
        self.functions.last_mut().expect("a function being checked")
    }

    fn syntax(&self, line: u32, message: impl Into<String>) -> CheckError {
        CheckError::Syntax(SyntaxError {
            line,
            message: message.into(),
        })
    }

    fn enter(&mut self) -> Result<(), CheckError> {
        self.depth += 1;
        if self.depth > self.max_depth.saturating_mul(2) {
            return Err(CheckError::Syntax(SyntaxError {
                line: self.functions.last().map_or(0, |f| f.line),
                message: "chunk has too many syntax levels".into(),
            }));
        }
        if let Some((floor, below)) = self.stack_guard
            && below(floor)
        {
            return Err(CheckError::StackOverflow);
        }
        let effective = self.depth.div_ceil(2);
        if effective > self.max_syntax_depth_seen {
            self.max_syntax_depth_seen = effective;
            if self.records {
                let line = self.functions.last().map_or(0, |f| f.line);
                if let Some(LimitEvent::SyntaxDepth {
                    depth: prev,
                    line: prev_line,
                }) = self.limit_events.last_mut()
                    && *prev_line == line
                {
                    *prev = effective;
                } else {
                    self.limit_events.push(LimitEvent::SyntaxDepth {
                        depth: effective,
                        line,
                    });
                }
            }
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn alloc(&mut self, count: u32) -> Result<u8, CheckError> {
        let line = self.f().line;
        let f = self.f();
        let first = f.free;
        f.free += count;
        if f.free > MAX_REGISTERS {
            return Err(self.syntax(line, "function or expression too complex"));
        }
        Ok(first as u8)
    }

    fn free(&mut self) -> u32 {
        self.f().free
    }

    fn set_free(&mut self, free: u32) {
        self.f().free = free;
    }

    fn limit(&self, function: usize, limit: usize, what: &str) -> CheckError {
        let line = self.functions.last().expect("a function").line;
        let message = match self.functions[function].defined {
            0 => format!("main function has more than {limit} {what}"),
            defined => format!("function at line {defined} has more than {limit} {what}"),
        };
        self.syntax(line, message)
    }

    fn declare_local(&mut self, name: &Name, register: u8) -> Result<bool, CheckError> {
        let capture = self.captured[self.declared];
        self.declared += 1;
        if self.f().locals.len() >= MAX_LOCALS {
            return Err(self.limit(self.functions.len() - 1, MAX_LOCALS, "local variables"));
        }
        let function = self.functions.len() - 1;
        let f = self.f();
        let position = f.locals.len();
        let captured = capture != CaptureMode::None;
        f.locals.push(LocalVar {
            name: name.clone(),
            register,
            capture,
        });
        self.scope.declare(name, (function, position), &mut NoWork);
        Ok(captured)
    }

    fn resolve(&mut self, name: &Name) -> Result<Var, CheckError> {
        let current = self.functions.len() - 1;
        match self.scope.innermost(name).copied() {
            Some((function, position)) if function == current => {
                let local = &self.functions[current].locals[position];
                Ok(Var::Local(
                    local.register,
                    local.capture != CaptureMode::None,
                ))
            }
            Some((owner, position)) => {
                let is_cell = self.functions[owner].locals[position].capture == CaptureMode::Cell;
                self.upvalue(current, owner, name)?;
                Ok(Var::Upvalue(is_cell))
            }
            None => Ok(Var::Global),
        }
    }

    fn upvalue(&mut self, function: usize, owner: usize, name: &Name) -> Result<(), CheckError> {
        debug_assert!(owner < function);
        if self.functions[function].upvalues.contains(name) {
            return Ok(());
        }
        let parent = function - 1;
        if owner != parent {
            self.upvalue(parent, owner, name)?;
        }
        if self.functions[function].upvalues.len() >= self.max_upvalues {
            return Err(self.limit(function, self.max_upvalues, "upvalues"));
        }
        let next_count = (self.functions[function].upvalues.len() + 1) as u8;
        if next_count > self.max_upvalues_seen {
            self.max_upvalues_seen = next_count;
            if self.records {
                let line = self.functions.last().expect("a function").line;
                let defined = self.functions[function].defined;
                if let Some(LimitEvent::Upvalues {
                    count: prev,
                    line: prev_line,
                    defined: prev_defined,
                }) = self.limit_events.last_mut()
                    && *prev_line == line
                    && *prev_defined == defined
                {
                    *prev = next_count;
                } else {
                    self.limit_events.push(LimitEvent::Upvalues {
                        count: next_count,
                        line,
                        defined,
                    });
                }
            }
        }
        self.fuel
            .spend(compile_capture())
            .map_err(CheckError::Limit)?;
        self.functions[function].upvalues.insert(name.clone());
        Ok(())
    }

    fn function(
        &mut self,
        params: &[Name],
        vararg: bool,
        body: &Block,
        line: u32,
    ) -> Result<(), CheckError> {
        self.enter()?;
        self.functions.push(FunctionState::new(vararg, line));
        if params.len() > MAX_LOCALS {
            return Err(self.limit(self.functions.len() - 1, MAX_LOCALS, "local variables"));
        }
        let first = self.alloc(params.len() as u32)?;
        for (i, param) in params.iter().enumerate() {
            self.declare_local(param, first + i as u8)?;
        }
        self.block(body, false, false)?;
        let f = self.functions.last().expect("the function being checked");
        for local in f.locals.iter().rev() {
            self.scope.end(&local.name, &mut NoWork);
        }
        self.functions.pop();
        self.leave();
        Ok(())
    }

    fn block(&mut self, block: &Block, is_loop: bool, is_repeat: bool) -> Result<(), CheckError> {
        self.begin_block(is_loop, is_repeat);
        self.statements(block)?;
        self.end_block()
    }

    fn begin_block(&mut self, is_loop: bool, is_repeat: bool) {
        let f = self.f();
        f.blocks.push(BlockState {
            active: f.locals.len(),
            free: f.free,
            is_loop,
            is_repeat,
            labels: BTreeSet::new(),
            gotos: BTreeMap::new(),
        });
    }

    fn statements(&mut self, block: &Block) -> Result<(), CheckError> {
        self.enter()?;
        let trailing_labels = block
            .statements
            .iter()
            .rposition(|s| !matches!(s, Statement::Label { .. }))
            .map_or(0, |last| last + 1);
        for (i, statement) in block.statements.iter().enumerate() {
            let at_end = block.ret.is_none() && i + 1 >= trailing_labels;
            self.statement(statement, at_end)?;
            let block_free = self.f().blocks.last().expect("a block").free;
            let free = self
                .f()
                .locals
                .last()
                .map_or(block_free, |l| u32::from(l.register) + 1);
            self.set_free(free.max(block_free));
        }
        if let Some((values, line)) = &block.ret {
            self.f().line = *line;
            self.ret(values)?;
        }
        self.leave();
        Ok(())
    }

    fn end_block(&mut self) -> Result<(), CheckError> {
        let block = self.f().blocks.pop().expect("a block");
        let f = self.functions.last_mut().expect("a function being checked");
        for local in f.locals[block.active..].iter().rev() {
            self.scope.end(&local.name, &mut NoWork);
        }
        f.locals.truncate(block.active);
        f.free = block.free;
        let gotos = block.gotos;
        if gotos.is_empty() {
            return Ok(());
        }
        if !self.f().blocks.is_empty() {
            for (name, list) in gotos {
                let price = compile_goto_propagate(list.len(), name.len());
                self.fuel.spend(price).map_err(CheckError::Limit)?;
                let parent = self.f().blocks.last_mut().expect("an enclosing block");
                if parent.labels.contains(&name) {
                    continue;
                }
                let moved = list.into_iter().map(|goto| PendingGoto {
                    active: goto.active.min(block.active),
                    ..goto
                });
                parent.gotos.entry(name).or_default().extend(moved);
            }
            return Ok(());
        }
        let (name, goto) = gotos
            .iter()
            .flat_map(|(name, list)| list.iter().map(move |goto| (name, goto)))
            .min_by_key(|(_, goto)| goto.order)
            .expect("a pending goto");
        Err(self.syntax(goto.line, format!("undefined label '{}'", shown(name))))
    }

    fn statement(&mut self, statement: &Statement, at_end: bool) -> Result<(), CheckError> {
        match statement {
            Statement::Call(e) => {
                self.f().line = e.line;
                let base = self.free();
                self.call(e, Want::Fixed(0))?;
                self.set_free(base);
                Ok(())
            }
            Statement::Local {
                names,
                values,
                line,
            } => {
                self.f().line = *line;
                let base = self.alloc(0)?;
                self.expr_list(values, names.len())?;
                for (i, name) in names.iter().enumerate() {
                    self.declare_local(name, base + i as u8)?;
                }
                self.set_free(u32::from(base) + names.len() as u32);
                Ok(())
            }
            Statement::Assign {
                targets,
                values,
                line,
            } => {
                self.f().line = *line;
                self.assign(targets, values)
            }
            Statement::Do(block) => self.block(block, false, false),
            Statement::While { condition, body } => {
                self.jump_if(condition)?;
                self.begin_block(true, false);
                self.statements(body)?;
                self.end_block()
            }
            Statement::Repeat { body, condition } => {
                self.begin_block(true, true);
                self.begin_block(false, true);
                self.statements(body)?;
                self.jump_if(condition)?;
                self.end_block()?;
                self.end_block()
            }
            Statement::If { arms, otherwise } => {
                for (condition, block) in arms {
                    self.jump_if(condition)?;
                    self.block(block, false, false)?;
                }
                if let Some(block) = otherwise {
                    self.block(block, false, false)?;
                }
                Ok(())
            }
            Statement::NumericFor {
                var,
                start,
                limit,
                step,
                body,
                line,
            } => {
                self.f().line = *line;
                let base = self.alloc(0)?;
                let r = self.alloc(1)?;
                self.expr_to_reg(start, r)?;
                let r = self.alloc(1)?;
                self.expr_to_reg(limit, r)?;
                let r = self.alloc(1)?;
                if let Some(step) = step {
                    self.expr_to_reg(step, r)?;
                }
                self.f().line = *line;
                self.begin_block(true, false);
                let register = self.alloc(1)?;
                self.declare_local(var, register)?;
                self.block(body, false, false)?;
                self.f().line = *line;
                self.end_block()?;
                self.set_free(u32::from(base));
                Ok(())
            }
            Statement::GenericFor {
                names,
                values,
                body,
                line,
                call_line,
            } => {
                self.f().line = *line;
                let base = self.alloc(0)?;
                self.expr_list(values, 3)?;
                self.set_free(u32::from(base) + 3);
                self.begin_block(true, false);
                let first = self.alloc(names.len() as u32)?;
                for (i, name) in names.iter().enumerate() {
                    self.declare_local(name, first + i as u8)?;
                }
                self.block(body, false, false)?;
                self.f().line = *call_line;
                let f = self.alloc(3)?;
                self.set_free(u32::from(f));
                self.end_block()?;
                self.set_free(u32::from(base));
                Ok(())
            }
            Statement::LocalFunction { name, body } => {
                self.f().line = body.line;
                let register = self.alloc(1)?;
                let captured = self.declare_local(name, register)?;
                if captured {
                    let temp = self.alloc(1)?;
                    self.closure(body, temp)?;
                } else {
                    self.closure(body, register)?;
                }
                Ok(())
            }
            Statement::Break { line } => {
                self.f().line = *line;
                if !self.f().blocks.iter().any(|b| b.is_loop) {
                    return Err(self.syntax(*line, "no loop to break near 'break'"));
                }
                Ok(())
            }
            Statement::Goto { label, line } => self.goto(label, *line),
            Statement::Label { name, line } => self.label(name, *line, at_end),
        }
    }

    fn goto(&mut self, name: &Name, line: u32) -> Result<(), CheckError> {
        self.f().line = line;
        if self
            .f()
            .blocks
            .last()
            .expect("a block")
            .labels
            .contains(name)
        {
            return Ok(());
        }
        let order = self.goto_order;
        self.goto_order += 1;
        let active = self.f().locals.len();
        self.f()
            .blocks
            .last_mut()
            .expect("a block")
            .gotos
            .entry(name.clone())
            .or_default()
            .push(PendingGoto {
                order,
                active,
                line,
            });
        Ok(())
    }

    fn label(&mut self, name: &Name, line: u32, at_end: bool) -> Result<(), CheckError> {
        if self
            .f()
            .blocks
            .last()
            .expect("a block")
            .labels
            .contains(name)
        {
            return Err(self.syntax(line, format!("duplicate label '{}'", shown(name))));
        }
        let block = self.f().blocks.last().expect("a block");
        let active = if at_end && !block.is_repeat {
            block.active
        } else {
            self.f().locals.len()
        };
        let pending = self
            .f()
            .blocks
            .last_mut()
            .expect("a block")
            .gotos
            .remove(name)
            .unwrap_or_default();
        for goto in pending {
            if goto.active < active {
                let local = &self.f().locals[goto.active].name;
                let message = format!(
                    "<goto {}> jumps into the scope of local '{}'",
                    shown(name),
                    shown(local)
                );
                return Err(self.syntax(goto.line, message));
            }
        }
        self.f()
            .blocks
            .last_mut()
            .expect("a block")
            .labels
            .insert(name.clone());
        Ok(())
    }

    fn assign(&mut self, targets: &[Expr], values: &[Expr]) -> Result<(), CheckError> {
        let base = self.free();
        if let ([target], [value]) = (targets, values) {
            match &target.kind {
                ExprKind::Name(name) => match self.resolve(name)? {
                    Var::Local(register, false) => self.expr_to_reg(value, register)?,
                    _ => {
                        let _ = self.expr_to_any(value)?;
                    }
                },
                ExprKind::Index(table, key) => {
                    let _ = self.expr_to_any(table)?;
                    let _ = self.expr_to_rk(key)?;
                    let _ = self.expr_to_rk(value)?;
                }
                _ => unreachable!("the parser only builds names and indexes as targets"),
            }
            self.set_free(base);
            return Ok(());
        }
        let mut places = Vec::with_capacity(targets.len());
        for target in targets {
            places.push(match &target.kind {
                ExprKind::Name(name) => (self.resolve(name)?, None),
                ExprKind::Index(table, key) => {
                    let table = self.expr_to_next(table)?;
                    let key = self.expr_to_rk(key)?;
                    (Var::Local(table, false), Some(key))
                }
                _ => unreachable!("the parser only builds names and indexes as targets"),
            });
        }
        let _ = self.alloc(0)?;
        let mut overwritten = [false; MAX_REGISTERS as usize];
        let mut saved_keys = [false; MAX_REGISTERS as usize];
        for (var, key) in places.iter().rev() {
            match (var, key) {
                (Var::Local(register, false), None) => overwritten[usize::from(*register)] = true,
                (_, Some(KeyKind::Reg(register)))
                    if overwritten[usize::from(*register)]
                        && !saved_keys[usize::from(*register)] =>
                {
                    let _ = self.alloc(1)?;
                    saved_keys[usize::from(*register)] = true;
                }
                _ => {}
            }
        }
        let _ = self.alloc(0)?;
        self.expr_list(values, targets.len())?;
        self.set_free(base);
        Ok(())
    }

    fn ret(&mut self, values: &[Expr]) -> Result<(), CheckError> {
        if let [single] = values {
            if matches!(single.kind, ExprKind::Call(..) | ExprKind::Method(..)) {
                let _ = self.alloc(0)?;
                self.call_setup(single)?;
                return Ok(());
            }
            if let ExprKind::Name(name) = &single.kind {
                if let Var::Local(_, false) = self.resolve(name)? {
                    return Ok(());
                }
            }
        }
        let _ = self.alloc(0)?;
        let open = values.last().is_some_and(Expr::is_multi);
        if open {
            self.expr_list_open(values)?;
        } else {
            self.expr_list(values, values.len())?;
        }
        Ok(())
    }

    fn expr_list(&mut self, values: &[Expr], count: usize) -> Result<(), CheckError> {
        let base = self.free();
        for (i, value) in values.iter().enumerate() {
            let last = i + 1 == values.len();
            if last && value.is_multi() && i < count {
                let wanted = count - i;
                let end = u32::try_from(count).ok().and_then(|c| base.checked_add(c));
                if wanted >= usize::from(u8::MAX) || end.is_none_or(|end| end > MAX_REGISTERS) {
                    let line = self.f().line;
                    return Err(self.syntax(line, "function or expression too complex"));
                }
                self.multi(value, Want::Fixed(wanted as u8))?;
                self.set_free(base + count as u32);
                self.alloc(0)?;
                return Ok(());
            }
            self.expr_to_next(value)?;
        }
        let given = values.len();
        if given < count {
            self.alloc((count - given) as u32)?;
        }
        self.set_free(base + count as u32);
        Ok(())
    }

    fn expr_list_open(&mut self, values: &[Expr]) -> Result<(), CheckError> {
        let (last, rest) = values.split_last().expect("an open list has a last value");
        for value in rest {
            self.expr_to_next(value)?;
        }
        self.multi(last, Want::All)
    }

    fn call_setup(&mut self, e: &Expr) -> Result<(), CheckError> {
        let base = self.free();
        let args = match &e.kind {
            ExprKind::Call(function, args) => {
                let r = self.alloc(1)?;
                self.expr_to_reg(function, r)?;
                args
            }
            ExprKind::Method(object, _, args) => {
                let _ = self.expr_to_any(object)?;
                self.set_free(base);
                self.alloc(2)?;
                self.set_free(base + 2);
                args
            }
            _ => unreachable!("a call"),
        };
        self.call_arguments(args, e.line)
    }

    fn call_arguments(&mut self, args: &[Expr], line: u32) -> Result<(), CheckError> {
        self.f().line = line;
        let open = args.last().is_some_and(Expr::is_multi);
        if open {
            self.expr_list_open(args)?;
        } else {
            for arg in args {
                self.expr_to_next(arg)?;
            }
        }
        self.f().line = line;
        Ok(())
    }

    fn call(&mut self, e: &Expr, _want: Want) -> Result<(), CheckError> {
        let base = self.alloc(0)?;
        self.call_setup(e)?;
        self.set_free(u32::from(base));
        Ok(())
    }

    fn multi(&mut self, e: &Expr, want: Want) -> Result<(), CheckError> {
        let base = self.free();
        match e.kind {
            ExprKind::Dots => {
                if !self.f().vararg {
                    return Err(self.syntax(
                        e.line,
                        "cannot use '...' outside a vararg function near '...'",
                    ));
                }
                self.alloc(0)?;
            }
            _ => self.call(e, want)?,
        }
        if let Want::Fixed(n) = want {
            self.set_free(base);
            self.alloc(u32::from(n))?;
        }
        Ok(())
    }

    fn expr_to_next(&mut self, e: &Expr) -> Result<u8, CheckError> {
        let r = self.alloc(1)?;
        self.expr_to_reg(e, r)?;
        Ok(r)
    }

    fn expr_to_any(&mut self, e: &Expr) -> Result<u8, CheckError> {
        if let ExprKind::Name(name) = &e.kind {
            if let Var::Local(register, false) = self.resolve(name)? {
                return Ok(register);
            }
        }
        self.expr_to_next(e)
    }

    fn expr_to_rk(&mut self, e: &Expr) -> Result<KeyKind, CheckError> {
        if is_constant(e) {
            return Ok(KeyKind::Const);
        }
        Ok(KeyKind::Reg(self.expr_to_any(e)?))
    }

    fn needs_temp(&mut self, register: u8) -> bool {
        if u32::from(register) + 1 != self.free() {
            return true;
        }
        let locals = &self.f().locals;
        let at = locals.partition_point(|l| l.register < register);
        locals.get(at).is_some_and(|l| l.register == register)
    }

    fn expr_to_reg(&mut self, e: &Expr, reg: u8) -> Result<(), CheckError> {
        self.enter()?;
        let saved = self.free();
        self.f().line = e.line;
        if is_constant(e) {
            self.set_free(saved);
            self.leave();
            return Ok(());
        }
        if e.suffix_receiver()
            .is_some_and(|receiver| receiver.suffix_receiver().is_some())
        {
            self.suffix_chain_to_reg(e, reg)?;
            self.set_free(saved);
            self.leave();
            return Ok(());
        }
        match &e.kind {
            ExprKind::Dots | ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::Table(_)
                if self.needs_temp(reg) =>
            {
                let temp = self.alloc(1)?;
                self.expr_to_reg(e, temp)?;
            }
            ExprKind::Dots | ExprKind::Call(..) | ExprKind::Method(..) => {
                self.set_free(u32::from(reg));
                self.multi(e, Want::Fixed(1))?;
            }
            ExprKind::Table(fields) => self.table(fields, reg)?,
            ExprKind::Function(body) => self.closure(body, reg)?,
            ExprKind::Name(name) => {
                let _ = self.resolve(name)?;
            }
            ExprKind::Index(table, key) => {
                if let (ExprKind::Name(obj), ExprKind::String(_)) = (&table.kind, &key.kind) {
                    if let Var::Upvalue(false) = self.resolve(obj)? {
                        self.f().line = e.line;
                        self.set_free(saved);
                        self.leave();
                        return Ok(());
                    }
                }
                let _ = self.expr_to_any(table)?;
                let _ = self.expr_to_rk(key)?;
                self.f().line = e.line;
            }
            ExprKind::Paren(inner) => self.expr_to_reg(inner, reg)?,
            ExprKind::Unary(_, inner) => {
                let _ = self.expr_to_any(inner)?;
                self.f().line = e.line;
            }
            ExprKind::Binary(op, _, _) => match op {
                BinOp::And | BinOp::Or => self.logical_to_reg(e, *op, reg)?,
                BinOp::Concat => self.concat_to_reg(e)?,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    self.jump_if(e)?;
                }
                _ => self.arith_to_reg(e)?,
            },
            ExprKind::Nil
            | ExprKind::True
            | ExprKind::False
            | ExprKind::Number(_)
            | ExprKind::String(_) => unreachable!("handled above"),
        }
        self.set_free(saved);
        self.leave();
        Ok(())
    }

    fn suffix_chain_to_reg(&mut self, e: &Expr, reg: u8) -> Result<(), CheckError> {
        let mut suffixes = Vec::new();
        let mut first = e;
        while let Some(prefix) = first
            .suffix_receiver()
            .filter(|prefix| prefix.suffix_receiver().is_some())
        {
            suffixes.push(first);
            first = prefix;
        }
        let result = if self.needs_temp(reg) {
            self.alloc(1)?
        } else {
            reg
        };
        self.expr_to_reg(first, result)?;
        let base = u32::from(result);
        for suffix in suffixes.into_iter().rev() {
            self.f().line = suffix.line;
            match &suffix.kind {
                ExprKind::Index(_, key) => {
                    let _ = self.expr_to_rk(key)?;
                    self.f().line = suffix.line;
                }
                ExprKind::Call(_, args) | ExprKind::Method(_, _, args) => {
                    if matches!(&suffix.kind, ExprKind::Method(..)) {
                        self.set_free(base);
                        self.alloc(2)?;
                        self.set_free(base + 2);
                    }
                    self.call_arguments(args, suffix.line)?;
                }
                _ => unreachable!("a suffix"),
            }
            self.set_free(base + 1);
        }
        Ok(())
    }

    fn arith_to_reg(&mut self, e: &Expr) -> Result<(), CheckError> {
        let mut spine = Vec::new();
        let mut node = e;
        while let ExprKind::Binary(op, left, right) = &node.kind {
            if !is_arith(*op) {
                break;
            }
            spine.push((right.as_ref(), node.line));
            node = left;
        }
        let saved = self.free();
        let _ = self.expr_to_rk(node)?;
        let temp = if spine.len() > 1 {
            Some(self.alloc(1)?)
        } else {
            None
        };
        for (right, line) in spine.into_iter().rev() {
            let _ = self.expr_to_rk(right)?;
            self.f().line = line;
            let keep = temp.map_or(saved, |t| u32::from(t) + 1);
            self.set_free(keep);
        }
        self.set_free(saved);
        Ok(())
    }

    fn concat_to_reg(&mut self, e: &Expr) -> Result<(), CheckError> {
        let mut operands = Vec::new();
        let mut node = e;
        while let ExprKind::Binary(BinOp::Concat, left, right) = &node.kind {
            operands.push(left.as_ref());
            node = right;
        }
        operands.push(node);
        for operand in &operands {
            self.expr_to_next(operand)?;
        }
        self.f().line = e.line;
        Ok(())
    }

    fn logical_spine(mut node: &Expr, op: BinOp) -> (&Expr, Vec<&Expr>) {
        let mut rights = Vec::new();
        while let ExprKind::Binary(o, left, right) = &node.kind {
            if *o != op {
                break;
            }
            rights.push(right.as_ref());
            node = left;
        }
        rights.reverse();
        (node, rights)
    }

    fn logical_to_reg(&mut self, e: &Expr, op: BinOp, reg: u8) -> Result<(), CheckError> {
        let (first, rights) = Self::logical_spine(e, op);
        let target = if self.needs_temp(reg) {
            self.alloc(1)?
        } else {
            reg
        };
        self.expr_to_reg(first, target)?;
        for right in rights {
            self.expr_to_reg(right, target)?;
        }
        Ok(())
    }

    fn jump_if(&mut self, e: &Expr) -> Result<(), CheckError> {
        self.enter()?;
        let saved = self.free();
        self.f().line = e.line;
        match &e.kind {
            ExprKind::Nil
            | ExprKind::False
            | ExprKind::True
            | ExprKind::Number(_)
            | ExprKind::String(_) => {}
            ExprKind::Unary(UnOp::Not, inner) | ExprKind::Paren(inner) => self.jump_if(inner)?,
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), _, _) => {
                let (first, rights) = Self::logical_spine(e, *op);
                for operand in std::iter::once(first).chain(rights) {
                    self.jump_if(operand)?;
                }
            }
            ExprKind::Binary(
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge,
                left,
                right,
            ) => {
                let _ = self.expr_to_rk(left)?;
                let _ = self.expr_to_rk(right)?;
                self.f().line = e.line;
            }
            _ => {
                let _ = self.expr_to_any(e)?;
            }
        }
        self.set_free(saved);
        self.leave();
        Ok(())
    }

    fn try_dup_table(&mut self, fields: &[Field], reg: u8) -> Result<bool, CheckError> {
        let len = fields.len();
        if len == 0
            || len > 16
            || self.free() != u32::from(reg) + 1
            || u32::from(reg) + 1 + len as u32 > MAX_REGISTERS
        {
            return Ok(false);
        }
        let mut raw_keys: Vec<&[u8]> = Vec::with_capacity(len);
        for field in fields {
            let Field::Keyed(key_expr, _) = field else {
                return Ok(false);
            };
            let ExprKind::String(bytes) = &key_expr.kind else {
                return Ok(false);
            };
            let bytes: &[u8] = bytes.as_ref();
            if bytes == b"__mode" || bytes == b"__gc" || raw_keys.contains(&bytes) {
                return Ok(false);
            }
            raw_keys.push(bytes);
        }
        for field in fields {
            let Field::Keyed(_, value) = field else {
                unreachable!("checked above")
            };
            self.expr_to_next(value)?;
        }
        self.set_free(u32::from(reg) + 1);
        Ok(true)
    }

    fn table(&mut self, fields: &[Field], reg: u8) -> Result<(), CheckError> {
        if self.try_dup_table(fields, reg)? {
            return Ok(());
        }
        let mut pending = 0u32;
        for (i, field) in fields.iter().enumerate() {
            match field {
                Field::Positional(value) => {
                    let last = i + 1 == fields.len();
                    if last && value.is_multi() {
                        self.multi(value, Want::All)?;
                        self.set_free(u32::from(reg) + 1);
                        return Ok(());
                    }
                    self.expr_to_next(value)?;
                    pending += 1;
                    if pending == FIELDS_PER_FLUSH {
                        pending = 0;
                        self.set_free(u32::from(reg) + 1);
                    }
                }
                Field::Keyed(key, value) => {
                    if pending > 0 {
                        pending = 0;
                        self.set_free(u32::from(reg) + 1);
                    }
                    let saved = self.free();
                    let _ = self.expr_to_rk(key)?;
                    let _ = self.expr_to_rk(value)?;
                    self.set_free(saved);
                }
            }
        }
        self.set_free(u32::from(reg) + 1);
        Ok(())
    }

    fn closure(&mut self, body: &FunctionBody, _reg: u8) -> Result<(), CheckError> {
        self.function(&body.params, body.vararg, &body.body, body.line)?;
        self.f().line = body.line;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlimited_fuel() -> Fuel {
        Fuel {
            left: u64::MAX,
            limit: Limit::FuelPerCall,
        }
    }

    fn check_err(source: &str, limits: &Limits) -> (u32, String) {
        let mut fuel = unlimited_fuel();
        let err =
            parse_and_check(source.as_bytes(), limits, &mut fuel).expect_err("expected error");
        err.format_for_chunk("test").expect("syntax error")
    }

    #[test]
    fn validates_break_vararg_and_goto_rules() {
        let limits = Limits::DEFAULT;
        assert_eq!(
            check_err("break", &limits),
            (1, "test:1: no loop to break near 'break'".to_owned())
        );
        assert_eq!(
            check_err("local function f() return ... end", &limits),
            (
                1,
                "test:1: cannot use '...' outside a vararg function near '...'".to_owned()
            )
        );
        assert_eq!(
            check_err("::a:: ::a::", &limits),
            (1, "test:1: duplicate label 'a'".to_owned())
        );
        assert_eq!(
            check_err("goto missing", &limits),
            (1, "test:1: undefined label 'missing'".to_owned())
        );
        assert_eq!(
            check_err("do goto a; local x = 1; ::a:: return x end", &limits),
            (
                1,
                "test:1: <goto a> jumps into the scope of local 'x'".to_owned()
            )
        );
        // Trailing label at block end is outside locals (not in repeat-until).
        assert!(
            parse_and_check(
                b"do goto a; local x = 1; ::a:: end",
                &limits,
                &mut unlimited_fuel()
            )
            .is_ok()
        );
        assert_eq!(
            check_err("repeat goto a; local x = 1; ::a:: until x", &limits),
            (
                1,
                "test:1: <goto a> jumps into the scope of local 'x'".to_owned()
            )
        );
        // Bytecode rejection formats without `:0:`.
        assert_eq!(
            check_err("\x1bLuaQ", &limits),
            (
                0,
                "test: cannot load bytecode: only source text is accepted".to_owned()
            )
        );
    }

    #[test]
    fn validates_locals_upvalues_and_register_limits() {
        let limits = Limits::DEFAULT;
        let many_locals: Vec<String> = (1..=201).map(|i| format!("a{i}")).collect();
        let src = format!("local {} = 1", many_locals.join(", "));
        assert_eq!(
            check_err(&src, &limits),
            (
                1,
                "test:1: main function has more than 200 local variables".to_owned()
            )
        );

        let names: Vec<String> = (1..=61).map(|i| format!("u{i}")).collect();
        let uses: Vec<String> = (1..=61).map(|i| format!("u{i} = 2")).collect();
        let up_src = format!(
            "local {}\nlocal function f()\n{}\nend",
            names.join(", "),
            uses.join("\n")
        );
        assert_eq!(
            check_err(&up_src, &limits),
            (
                63,
                "test:63: function at line 2 has more than 60 upvalues".to_owned()
            )
        );

        // 255-target multi-assignment must fail with "function or expression too complex".
        let targets = format!("{}a = f()", "a,".repeat(254));
        assert_eq!(
            check_err(&targets, &limits),
            (1, "test:1: function or expression too complex".to_owned())
        );
    }

    #[test]
    fn reassigned_upvalue_field_access_uses_extra_register() {
        let limits = Limits::DEFAULT;
        let locals: Vec<String> = (1..=180).map(|i| format!("l{i}")).collect();
        let concats = "'a'..".repeat(68);
        let immutable = format!(
            "local t = {{ x = 'z' }}\n-- immutable\nlocal function f() local {}\nreturn {concats}t.x end\nreturn #f()",
            locals.join(",")
        );
        let reassigned = format!(
            "local t = {{ x = 'z' }}\nt = {{ x = 'z' }}\nlocal function f() local {}\nreturn {concats}t.x end\nreturn #f()",
            locals.join(",")
        );
        assert!(parse_and_check(immutable.as_bytes(), &limits, &mut unlimited_fuel()).is_ok());
        assert_eq!(
            check_err(&reassigned, &limits),
            (4, "test:4: function or expression too complex".to_owned())
        );
    }

    #[test]
    fn goto_propagation_and_capture_work_charge_caller_fuel() {
        let limits = Limits::DEFAULT;
        // 60 nested blocks with 200 gotos => 60 * 200 = 12,000 goto-propagation fuel plus tokens.
        let src = format!(
            "{}{}{} ::a::",
            "do ".repeat(60),
            "goto a ".repeat(200),
            "end ".repeat(60)
        );
        let mut ample = unlimited_fuel();
        parse_and_check(src.as_bytes(), &limits, &mut ample).expect("ample fuel succeeds");
        let spent = u64::MAX - ample.left;
        assert!(
            spent >= 12_000,
            "expected >= 12,000 fuel for 60*200 goto propagation, got {spent}"
        );
        let mut tight = Fuel {
            left: spent - 1,
            limit: Limit::FuelPerCall,
        };
        assert_eq!(
            parse_and_check(src.as_bytes(), &limits, &mut tight).err(),
            Some(CheckError::Limit(Limit::FuelPerCall))
        );

        // 20 locals captured through 40 nested functions => 20 * 40 * 4 = 3,200 capture fuel.
        let names: Vec<String> = (1..=20).map(|i| format!("u{i}")).collect();
        let uses: Vec<String> = (1..=20).map(|i| format!("_ = u{i}")).collect();
        let cap_src = format!(
            "local {}\n{}{}\n{}",
            names.join(","),
            "local function f() ".repeat(40),
            uses.join(" "),
            "end ".repeat(40)
        );
        let mut ample = unlimited_fuel();
        parse_and_check(cap_src.as_bytes(), &limits, &mut ample).expect("ample capture fuel");
        let cap_spent = u64::MAX - ample.left;
        assert!(
            cap_spent >= 3_200,
            "expected >= 3,200 capture fuel, got {cap_spent}"
        );
        let mut tight = Fuel {
            left: cap_spent - 1,
            limit: Limit::FuelPerCall,
        };
        assert_eq!(
            parse_and_check(cap_src.as_bytes(), &limits, &mut tight).err(),
            Some(CheckError::Limit(Limit::FuelPerCall))
        );
    }

    #[test]
    fn runtime_parses_record_no_limit_events_while_aot_parse_and_check_records_frontier() {
        let mut big = Vec::with_capacity((1 << 20) + 16);
        big.extend_from_slice(b"return [[\n");
        big.resize(big.len() + (1 << 20), b'\n');
        big.extend_from_slice(b"]]");

        let limits = Limits::DEFAULT
            .with_memory(2 << 20)
            .with_string_length(2 << 20);

        let mut fuel = unlimited_fuel();
        let parsed = crate::parse(
            &big,
            limits.syntax_depth,
            limits.string_length,
            limits.memory,
            &mut fuel,
        )
        .expect("parse succeeds");
        assert!(parsed.limit_events.is_empty());
        assert_eq!(parsed.limit_events.capacity(), 0);
        assert_eq!(parsed.max_string, 1 << 20);

        let mut fuel = unlimited_fuel();
        let parsed_work = crate::parse_with_work(
            &big,
            limits.syntax_depth,
            limits.string_length,
            limits.memory,
            &mut fuel,
            NoWork,
        )
        .expect("parse_with_work succeeds");
        assert!(parsed_work.limit_events.is_empty());
        assert_eq!(parsed_work.limit_events.capacity(), 0);
        assert_eq!(parsed_work.max_string, 1 << 20);

        let mut fuel = unlimited_fuel();
        let checked_rt = parse_and_check_with_stack_guard(&big, &limits, &mut fuel, None)
            .expect("parse_and_check_with_stack_guard succeeds");
        assert!(checked_rt.limit_events.is_empty());
        assert_eq!(checked_rt.limit_events.capacity(), 0);
        assert_eq!(checked_rt.max_string, 1 << 20);

        // Compile-time `parse_and_check` still records exact multiline string, depth, and upvalue frontiers.
        let sample = b"local a, b = 1, 2\nlocal s = [[\nhello\nworld\n]]\nlocal function f() return (a + b) end\nreturn s, f";
        let mut fuel = unlimited_fuel();
        let compiled =
            parse_and_check(sample, &Limits::DEFAULT, &mut fuel).expect("parse_and_check succeeds");
        assert!(
            compiled
                .limit_events
                .iter()
                .any(|e| matches!(e, LimitEvent::StringLen { len: 12, line: 5 })),
            "expected multiline string frontier event, got {:?}",
            compiled.limit_events
        );
        assert!(
            compiled
                .limit_events
                .iter()
                .any(|e| matches!(e, LimitEvent::SyntaxDepth { .. })),
            "expected syntax depth frontier event, got {:?}",
            compiled.limit_events
        );
        assert!(
            compiled
                .limit_events
                .iter()
                .any(|e| matches!(e, LimitEvent::Upvalues { count: 2, .. })),
            "expected upvalue frontier event, got {:?}",
            compiled.limit_events
        );
    }
}
