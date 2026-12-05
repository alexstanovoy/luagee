//! The syntax tree to register bytecode.
//!
//! A local that a nested function captures lives in a heap cell from its declaration on (a resolver pass finds
//! them first), so a closure shares the variable itself, each loop iteration gets a fresh one, and nothing needs
//! closing when a scope ends. Long left-associative chains (`a + b + c ...`, `x or y or z ...`) compile in loops;
//! other nesting is bounded by `Limits::syntax_depth`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;

use crate::Limit;
use crate::ast::{BinOp, Block, Expr, ExprKind, Field, FunctionBody, Name, Statement, UnOp};
use crate::heap::Heap;
use crate::lexer::SyntaxError;
use crate::parser::{CaptureMode, ParseError, ParsedChunk};
use crate::proto::{ArithOp, Capture, LocalInfo, Op, PIC_EMPTY, Proto, Rk, TableTemplate};
use crate::value::{LocalHandle, SlotVal};
use crate::work::{self, Work};

type Compile<T> = Result<T, ParseError>;

/// The registers a function may use (Lua 5.1's limit is 250).
const MAX_REGISTERS: u32 = 250;
/// The locals a function may have active at once (LuaJIT's and Lua 5.1's limit).
const MAX_LOCALS: usize = 200;
/// Values a table constructor stores per `SetList`.
const FIELDS_PER_FLUSH: u32 = 50;
/// The fuel a function pays for each upvalue it takes: the name is copied and indexed and the capture listed in it,
/// and a name used deep inside nested functions is taken by each of them. The work is bounded by the limits (functions
/// nested x upvalues), not by the size of the source, so it is paid for as it is done.
pub(super) const CAPTURE_FUEL: u64 = 4;

/// Compiles a chunk: a vararg function of no parameters, returning its root `Proto` and total `Proto` bytes charged.
pub(crate) fn compile(
    parsed: ParsedChunk,
    chunk: Arc<str>,
    source: LocalHandle,
    heap: &mut Heap,
    max_depth: u32,
    max_upvalues: u8,
) -> Compile<(Arc<Proto>, usize)> {
    let mut compiler = Compiler {
        heap,
        functions: Vec::new(),
        scope: ScopeIndex::new(),
        captured: parsed.captured,
        declared: 0,
        chunk,
        source,
        depth: 0,
        max_depth,
        max_upvalues: usize::from(max_upvalues),
        charged_protos: 0,
    };
    match compiler.function_proto(&[], true, &parsed.block, 0, parsed.end_line) {
        Ok(proto) => {
            debug_assert_eq!(
                compiler.declared,
                compiler.captured.len(),
                "capture tracker matched every declaration"
            );
            Ok((proto, compiler.charged_protos))
        }
        Err(error) => {
            compiler.heap.memory = compiler.heap.memory.saturating_sub(compiler.charged_protos);
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Name lookup. Every active local declaration of every function being compiled, by name, innermost last: a reference
// finds the declaration it means (the innermost, which is the last declared) in O(log names), however many locals and
// enclosing functions there are. Scanning each function's locals for each reference instead costs a reference
// (enclosing functions x locals) steps, which a script of one-line statements can make the whole compile.

pub(crate) struct ScopeIndex<T> {
    by_name: BTreeMap<Name, Vec<T>>,
}

impl<T> ScopeIndex<T> {
    pub(crate) fn new() -> Self {
        ScopeIndex {
            by_name: BTreeMap::new(),
        }
    }

    /// `name` is declared, shadowing every earlier declaration of it that is still active.
    pub(crate) fn declare(&mut self, name: &Name, entry: T) {
        work::visit(Work::Names, 1);
        match self.by_name.get_mut(name) {
            Some(entries) => entries.push(entry),
            None => {
                self.by_name.insert(name.clone(), vec![entry]);
            }
        }
    }

    /// The innermost declaration of `name` ends: the declarations it shadowed show again. Declarations end in the
    /// reverse of the order they were made, as scopes nest.
    pub(crate) fn end(&mut self, name: &Name) {
        work::visit(Work::Names, 1);
        let entries = self
            .by_name
            .get_mut(name)
            .expect("an ending declaration was declared");
        entries.pop();
        if entries.is_empty() {
            self.by_name.remove(name);
        }
    }

    /// The innermost active declaration of `name`, if any: none means a global. The caller counts the lookup (the
    /// ones that take an upvalue are paid for by it).
    pub(crate) fn innermost(&self, name: &Name) -> Option<&T> {
        self.by_name.get(name).and_then(|entries| entries.last())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The compiler.

struct LocalVar {
    name: Name,
    register: u8,
    capture: CaptureMode,
    /// Its entry in the function's debug list.
    info: usize,
}

struct PendingGoto {
    jump: usize,
    active: usize,
    line: u32,
}

struct BlockState {
    /// Locals active when the block began.
    active: usize,
    /// The first free register when the block began.
    free: u32,
    is_loop: bool,
    is_repeat: bool,
    breaks: Vec<usize>,
    /// Labels by name: where each is. Maps, so that many labels and gotos compile in n log n.
    labels: BTreeMap<Name, usize>,
    /// Gotos not resolved yet, by the label they want.
    gotos: BTreeMap<Name, Vec<PendingGoto>>,
}

struct FunctionState {
    code: Vec<Op>,
    lines: Vec<u32>,
    constants: Vec<SlotVal>,
    cache_count: usize,
    templates: Vec<TableTemplate>,
    numbers: BTreeMap<u64, u32>,
    strings: BTreeMap<LocalHandle, u32>,
    nil: Option<u32>,
    booleans: [Option<u32>; 2],
    protos: Vec<Arc<Proto>>,
    captures: Vec<Capture>,
    /// The index and cell-ness of each upvalue by its name (the proto lists the names by index).
    upvalue_indices: BTreeMap<Name, (u8, bool)>,
    locals: Vec<LocalVar>,
    infos: Vec<LocalInfo>,
    blocks: Vec<BlockState>,
    free: u32,
    registers: u32,
    /// The line being compiled.
    line: u32,
    /// The line the function begins on; 0 for the main chunk.
    defined: u32,
    vararg: bool,
}

impl FunctionState {
    fn new(vararg: bool, line: u32) -> Self {
        Self {
            code: Vec::new(),
            lines: Vec::new(),
            constants: Vec::new(),
            cache_count: 0,
            templates: Vec::new(),
            numbers: BTreeMap::new(),
            strings: BTreeMap::new(),
            nil: None,
            booleans: [None; 2],
            protos: Vec::new(),
            captures: Vec::new(),
            upvalue_indices: BTreeMap::new(),
            locals: Vec::new(),
            infos: Vec::new(),
            blocks: Vec::new(),
            free: 0,
            registers: 2,
            line,
            defined: line,
            vararg,
        }
    }
}

enum Var {
    Local(u8, bool),
    Upvalue(u8, bool),
    Global(u32),
}

/// How many values a multi-valued expression should give.
#[derive(Clone, Copy)]
enum Want {
    Fixed(u8),
    All,
}

impl Want {
    fn encode(self) -> u8 {
        match self {
            Want::Fixed(n) => {
                debug_assert!(n < u8::MAX, "Want::Fixed must fit encoded in u8");
                n + 1
            }
            Want::All => 0,
        }
    }
}

struct Compiler<'h> {
    heap: &'h mut Heap,
    functions: Vec<FunctionState>,
    /// The active locals of all `functions`: the function that declared each (its index) and its place in that
    /// function's `locals`.
    scope: ScopeIndex<(usize, usize)>,
    captured: Vec<CaptureMode>,
    declared: usize,
    chunk: Arc<str>,
    source: LocalHandle,
    depth: u32,
    max_depth: u32,
    /// `Limits::function_upvalues`: a function's captures may not outgrow it, so an upvalue's index fits its `u8`.
    max_upvalues: usize,
    /// Total `Proto` bytes charged against `heap.memory` during this compilation, refunded on failure.
    charged_protos: usize,
}

/// The names of a function's upvalues, by index.
fn upvalue_names(indices: BTreeMap<Name, (u8, bool)>) -> Vec<Name> {
    let mut named: Vec<(u8, Name)> = indices
        .into_iter()
        .map(|(name, (index, _))| (index, name))
        .collect();
    named.sort_unstable_by_key(|&(index, _)| index);
    named.into_iter().map(|(_, name)| name).collect()
}

fn is_arith(op: BinOp) -> Option<ArithOp> {
    Some(match op {
        BinOp::Add => ArithOp::Add,
        BinOp::Sub => ArithOp::Sub,
        BinOp::Mul => ArithOp::Mul,
        BinOp::Div => ArithOp::Div,
        BinOp::Mod => ArithOp::Mod,
        BinOp::Pow => ArithOp::Pow,
        _ => return None,
    })
}

impl Compiler<'_> {
    fn f(&mut self) -> &mut FunctionState {
        self.functions
            .last_mut()
            .expect("a function being compiled")
    }

    fn syntax(&self, line: u32, message: impl Into<String>) -> ParseError {
        ParseError::Syntax(SyntaxError {
            line,
            message: message.into(),
        })
    }

    fn enter(&mut self) -> Compile<()> {
        self.depth += 1;
        if self.depth > self.max_depth.saturating_mul(2) {
            return Err(ParseError::Syntax(SyntaxError {
                line: self.depth_line(),
                message: "chunk has too many syntax levels".into(),
            }));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn depth_line(&self) -> u32 {
        self.functions.last().map_or(0, |f| f.line)
    }

    fn emit(&mut self, op: Op) -> usize {
        let f = self.f();
        f.code.push(op);
        let line = f.line;
        f.lines.push(line);
        f.code.len() - 1
    }

    fn alloc_cache(&mut self) -> Option<u16> {
        let f = self.f();
        let slot = u16::try_from(f.cache_count).ok()?;
        f.cache_count += 1;
        Some(slot)
    }

    fn cached_key(&mut self, k: u32) -> Option<(u16, u16)> {
        Some((u16::try_from(k).ok()?, self.alloc_cache()?))
    }

    fn emit_get_global(&mut self, a: u8, k: u32) {
        if let Some((k16, cache)) = self.cached_key(k) {
            self.emit(Op::GetGlobal { a, k: k16, cache });
        } else {
            self.emit(Op::GetGlobalLong { a, k });
        }
    }

    fn emit_set_global(&mut self, b: u8, k: u32) {
        if let Some((k16, cache)) = self.cached_key(k) {
            self.emit(Op::SetGlobal { b, k: k16, cache });
        } else {
            self.emit(Op::SetGlobalLong { b, k });
        }
    }

    fn string_key_index(&mut self, key: Rk) -> Option<u16> {
        if key.0 < Rk::CONSTANT {
            return None;
        }
        let idx = usize::from(key.0 - Rk::CONSTANT);
        if matches!(self.f().constants.get(idx), Some(SlotVal::String(_))) {
            u16::try_from(idx).ok()
        } else {
            None
        }
    }

    fn emit_get_table(&mut self, a: u8, table: u8, key: Rk) {
        if let Some(k) = self.string_key_index(key) {
            if let Some(cache) = self.alloc_cache() {
                self.emit(Op::GetField { a, table, k, cache });
                return;
            }
        }
        self.emit(Op::GetTable { a, table, key });
    }

    fn emit_set_table(&mut self, table: u8, key: Rk, value: Rk) {
        if value.0 < Rk::CONSTANT {
            if let Some(k) = self.string_key_index(key) {
                if let Some(cache) = self.alloc_cache() {
                    self.emit(Op::SetField {
                        table,
                        value: value.0 as u8,
                        k,
                        cache,
                    });
                    return;
                }
            }
        }
        self.emit(Op::SetTable { table, key, value });
    }

    fn pc(&mut self) -> usize {
        self.f().code.len()
    }

    fn jump(&mut self) -> usize {
        self.emit(Op::Jump { offset: 0 })
    }

    /// Points the jump at `from` to `to`.
    fn patch(&mut self, from: usize, to: usize) {
        let offset = to as i64 - from as i64 - 1;
        let offset = i32::try_from(offset).expect("a function shorter than 2^31 instructions");
        match &mut self.f().code[from] {
            Op::Jump { offset: o }
            | Op::ForPrep { offset: o, .. }
            | Op::ForLoop { offset: o, .. }
            | Op::ForLoop1 { offset: o, .. }
            | Op::ForEachLoop { offset: o, .. } => *o = offset,
            other => unreachable!("patching {other:?}"),
        }
    }

    fn patch_here(&mut self, jumps: Vec<usize>) {
        let here = self.pc();
        for jump in jumps {
            self.patch(jump, here);
        }
    }

    fn alloc(&mut self, count: u32) -> Compile<u8> {
        let line = self.f().line;
        let f = self.f();
        let first = f.free;
        f.free += count;
        if f.free > MAX_REGISTERS {
            return Err(self.syntax(line, "function or expression too complex"));
        }
        f.registers = f.registers.max(f.free);
        Ok(first as u8)
    }

    fn free(&mut self) -> u32 {
        self.f().free
    }

    fn set_free(&mut self, free: u32) {
        self.f().free = free;
    }

    fn constant(&mut self, value: SlotVal) -> Compile<u32> {
        let f = self.f();
        let existing = match value {
            SlotVal::Number(n) => f.numbers.get(&n.to_bits()).copied(),
            SlotVal::String(s) => f.strings.get(&s).copied(),
            SlotVal::Nil => f.nil,
            SlotVal::Boolean(b) => f.booleans[usize::from(b)],
            _ => unreachable!("a constant is a number, string, boolean or nil"),
        };
        if let Some(k) = existing {
            return Ok(k);
        }
        let k = u32::try_from(f.constants.len()).map_err(|_| ParseError::Limit(Limit::Memory))?;
        f.constants.push(value);
        match value {
            SlotVal::Number(n) => {
                f.numbers.insert(n.to_bits(), k);
            }
            SlotVal::String(s) => {
                f.strings.insert(s, k);
            }
            SlotVal::Nil => f.nil = Some(k),
            SlotVal::Boolean(b) => f.booleans[usize::from(b)] = Some(k),
            _ => {}
        }
        Ok(k)
    }

    fn intern_string(&mut self, bytes: &[u8]) -> Compile<LocalHandle> {
        self.heap.intern(bytes).map_err(ParseError::from_limit)
    }

    fn string_constant(&mut self, bytes: &[u8]) -> Compile<u32> {
        let s = self.intern_string(bytes)?;
        self.constant(SlotVal::String(s))
    }

    /// The constant an expression folds to, if it is one.
    fn constant_of(&mut self, e: &Expr) -> Compile<Option<SlotVal>> {
        Ok(Some(match &e.kind {
            ExprKind::Nil => SlotVal::Nil,
            ExprKind::True => SlotVal::Boolean(true),
            ExprKind::False => SlotVal::Boolean(false),
            ExprKind::Number(n) => SlotVal::Number(*n),
            ExprKind::String(s) => SlotVal::String(self.intern_string(s)?),
            ExprKind::Unary(UnOp::Neg, inner) => match inner.kind {
                ExprKind::Number(n) => SlotVal::Number(crate::number::neg(n)),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        }))
    }

    // --- variables -------------------------------------------------------------------------------------------

    /// A function past one of LuaJIT's limits, as LuaJIT says it: on the line being compiled.
    fn limit(&self, function: usize, limit: usize, what: &str) -> ParseError {
        let line = self.functions.last().expect("a function").line;
        let message = match self.functions[function].defined {
            0 => format!("main function has more than {limit} {what}"),
            defined => format!("function at line {defined} has more than {limit} {what}"),
        };
        self.syntax(line, message)
    }

    fn declare_local(&mut self, name: Name, register: u8) -> Compile<bool> {
        let capture = self.captured[self.declared];
        self.declared += 1;
        if self.f().locals.len() >= MAX_LOCALS {
            return Err(self.limit(self.functions.len() - 1, MAX_LOCALS, "local variables"));
        }
        let function = self.functions.len() - 1;
        let f = self.f();
        let info = f.infos.len();
        f.infos.push(LocalInfo {
            name: name.clone(),
            register,
            start: f.code.len(),
            end: usize::MAX,
        });
        let position = f.locals.len();
        f.locals.push(LocalVar {
            name: name.clone(),
            register,
            capture,
            info,
        });
        self.scope.declare(&name, (function, position));
        let captured = capture != CaptureMode::None;
        if captured {
            self.emit(Op::NewCell { a: register });
        }
        Ok(captured)
    }

    fn resolve(&mut self, name: &Name) -> Compile<Var> {
        let current = self.functions.len() - 1;
        work::visit(Work::Names, 1);
        match self.scope.innermost(name).copied() {
            Some((function, position)) if function == current => {
                let local = &self.functions[current].locals[position];
                Ok(Var::Local(
                    local.register,
                    local.capture != CaptureMode::None,
                ))
            }
            // A local of an enclosing function: this function holds it as an upvalue, through the ones between.
            Some((owner, _)) => {
                let (idx, is_cell) = self.upvalue(current, owner, name)?;
                Ok(Var::Upvalue(idx, is_cell))
            }
            None => Ok(Var::Global(self.string_constant(name)?)),
        }
    }

    /// Spends fuel on work about to be done: the compile ends there when the call cannot pay for it.
    fn pay(&mut self, fuel: u64) -> Compile<()> {
        self.heap.fuel.spend(fuel).map_err(ParseError::from_limit)
    }

    /// The index and cell-ness of `function`'s upvalue for `name`, a local of the function `owner` above it, made
    /// (and made in the functions between) if it is the first use.
    fn upvalue(&mut self, function: usize, owner: usize, name: &Name) -> Compile<(u8, bool)> {
        assert!(
            owner < function,
            "an upvalue comes from an enclosing function"
        );
        if let Some(&entry) = self.functions[function].upvalue_indices.get(name) {
            return Ok(entry);
        }
        let parent = function - 1;
        let (capture, is_cell) = if owner == parent {
            let (_, position) = *self
                .scope
                .innermost(name)
                .expect("the owner's local is active");
            let local = &self.functions[parent].locals[position];
            assert_ne!(
                local.capture,
                CaptureMode::None,
                "the resolver marks every local a nested function uses"
            );
            let is_cell = local.capture == CaptureMode::Cell;
            let cap = if is_cell {
                Capture::CellReg(local.register)
            } else {
                Capture::ValueReg(local.register)
            };
            (cap, is_cell)
        } else {
            let (parent_idx, is_cell) = self.upvalue(parent, owner, name)?;
            let cap = if is_cell {
                Capture::CellUpval(parent_idx)
            } else {
                Capture::ValueUpval(parent_idx)
            };
            (cap, is_cell)
        };
        if self.functions[function].captures.len() >= self.max_upvalues {
            return Err(self.limit(function, self.max_upvalues, "upvalues"));
        }
        self.pay(CAPTURE_FUEL)?;
        work::visit(Work::Steps, CAPTURE_FUEL as usize);
        let f = &mut self.functions[function];
        f.captures.push(capture);
        let index = u8::try_from(f.captures.len() - 1)
            .expect("the limit is a u8, so every index below it fits");
        f.upvalue_indices.insert(name.clone(), (index, is_cell));
        Ok((index, is_cell))
    }

    // --- functions and blocks --------------------------------------------------------------------------------

    fn function_proto(
        &mut self,
        params: &[Name],
        vararg: bool,
        body: &Block,
        line: u32,
        end_line: u32,
    ) -> Compile<Arc<Proto>> {
        self.enter()?;
        self.functions.push(FunctionState::new(vararg, line));
        if params.len() > MAX_LOCALS {
            return Err(self.limit(self.functions.len() - 1, MAX_LOCALS, "local variables"));
        }
        let first = self.alloc(params.len() as u32)?;
        for (i, param) in params.iter().enumerate() {
            self.declare_local(param.clone(), first + i as u8)?;
        }
        self.block(body, false, false)?;
        self.f().line = if line == 0 { 0 } else { end_line };
        self.emit(Op::Return { first: 0, count: 1 });
        // The parameters are in no block: they end with the function.
        let f = self.functions.last().expect("the function being compiled");
        for local in f.locals.iter().rev() {
            self.scope.end(&local.name);
        }
        let f = self.functions.pop().expect("the function being compiled");
        let proto = Proto {
            code: f.code,
            lines: f.lines.into_boxed_slice(),
            constants: f.constants,
            caches: (0..f.cache_count)
                .map(|_| AtomicU64::new(PIC_EMPTY))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            templates: f.templates.into_boxed_slice(),
            protos: f.protos,
            captures: f.captures.into_boxed_slice(),
            locals: f.infos.into_boxed_slice(),
            upvalue_names: upvalue_names(f.upvalue_indices).into_boxed_slice(),
            params: params.len() as u8,
            vararg,
            registers: f.registers as u8,
            pool_id: AtomicU32::new(u32::MAX),
            chunk: self.chunk.clone(),
            source: self.source,
            line,
            end_line,
            visited: AtomicU64::new(0),
        };
        let bytes = proto.bytes();
        self.heap.charge(bytes).map_err(ParseError::from_limit)?;
        self.charged_protos = self.charged_protos.saturating_add(bytes);
        self.leave();
        Ok(Arc::new(proto))
    }

    fn block(&mut self, block: &Block, is_loop: bool, is_repeat: bool) -> Compile<()> {
        self.begin_block(is_loop, is_repeat);
        self.statements(block)?;
        self.end_block()
    }

    fn begin_block(&mut self, is_loop: bool, is_repeat: bool) {
        let f = self.f();
        let state = BlockState {
            active: f.locals.len(),
            free: f.free,
            is_loop,
            is_repeat,
            breaks: Vec::new(),
            labels: BTreeMap::new(),
            gotos: BTreeMap::new(),
        };
        f.blocks.push(state);
    }

    fn statements(&mut self, block: &Block) -> Compile<()> {
        self.enter()?;
        // Where the labels that end the block begin; looked for once, since looking from each statement is quadratic
        // in a block of labels.
        let trailing_labels = block
            .statements
            .iter()
            .rposition(|s| !matches!(s, Statement::Label { .. }))
            .map_or(0, |last| last + 1);
        work::visit(Work::Steps, block.statements.len() - trailing_labels + 1);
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

    fn end_block(&mut self) -> Compile<()> {
        let block = self.f().blocks.pop().expect("a block");
        let f = self
            .functions
            .last_mut()
            .expect("a function being compiled");
        let end = f.code.len();
        for local in &f.locals[block.active..] {
            let info = &mut f.infos[local.info];
            info.end = info.end.min(end);
        }
        for local in f.locals[block.active..].iter().rev() {
            self.scope.end(&local.name);
        }
        f.locals.truncate(block.active);
        f.free = block.free;
        let breaks = block.breaks;
        if block.is_loop {
            self.patch_here(breaks);
        } else if !breaks.is_empty() {
            // A break inside a non-loop block belongs to the loop around it.
            let outer = self
                .f()
                .blocks
                .iter_mut()
                .rev()
                .find(|b| b.is_loop)
                .expect("break was checked to be in a loop");
            outer.breaks.extend(breaks);
        }
        let gotos = block.gotos;
        if gotos.is_empty() {
            return Ok(());
        }
        if !self.f().blocks.is_empty() {
            return self.propagate_gotos(gotos, block.active);
        }
        // The first unresolved goto in the source is the one reported.
        let (name, goto) = gotos
            .iter()
            .flat_map(|(name, list)| list.iter().map(move |goto| (name, goto)))
            .min_by_key(|(_, goto)| goto.jump)
            .expect("a pending goto");
        Err(self.syntax(
            goto.line,
            format!("undefined label '{}'", crate::shown(name)),
        ))
    }

    fn propagate_gotos(
        &mut self,
        gotos: BTreeMap<Name, Vec<PendingGoto>>,
        active: usize,
    ) -> Compile<()> {
        for (name, list) in gotos {
            // A jump can cross many blocks. Its token pays for recording it, so each transfer pays separately.
            let price = list.len() + name.len() / 8;
            self.pay(price as u64)?;
            work::visit(Work::Steps, price);
            let parent = self.f().blocks.last_mut().expect("an enclosing block");
            if let Some(&pc) = parent.labels.get(&name) {
                for goto in list {
                    self.patch(goto.jump, pc);
                }
                continue;
            }
            let moved = list.into_iter().map(|goto| PendingGoto {
                active: goto.active.min(active),
                ..goto
            });
            parent.gotos.entry(name).or_default().extend(moved);
        }
        Ok(())
    }

    fn statement(&mut self, statement: &Statement, at_end: bool) -> Compile<()> {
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
                    self.declare_local(name.clone(), base + i as u8)?;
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
                let start = self.pc();
                let exits = self.jump_if(condition, false)?;
                self.begin_block(true, false);
                self.statements(body)?;
                let back = self.jump();
                self.patch(back, start);
                self.patch_here(exits);
                self.end_block()
            }
            Statement::Repeat { body, condition } => {
                let start = self.pc();
                self.begin_block(true, true);
                self.begin_block(false, true);
                self.statements(body)?;
                let again = self.jump_if(condition, false)?;
                for jump in again {
                    self.patch(jump, start);
                }
                self.end_block()?;
                self.end_block()
            }
            Statement::If { arms, otherwise } => {
                let mut escapes = Vec::new();
                for (i, (condition, block)) in arms.iter().enumerate() {
                    let skip = self.jump_if(condition, false)?;
                    self.block(block, false, false)?;
                    if i + 1 < arms.len() || otherwise.is_some() {
                        escapes.push(self.jump());
                    }
                    self.patch_here(skip);
                }
                if let Some(block) = otherwise {
                    self.block(block, false, false)?;
                }
                self.patch_here(escapes);
                Ok(())
            }
            Statement::NumericFor {
                var,
                start,
                limit,
                step,
                body,
                line,
            } => self.numeric_for(var, start, limit, step.as_ref(), body, *line),
            Statement::GenericFor {
                names,
                values,
                body,
                line,
                call_line,
            } => self.generic_for(names, values, body, (*line, *call_line)),
            Statement::LocalFunction { name, body } => {
                self.f().line = body.line;
                let register = self.alloc(1)?;
                // A recursive function's cell must start empty even when this register held another local.
                if self.captured[self.declared] != CaptureMode::None {
                    self.emit(Op::LoadNil {
                        a: register,
                        count: 0,
                    });
                }
                let captured = self.declare_local(name.clone(), register)?;
                if captured {
                    let temp = self.alloc(1)?;
                    self.closure(body, temp)?;
                    self.emit(Op::SetCell {
                        cell: register,
                        b: temp,
                    });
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
                let jump = self.jump();
                self.f()
                    .blocks
                    .last_mut()
                    .expect("a block")
                    .breaks
                    .push(jump);
                Ok(())
            }
            Statement::Goto { label, line } => self.goto(label, *line),
            Statement::Label { name, line } => self.label(name, *line, at_end),
        }
    }

    /// A goto jumps to the label of the innermost block that has one of its name, as LuaJIT resolves them: a label of
    /// its own block seen already, else one later in its block or, when that block ends, in the enclosing ones.
    fn goto(&mut self, name: &Name, line: u32) -> Compile<()> {
        self.f().line = line;
        let jump = self.jump();
        let target = self
            .f()
            .blocks
            .last()
            .expect("a block")
            .labels
            .get(name)
            .copied();
        if let Some(pc) = target {
            self.patch(jump, pc);
            return Ok(());
        }
        let active = self.f().locals.len();
        self.f()
            .blocks
            .last_mut()
            .expect("a block")
            .gotos
            .entry(name.clone())
            .or_default()
            .push(PendingGoto { jump, active, line });
        Ok(())
    }

    fn label(&mut self, name: &Name, line: u32, at_end: bool) -> Compile<()> {
        if self
            .f()
            .blocks
            .last()
            .expect("a block")
            .labels
            .contains_key(name)
        {
            return Err(self.syntax(line, format!("duplicate label '{}'", crate::shown(name))));
        }
        let pc = self.pc();
        let block = self.f().blocks.last().expect("a block");
        // A label at the end of its block is outside the block's locals (not in a repeat, whose test sees them).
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
                    crate::shown(name),
                    crate::shown(local)
                );
                return Err(self.syntax(goto.line, message));
            }
            self.patch(goto.jump, pc);
        }
        self.f()
            .blocks
            .last_mut()
            .expect("a block")
            .labels
            .insert(name.clone(), pc);
        Ok(())
    }

    fn numeric_for(
        &mut self,
        var: &Name,
        start: &Expr,
        limit: &Expr,
        step: Option<&Expr>,
        body: &Block,
        line: u32,
    ) -> Compile<()> {
        self.f().line = line;
        let base = self.alloc(0)?;
        let r = self.alloc(1)?;
        self.expr_to_reg(start, r)?;
        let r = self.alloc(1)?;
        self.expr_to_reg(limit, r)?;
        let r = self.alloc(1)?;
        match step {
            Some(step) => self.expr_to_reg(step, r)?,
            None => {
                let k = self.constant(SlotVal::Number(1.0))?;
                self.emit(Op::LoadK { a: r, k });
            }
        }
        self.f().line = line;
        let prep = self.emit(Op::ForPrep { a: base, offset: 0 });
        self.begin_block(true, false);
        let body_start = self.pc();
        let register = self.alloc(1)?;
        self.declare_local(var.clone(), register)?;
        self.block(body, false, false)?;
        self.f().line = line;
        let back = self.emit(if step.is_none() {
            Op::ForLoop1 { a: base, offset: 0 }
        } else {
            Op::ForLoop { a: base, offset: 0 }
        });
        self.patch(back, body_start);
        self.patch(prep, back + 1);
        self.end_block()?;
        self.set_free(u32::from(base));
        Ok(())
    }

    fn generic_for(
        &mut self,
        names: &[Name],
        values: &[Expr],
        body: &Block,
        (line, call_line): (u32, u32),
    ) -> Compile<()> {
        self.f().line = line;
        let base = self.alloc(0)?;
        self.expr_list(values, 3)?;
        self.set_free(u32::from(base) + 3);
        let to_call = self.jump();
        self.begin_block(true, false);
        let body_start = self.pc();
        let first = self.alloc(names.len() as u32)?;
        for (i, name) in names.iter().enumerate() {
            self.declare_local(name.clone(), first + i as u8)?;
        }
        self.block(body, false, false)?;
        let call = self.pc();
        // The loop's names end with its body: the iterator call after it is not theirs.
        let f = self.f();
        for local in &f.locals[f.locals.len() - names.len()..] {
            f.infos[local.info].end = call;
        }
        self.patch(to_call, call);
        self.f().line = call_line;
        let f = self.alloc(3)?;
        self.set_free(u32::from(f));
        self.emit(Op::ForEachCall {
            a: base,
            results: names.len() as u8,
        });
        let back = self.emit(Op::ForEachLoop { a: base, offset: 0 });
        self.patch(back, body_start);
        self.end_block()?;
        self.set_free(u32::from(base));
        Ok(())
    }

    fn emit_store_var(&mut self, var: Var, source: u8) {
        match var {
            Var::Local(register, false) => {
                self.emit(Op::Move {
                    a: register,
                    b: source,
                });
            }
            Var::Local(register, true) => {
                self.emit(Op::SetCell {
                    cell: register,
                    b: source,
                });
            }
            Var::Upvalue(upvalue, is_cell) => {
                debug_assert!(is_cell, "assigned upvalues are always cells");
                self.emit(Op::SetUpvalue { upvalue, b: source });
            }
            Var::Global(k) => {
                self.emit_set_global(source, k);
            }
        }
    }

    fn assign(&mut self, targets: &[Expr], values: &[Expr]) -> Compile<()> {
        let base = self.free();
        if let ([target], [value]) = (targets, values) {
            match &target.kind {
                ExprKind::Name(name) => match self.resolve(name)? {
                    Var::Local(register, false) => self.expr_to_reg(value, register)?,
                    var => {
                        let v = self.expr_to_any(value)?;
                        self.emit_store_var(var, v);
                    }
                },
                ExprKind::Index(table, key) => {
                    let table = self.expr_to_any(table)?;
                    let key = self.expr_to_rk(key)?;
                    let value = self.expr_to_rk(value)?;
                    self.emit_set_table(table, key, value);
                }
                _ => unreachable!("the parser only builds names and indexes as targets"),
            }
            self.set_free(base);
            return Ok(());
        }
        // Several targets: the targets' tables and keys first, then every value, then the stores right to left.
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
        // A right-hand target can overwrite a local used as a key by a store to its left.
        // At most one copy of each affected key is needed before the stores.
        let saved_key_start = self.alloc(0)?;
        let mut overwritten = [false; MAX_REGISTERS as usize];
        let mut saved_keys = [None; MAX_REGISTERS as usize];
        for (var, key) in places.iter_mut().rev() {
            match (var, key) {
                (Var::Local(register, false), None) => overwritten[usize::from(*register)] = true,
                (_, Some(key)) if key.0 < Rk::CONSTANT && overwritten[usize::from(key.0)] => {
                    let register = key.0 as u8;
                    let saved = &mut saved_keys[usize::from(register)];
                    let copy = if let Some(copy) = *saved {
                        copy
                    } else {
                        let copy = self.alloc(1)?;
                        self.emit(Op::Move {
                            a: copy,
                            b: register,
                        });
                        *saved = Some(copy);
                        copy
                    };
                    *key = Rk(u16::from(copy));
                }
                _ => {}
            }
        }
        let first = self.alloc(0)?;
        self.expr_list(values, targets.len())?;
        for (i, (var, key)) in places.into_iter().enumerate().rev() {
            let source = first + i as u8;
            match (var, key) {
                (Var::Local(table, _), Some(key)) => {
                    self.emit_set_table(table, key, Rk(u16::from(source)));
                }
                (var, _) => self.emit_store_var(var, source),
            }
        }
        // The frame is scanned for GC roots even after the compiler reclaims these slots.
        if saved_key_start < first {
            self.emit(Op::LoadNil {
                a: saved_key_start,
                count: first - saved_key_start - 1,
            });
        }
        self.set_free(base);
        Ok(())
    }

    fn ret(&mut self, values: &[Expr]) -> Compile<()> {
        if let [single] = values {
            if matches!(single.kind, ExprKind::Call(..) | ExprKind::Method(..)) {
                let base = self.alloc(0)?;
                let args = self.call_setup(single)?;
                self.emit(Op::TailCall { func: base, args });
                self.emit(Op::Return {
                    first: base,
                    count: 0,
                });
                return Ok(());
            }
            if let ExprKind::Name(name) = &single.kind {
                if let Var::Local(register, false) = self.resolve(name)? {
                    self.emit(Op::Return {
                        first: register,
                        count: 2,
                    });
                    return Ok(());
                }
            }
        }
        let base = self.alloc(0)?;
        let open = values.last().is_some_and(Expr::is_multi);
        if open {
            self.expr_list_open(values)?;
            self.emit(Op::Return {
                first: base,
                count: 0,
            });
        } else {
            self.expr_list(values, values.len())?;
            self.emit(Op::Return {
                first: base,
                count: values.len() as u8 + 1,
            });
        }
        Ok(())
    }

    // --- expression lists ------------------------------------------------------------------------------------

    /// Evaluates `values` into `count` consecutive new registers (padding with nil, dropping extras).
    fn expr_list(&mut self, values: &[Expr], count: usize) -> Compile<()> {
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
            let first = self.alloc((count - given) as u32)?;
            self.emit(Op::LoadNil {
                a: first,
                count: (count - given - 1) as u8,
            });
        }
        self.set_free(base + count as u32);
        Ok(())
    }

    /// Evaluates `values` into consecutive new registers, the last giving all its values (setting the top).
    fn expr_list_open(&mut self, values: &[Expr]) -> Compile<()> {
        let (last, rest) = values.split_last().expect("an open list has a last value");
        for value in rest {
            self.expr_to_next(value)?;
        }
        self.multi(last, Want::All)
    }

    // --- calls -----------------------------------------------------------------------------------------------

    /// Puts the function and its arguments in new registers from the current free one; returns the `args` field.
    fn call_setup(&mut self, e: &Expr) -> Compile<u8> {
        let base = self.free();
        let args = match &e.kind {
            ExprKind::Call(function, args) => {
                let r = self.alloc(1)?;
                self.expr_to_reg(function, r)?;
                args
            }
            ExprKind::Method(object, name, args) => {
                let object = self.expr_to_any(object)?;
                self.method_setup(base, object, name)?;
                args
            }
            _ => unreachable!("a call"),
        };
        self.call_arguments(base, args, e.line)
    }

    fn method_setup(&mut self, base: u32, object: u8, name: &[u8]) -> Compile<()> {
        self.set_free(base);
        let a = self.alloc(2)?;
        let k = self.string_constant(name)?;
        if let Some((k16, cache)) = self.cached_key(k) {
            self.emit(Op::SelfField {
                a,
                object,
                k: k16,
                cache,
            });
        } else {
            let key = self.rk_constant(k)?;
            self.emit(Op::SelfMethod { a, object, key });
        }
        self.set_free(base + 2);
        Ok(())
    }

    fn call_arguments(&mut self, base: u32, args: &[Expr], line: u32) -> Compile<u8> {
        self.f().line = line;
        let open = args.last().is_some_and(Expr::is_multi);
        let field = if open {
            self.expr_list_open(args)?;
            0
        } else {
            for arg in args {
                self.expr_to_next(arg)?;
            }
            (self.free() - base) as u8
        };
        self.f().line = line;
        Ok(field)
    }

    /// Calls `e` with results from the current free register.
    fn call(&mut self, e: &Expr, want: Want) -> Compile<()> {
        let base = self.alloc(0)?;
        let args = self.call_setup(e)?;
        self.emit(Op::Call {
            func: base,
            args,
            results: want.encode(),
        });
        self.set_free(u32::from(base));
        Ok(())
    }

    /// A call or `...` giving `want` values from the current free register (`All` sets the top).
    fn multi(&mut self, e: &Expr, want: Want) -> Compile<()> {
        let base = self.free();
        match e.kind {
            ExprKind::Dots => {
                if !self.vararg() {
                    return Err(self.syntax(
                        e.line,
                        "cannot use '...' outside a vararg function near '...'",
                    ));
                }
                let a = self.alloc(0)?;
                self.emit(Op::VarArg {
                    a,
                    count: want.encode(),
                });
            }
            _ => self.call(e, want)?,
        }
        if let Want::Fixed(n) = want {
            self.set_free(base);
            self.alloc(u32::from(n))?;
        }
        Ok(())
    }

    fn vararg(&self) -> bool {
        self.functions
            .last()
            .expect("a function being compiled")
            .vararg
    }

    // --- single expressions ----------------------------------------------------------------------------------

    fn expr_to_next(&mut self, e: &Expr) -> Compile<u8> {
        let r = self.alloc(1)?;
        self.expr_to_reg(e, r)?;
        Ok(r)
    }

    /// A register holding `e`'s value: a plain local's own register, or a new one.
    fn expr_to_any(&mut self, e: &Expr) -> Compile<u8> {
        if let ExprKind::Name(name) = &e.kind {
            if let Var::Local(register, false) = self.resolve(name)? {
                return Ok(register);
            }
        }
        self.expr_to_next(e)
    }

    fn rk_constant(&mut self, k: u32) -> Compile<Rk> {
        if k <= Rk::MAX_CONSTANT {
            return Ok(Rk(Rk::CONSTANT + k as u16));
        }
        let r = self.alloc(1)?;
        self.emit(Op::LoadK { a: r, k });
        Ok(Rk(u16::from(r)))
    }

    fn expr_to_rk(&mut self, e: &Expr) -> Compile<Rk> {
        if let Some(value) = self.constant_of(e)? {
            let k = self.constant(value)?;
            return self.rk_constant(k);
        }
        Ok(Rk(u16::from(self.expr_to_any(e)?)))
    }

    /// Whether an expression that needs the registers above its target, or writes it before reading every operand,
    /// must go through a new register: unless the target is the newest register and no local's.
    fn needs_temp(&mut self, register: u8) -> bool {
        if u32::from(register) + 1 != self.free() {
            return true;
        }
        // Locals sit in the registers in the order they were declared, so a binary search finds the register's owner
        // (a scan of up to 200 locals for each expression would be most of the compile of one-line statements).
        let locals = &self.f().locals;
        debug_assert!(
            locals
                .windows(2)
                .all(|pair| pair[0].register < pair[1].register),
            "active locals have rising registers"
        );
        let at = locals.partition_point(|l| l.register < register);
        locals.get(at).is_some_and(|l| l.register == register)
    }

    fn expr_to_reg(&mut self, e: &Expr, reg: u8) -> Compile<()> {
        self.enter()?;
        let saved = self.free();
        self.f().line = e.line;
        if let Some(value) = self.constant_of(e)? {
            match value {
                SlotVal::Nil => {
                    self.emit(Op::LoadNil { a: reg, count: 0 });
                }
                SlotVal::Boolean(b) => {
                    self.emit(Op::LoadBool {
                        a: reg,
                        value: b,
                        skip: false,
                    });
                }
                _ => {
                    let k = self.constant(value)?;
                    self.emit(Op::LoadK { a: reg, k });
                }
            }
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
                self.emit(Op::Move { a: reg, b: temp });
            }
            ExprKind::Dots => {
                self.set_free(u32::from(reg));
                self.multi(e, Want::Fixed(1))?;
            }
            ExprKind::Call(..) | ExprKind::Method(..) => {
                self.set_free(u32::from(reg));
                self.multi(e, Want::Fixed(1))?;
            }
            ExprKind::Table(fields) => self.table(fields, reg)?,
            ExprKind::Function(body) => self.closure(body, reg)?,
            ExprKind::Name(name) => match self.resolve(name)? {
                Var::Local(register, false) => {
                    if register != reg {
                        self.emit(Op::Move {
                            a: reg,
                            b: register,
                        });
                    }
                }
                Var::Local(register, true) => {
                    self.emit(Op::GetCell {
                        a: reg,
                        cell: register,
                    });
                }
                Var::Upvalue(upvalue, true) => {
                    self.emit(Op::GetUpvalue { a: reg, upvalue });
                }
                Var::Upvalue(upvalue, false) => {
                    self.emit(Op::GetUpvalueVal { a: reg, upvalue });
                }
                Var::Global(k) => {
                    self.emit_get_global(reg, k);
                }
            },
            ExprKind::Index(table, key) => {
                if let (ExprKind::Name(obj), ExprKind::String(field)) = (&table.kind, &key.kind) {
                    if let Var::Upvalue(upvalue, false) = self.resolve(obj)? {
                        let k = self.string_constant(field)?;
                        if let Ok(k) = u16::try_from(k) {
                            if let Some(cache) = self.alloc_cache() {
                                self.f().line = e.line;
                                self.emit(Op::GetUpvalueField {
                                    a: reg,
                                    upvalue,
                                    k,
                                    cache,
                                });
                                self.set_free(saved);
                                self.leave();
                                return Ok(());
                            }
                        }
                    }
                }
                let table = self.expr_to_any(table)?;
                let key = self.expr_to_rk(key)?;
                self.f().line = e.line;
                self.emit_get_table(reg, table, key);
            }
            ExprKind::Paren(inner) => self.expr_to_reg(inner, reg)?,
            ExprKind::Unary(op, inner) => {
                let b = self.expr_to_any(inner)?;
                self.f().line = e.line;
                self.emit(match op {
                    UnOp::Neg => Op::Neg { a: reg, b },
                    UnOp::Not => Op::Not { a: reg, b },
                    UnOp::Len => Op::Len { a: reg, b },
                });
            }
            ExprKind::Binary(op, _, _) => match op {
                BinOp::And | BinOp::Or => self.logical_to_reg(e, *op, reg)?,
                BinOp::Concat => self.concat_to_reg(e, reg)?,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    let jumps = self.jump_if(e, true)?;
                    self.emit(Op::LoadBool {
                        a: reg,
                        value: false,
                        skip: true,
                    });
                    self.patch_here(jumps);
                    self.emit(Op::LoadBool {
                        a: reg,
                        value: true,
                        skip: false,
                    });
                }
                _ => self.arith_to_reg(e, reg)?,
            },
            ExprKind::Nil
            | ExprKind::True
            | ExprKind::False
            | ExprKind::Number(_)
            | ExprKind::String(_) => unreachable!("folded above"),
        }
        self.set_free(saved);
        self.leave();
        Ok(())
    }

    /// Compiles a flat chain in source order with one register for the successive results. Each suffix owns only
    /// the scratch space for its own key or arguments. The caller handles open results of a final call separately.
    fn suffix_chain_to_reg(&mut self, e: &Expr, reg: u8) -> Compile<()> {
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
        let mut written = result;
        let last = suffixes.len() - 1;
        for (index, suffix) in suffixes.into_iter().rev().enumerate() {
            self.f().line = suffix.line;
            match &suffix.kind {
                ExprKind::Index(_, key) => {
                    let key = self.expr_to_rk(key)?;
                    self.f().line = suffix.line;
                    let target = if index == last { reg } else { result };
                    self.emit_get_table(target, result, key);
                    written = target;
                }
                ExprKind::Call(_, args) | ExprKind::Method(_, _, args) => {
                    if let ExprKind::Method(_, name, _) = &suffix.kind {
                        self.method_setup(base, result, name)?;
                    }
                    let args = self.call_arguments(base, args, suffix.line)?;
                    self.emit(Op::Call {
                        func: result,
                        args,
                        results: Want::Fixed(1).encode(),
                    });
                    written = result;
                }
                _ => unreachable!("a suffix"),
            }
            self.set_free(base + 1);
        }
        if written != reg {
            self.emit(Op::Move { a: reg, b: written });
        }
        Ok(())
    }

    /// `a op b op c ...` for the arithmetic operators, as a loop down the left spine.
    fn arith_to_reg(&mut self, e: &Expr, reg: u8) -> Compile<()> {
        let mut spine = Vec::new();
        let mut node = e;
        while let ExprKind::Binary(op, left, right) = &node.kind {
            let Some(arith) = is_arith(*op) else { break };
            spine.push((arith, right.as_ref(), node.line));
            node = left;
        }
        let saved = self.free();
        let mut accumulator = self.expr_to_rk(node)?;
        let temp = if spine.len() > 1 {
            Some(self.alloc(1)?)
        } else {
            None
        };
        let steps = spine.len();
        for (i, (op, right, line)) in spine.into_iter().rev().enumerate() {
            let c = self.expr_to_rk(right)?;
            self.f().line = line;
            let a = if i + 1 == steps {
                reg
            } else {
                temp.expect("a temporary for a chain")
            };
            self.emit(
                match (op, accumulator.0 < Rk::CONSTANT, c.0 < Rk::CONSTANT) {
                    (ArithOp::Add, true, true) => Op::AddRR {
                        a,
                        b: accumulator.0 as u8,
                        c: c.0 as u8,
                    },
                    (ArithOp::Add, true, false) => Op::AddRK {
                        a,
                        b: accumulator.0 as u8,
                        k: c.0 - Rk::CONSTANT,
                    },
                    (ArithOp::Add, ..) => Op::Add {
                        a,
                        b: accumulator,
                        c,
                    },
                    (ArithOp::Sub, true, true) => Op::SubRR {
                        a,
                        b: accumulator.0 as u8,
                        c: c.0 as u8,
                    },
                    (ArithOp::Sub, true, false) => Op::SubRK {
                        a,
                        b: accumulator.0 as u8,
                        k: c.0 - Rk::CONSTANT,
                    },
                    (ArithOp::Sub, ..) => Op::Sub {
                        a,
                        b: accumulator,
                        c,
                    },
                    (ArithOp::Mul, true, true) => Op::MulRR {
                        a,
                        b: accumulator.0 as u8,
                        c: c.0 as u8,
                    },
                    (ArithOp::Mul, true, false) => Op::MulRK {
                        a,
                        b: accumulator.0 as u8,
                        k: c.0 - Rk::CONSTANT,
                    },
                    (ArithOp::Mul, ..) => Op::Mul {
                        a,
                        b: accumulator,
                        c,
                    },
                    (ArithOp::Div, true, true) => Op::DivRR {
                        a,
                        b: accumulator.0 as u8,
                        c: c.0 as u8,
                    },
                    (ArithOp::Div, true, false) => Op::DivRK {
                        a,
                        b: accumulator.0 as u8,
                        k: c.0 - Rk::CONSTANT,
                    },
                    (ArithOp::Div, ..) => Op::Div {
                        a,
                        b: accumulator,
                        c,
                    },
                    (ArithOp::Mod, true, true) => Op::ModRR {
                        a,
                        b: accumulator.0 as u8,
                        c: c.0 as u8,
                    },
                    (ArithOp::Mod, true, false) => Op::ModRK {
                        a,
                        b: accumulator.0 as u8,
                        k: c.0 - Rk::CONSTANT,
                    },
                    (ArithOp::Mod, ..) => Op::Mod {
                        a,
                        b: accumulator,
                        c,
                    },
                    (ArithOp::Pow, ..) => Op::Pow {
                        a,
                        b: accumulator,
                        c,
                    },
                },
            );
            accumulator = Rk(u16::from(a));
            let keep = temp.map_or(saved, |t| u32::from(t) + 1);
            self.set_free(keep);
        }
        self.set_free(saved);
        Ok(())
    }

    /// `a .. b .. c ...` (right-associative): every operand in consecutive registers, one `Concat`.
    fn concat_to_reg(&mut self, e: &Expr, reg: u8) -> Compile<()> {
        let mut operands = Vec::new();
        let mut node = e;
        while let ExprKind::Binary(BinOp::Concat, left, right) = &node.kind {
            operands.push(left.as_ref());
            node = right;
        }
        operands.push(node);
        let first = self.free() as u8;
        for operand in &operands {
            self.expr_to_next(operand)?;
        }
        let last = first + (operands.len() - 1) as u8;
        self.f().line = e.line;
        self.emit(Op::Concat {
            a: reg,
            first,
            last,
        });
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

    /// `a and b and ...` or `a or b or ...` into `reg`, as a loop down the left spine.
    fn logical_to_reg(&mut self, e: &Expr, op: BinOp, reg: u8) -> Compile<()> {
        let (first, rights) = Self::logical_spine(e, op);
        let target = if self.needs_temp(reg) {
            self.alloc(1)?
        } else {
            reg
        };
        self.expr_to_reg(first, target)?;
        let mut ends = Vec::new();
        for right in rights {
            // `and` stops at the first false value, `or` at the first true one.
            self.emit(Op::Test {
                a: target,
                expect: op == BinOp::Or,
                clear: false,
            });
            ends.push(self.jump());
            self.expr_to_reg(right, target)?;
        }
        self.patch_here(ends);
        if target != reg {
            self.emit(Op::Move { a: reg, b: target });
        }
        Ok(())
    }

    /// Code that jumps (to the returned jumps, patched by the caller) exactly when `e`'s truth is `when`, and
    /// falls through otherwise.
    fn jump_if(&mut self, e: &Expr, when: bool) -> Compile<Vec<usize>> {
        self.enter()?;
        let saved = self.free();
        self.f().line = e.line;
        let jumps = match &e.kind {
            ExprKind::Nil | ExprKind::False => {
                if when {
                    Vec::new()
                } else {
                    vec![self.jump()]
                }
            }
            ExprKind::True | ExprKind::Number(_) | ExprKind::String(_) => {
                if when {
                    vec![self.jump()]
                } else {
                    Vec::new()
                }
            }
            ExprKind::Unary(UnOp::Not, inner) => self.jump_if(inner, !when)?,
            ExprKind::Paren(inner) => self.jump_if(inner, when)?,
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), _, _) => {
                let (first, rights) = Self::logical_spine(e, *op);
                // `or` jumps out when an operand is true; `and` when one is false.
                let decisive = *op == BinOp::Or;
                let (last, mid) = rights.split_last().expect("two operands at least");
                let mut out = Vec::new();
                let mut past = Vec::new();
                for operand in std::iter::once(first).chain(mid.iter().copied()) {
                    let jumps = self.jump_if(operand, decisive)?;
                    if decisive == when {
                        out.extend(jumps);
                    } else {
                        past.extend(jumps);
                    }
                }
                out.extend(self.jump_if(last, when)?);
                self.patch_here(past);
                out
            }
            ExprKind::Binary(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                left,
                right,
            ) => {
                let (kind, swap, negate) = match op {
                    BinOp::Eq => (0u8, false, false),
                    BinOp::Ne => (0, false, true),
                    BinOp::Lt => (1, false, false),
                    BinOp::Le => (2, false, false),
                    BinOp::Gt => (1, true, false),
                    _ => (2, true, false),
                };
                let b = self.expr_to_rk(left)?;
                let c = self.expr_to_rk(right)?;
                let (b, c) = if swap { (c, b) } else { (b, c) };
                let clear = u8::from(b.0 < Rk::CONSTANT && u32::from(b.0) >= saved)
                    | (u8::from(c.0 < Rk::CONSTANT && u32::from(c.0) >= saved) << 1);
                self.f().line = e.line;
                let expect = when != negate;
                self.emit(match kind {
                    0 => Op::Eq {
                        b,
                        c,
                        expect,
                        clear,
                    },
                    1 => Op::Lt {
                        b,
                        c,
                        expect,
                        clear,
                    },
                    _ => Op::Le {
                        b,
                        c,
                        expect,
                        clear,
                    },
                });
                vec![self.jump()]
            }
            _ => {
                let a = self.expr_to_any(e)?;
                let clear = u32::from(a) >= saved;
                self.emit(Op::Test {
                    a,
                    expect: when,
                    clear,
                });
                vec![self.jump()]
            }
        };
        self.set_free(saved);
        self.leave();
        Ok(jumps)
    }

    fn flush_list(&mut self, table: u8, pending: &mut u32, stored: &mut u32) {
        if *pending > 0 {
            self.emit(Op::SetList {
                table,
                count: *pending as u8 + 1,
                start: *stored + 1,
            });
            *stored += *pending;
            *pending = 0;
            self.set_free(u32::from(table) + 1);
        }
    }

    fn try_dup_table(&mut self, fields: &[Field], reg: u8) -> Compile<bool> {
        let len = fields.len();
        if len == 0
            || len > 16
            || self.free() != u32::from(reg) + 1
            || u32::from(reg) + 1 + len as u32 > MAX_REGISTERS
        {
            return Ok(false);
        }
        // Check eligibility before interning anything: all fields must be distinct string literal keys
        // (excluding "__mode" and "__gc" which need full raw_set_budgeted metatable hooks).
        let mut raw_keys: Vec<&[u8]> = Vec::with_capacity(len);
        for field in fields {
            let Field::Keyed(key_expr, _) = field else {
                return Ok(false);
            };
            let ExprKind::String(bytes) = &key_expr.kind else {
                return Ok(false);
            };
            let bytes: &[u8] = bytes.as_ref();
            if bytes == b"__mode" || bytes == b"__gc" {
                return Ok(false);
            }
            if raw_keys.contains(&bytes) {
                return Ok(false);
            }
            raw_keys.push(bytes);
        }
        let mut keys = Vec::with_capacity(len);
        for bytes in raw_keys {
            let ks = self.heap.intern(bytes).map_err(ParseError::from_limit)?;
            // Root every template key in `Proto::constants` so GC traces it automatically.
            let _ = self.constant(SlotVal::String(ks))?;
            keys.push(ks);
        }
        let template = self.f().templates.len() as u32;
        self.f().templates.push(TableTemplate {
            keys: keys.into_boxed_slice(),
        });
        for field in fields {
            let Field::Keyed(_, value) = field else {
                unreachable!("checked above")
            };
            self.expr_to_next(value)?;
        }
        self.emit(Op::DupTable { a: reg, template });
        self.set_free(u32::from(reg) + 1);
        Ok(true)
    }

    fn table(&mut self, fields: &[Field], reg: u8) -> Compile<()> {
        if self.try_dup_table(fields, reg)? {
            return Ok(());
        }
        let array = fields
            .iter()
            .filter(|f| matches!(f, Field::Positional(_)))
            .count();
        let hash = fields.len() - array;
        self.emit(Op::NewTable {
            a: reg,
            array: array.min(u16::MAX as usize) as u16,
            hash: hash.min(u16::MAX as usize) as u16,
        });
        let mut pending = 0u32;
        let mut stored = 0u32;
        for (i, field) in fields.iter().enumerate() {
            match field {
                Field::Positional(value) => {
                    let last = i + 1 == fields.len();
                    if last && value.is_multi() {
                        self.multi(value, Want::All)?;
                        self.emit(Op::SetList {
                            table: reg,
                            count: 0,
                            start: stored + 1,
                        });
                        self.set_free(u32::from(reg) + 1);
                        return Ok(());
                    }
                    self.expr_to_next(value)?;
                    pending += 1;
                    if pending == FIELDS_PER_FLUSH {
                        self.flush_list(reg, &mut pending, &mut stored);
                    }
                }
                Field::Keyed(key, value) => {
                    // Store in source order, as LuaJIT's constructors do: positional items first.
                    self.flush_list(reg, &mut pending, &mut stored);
                    let saved = self.free();
                    let key = self.expr_to_rk(key)?;
                    let value = self.expr_to_rk(value)?;
                    self.emit_set_table(reg, key, value);
                    self.set_free(saved);
                }
            }
        }
        self.flush_list(reg, &mut pending, &mut stored);
        self.set_free(u32::from(reg) + 1);
        Ok(())
    }

    fn closure(&mut self, body: &FunctionBody, reg: u8) -> Compile<()> {
        let proto = self.function_proto(
            &body.params,
            body.vararg,
            &body.body,
            body.line,
            body.end_line,
        )?;
        let f = self.f();
        let index = f.protos.len() as u32;
        f.protos.push(proto);
        f.line = body.line;
        self.emit(Op::Closure {
            a: reg,
            proto: index,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_beyond_u16_do_not_reserve_inline_caches() {
        let mut heap = Heap::new(1 << 24, [17, 19], 1);
        let source = heap.intern(b"test").unwrap();
        let mut compiler = Compiler {
            heap: &mut heap,
            functions: vec![FunctionState::new(false, 1)],
            scope: ScopeIndex::new(),
            captured: Vec::new(),
            declared: 0,
            chunk: "test".into(),
            source,
            depth: 0,
            max_depth: 100,
            max_upvalues: 60,
            charged_protos: 0,
        };
        let last_cached = u32::from(u16::MAX);
        let long = last_cached + 1;
        compiler
            .f()
            .constants
            .resize(long as usize, SlotVal::Number(0.0));
        compiler.emit_get_global(0, last_cached);
        compiler.emit_get_global(0, long);
        compiler.emit_set_global(0, long);
        assert!(compiler.method_setup(0, 0, b"method").is_ok());
        assert_eq!(compiler.f().cache_count, 1);
    }

    #[test]
    fn suffix_index_chain_writes_directly_to_local_without_trailing_move() {
        let mut lua = crate::Lua::new(
            crate::Limits::DEFAULT,
            crate::Keys {
                hash: [17, 19],
                random: 0,
            },
        )
        .unwrap();
        let crate::Value::Function(func) = lua
            .load(
                "suffix_local_target",
                b"local t, x = ...; x = t.a.b; x = t[x][x]; return x",
            )
            .unwrap()
        else {
            panic!("expected Lua function");
        };
        let crate::heap::Function::Lua { proto, .. } =
            lua.vm().heap.functions.get(func.0.to_local())
        else {
            panic!("expected Lua prototype");
        };
        assert!(
            !proto.code.iter().any(|op| matches!(op, Op::Move { .. })),
            "final index in a suffix chain should write directly into the target local: {:?}",
            proto.code
        );

        let values = lua
            .exec(
                "suffix_local_target_run",
                br#"
                local t = { a = { b = 7 } }
                t[1] = { [1] = 42 }
                function t:step(k) return self[k] end
                local x = 1
                x = t[x][x]
                local y = 0
                y = t.a.b
                local z = 1
                z = t:step(z)[z]
                local w = 1
                w = t:step(w)
                return x, y, z, w[1]
                "#,
            )
            .unwrap();
        assert_eq!(
            values,
            vec![
                crate::Value::Number(42.0),
                crate::Value::Number(7.0),
                crate::Value::Number(42.0),
                crate::Value::Number(42.0),
            ]
        );
    }
}
