//! The syntax tree to register bytecode.
//!
//! A local that a nested function captures lives in a heap cell from its declaration on (a resolver pass finds
//! them first), so a closure shares the variable itself, each loop iteration gets a fresh one, and nothing needs
//! closing when a scope ends. Long left-associative chains (`a + b + c ...`, `x or y or z ...`) compile in loops;
//! other nesting is bounded by `Limits::syntax_depth`.
//!
//! Semantic validation, local/upvalue limits, and register-pressure checks in this module are mirrored by
//! `crates/luagee_syntax/src/check.rs`; keep both in lockstep when changing compile-time checks or register
//! allocation.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;

use crate::Limit;
use crate::heap::Heap;
use crate::proto::{
    AUX_LINE_BIT, ArithOp, CMP_EQ, CMP_LE, CMP_LT, Capture, FieldSite, LocalInfo, OP_ADD_KR,
    OP_ADD_RK, OP_ADD_RR, OP_ARITH_AUX, OP_CALL, OP_CLOSURE, OP_CLOSURE_LONG, OP_CMP_AUX,
    OP_CONCAT, OP_DIV_KR, OP_DIV_RK, OP_DIV_RR, OP_DUPTABLE, OP_DUPTABLE_LONG, OP_EQ_RK, OP_EQ_RR,
    OP_FOREACH_CALL, OP_FOREACH_LOOP, OP_FOREACH_LOOP_LONG, OP_FORLOOP, OP_FORLOOP_LONG,
    OP_FORLOOP1, OP_FORLOOP1_LONG, OP_FORPREP, OP_FUEL_LONG, OP_GETCELL, OP_GETFIELD,
    OP_GETFIELD_LONG, OP_GETGLOBAL, OP_GETGLOBAL_LONG, OP_GETTABLE_AUX, OP_GETTABLE_K,
    OP_GETTABLE_R, OP_GETUPVAL, OP_GETUPVAL_FIELD, OP_GETUPVAL_FIELD_LONG, OP_GETUPVAL_VAL,
    OP_JUMP, OP_LE_KR, OP_LE_RK, OP_LE_RR, OP_LEN, OP_LOADBOOL, OP_LOADK, OP_LOADK_LONG,
    OP_LOADNIL, OP_LT_KR, OP_LT_RK, OP_LT_RR, OP_MOD_RK, OP_MOD_RR, OP_MOVE, OP_MUL_KR, OP_MUL_RK,
    OP_MUL_RR, OP_NEG, OP_NEWCELL, OP_NEWTABLE, OP_NEWTABLE_LONG, OP_NOT, OP_RETURN, OP_SELFFIELD,
    OP_SELFFIELD_LONG, OP_SELFMETHOD_AUX, OP_SETCELL, OP_SETFIELD, OP_SETFIELD_LONG, OP_SETGLOBAL,
    OP_SETGLOBAL_LONG, OP_SETLIST, OP_SETLIST_LONG, OP_SETTABLE_AUX, OP_SETTABLE_KR,
    OP_SETTABLE_RK, OP_SETTABLE_RR, OP_SETUPVAL, OP_SUB_KR, OP_SUB_RK, OP_SUB_RR, OP_TAILCALL,
    OP_TEST, OP_VARARG, Op, PIC_EMPTY, Proto, Rk, TableTemplate, cmp_flags, test_flags,
};
use crate::value::{LocalHandle, SlotKind, SlotVal};
use crate::vm::LuaError;
use crate::work::{self, Work, WorkRecorder};
use luagee_syntax::fuel::{self as ast_fuel, BlockPlan, FuelAnalyzer};
use luagee_syntax::{
    BinOp, Block, CaptureMode, Expr, ExprKind, Field, FunctionBody, MAX_LOCALS, MAX_REGISTERS,
    Name, ParseError, ParsedChunk, ScopeIndex, Statement, SyntaxError, UnOp,
};

type Compile<T> = Result<T, ParseError>;

fn from_limit(error: LuaError) -> ParseError {
    match error {
        LuaError::Limit(limit) => ParseError::Limit(limit),
        LuaError::Runtime(_) => {
            unreachable!("limit-bounded compiler work only fails at a limit")
        }
    }
}

/// Values a table constructor stores per `SetList`.
const FIELDS_PER_FLUSH: u32 = 50;
/// The fuel a function pays for each upvalue it takes: the name is copied and indexed and the capture listed in it,
/// and a name used deep inside nested functions is taken by each of them. The work is bounded by the limits (functions
/// nested x upvalues), not by the size of the source, so it is paid for as it is done.
pub(super) const CAPTURE_FUEL: u64 = luagee_core::fuel::CAPTURE_FUEL;

/// Compiles a chunk: a vararg function of no parameters, returning its root `Proto` and total `Proto` bytes charged.
pub(crate) fn compile(
    parsed: ParsedChunk,
    chunk: Arc<str>,
    source: LocalHandle,
    heap: &mut Heap,
    max_depth: u32,
    max_upvalues: u8,
) -> Compile<(Arc<Proto>, usize)> {
    let fuel_analyzer = FuelAnalyzer::for_chunk(&parsed.block, &parsed.captured);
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
        fuel_analyzer,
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
    sites: Vec<LocalHandle>,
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
            sites: Vec::new(),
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
    /// Canonical AST-segment static fuel analyzer (shared with `luagee_aot`).
    fuel_analyzer: FuelAnalyzer,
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

    fn emit_aux(&mut self, op: Op, aux: u32) -> usize {
        let f = self.f();
        let pc = f.code.len();
        let line = f.line;
        f.code.push(op);
        f.lines.push(line);
        f.code.push(Op::aux(aux));
        f.lines.push(line | AUX_LINE_BIT);
        pc
    }

    fn emit_fuel(&mut self, cost: u32) {
        if cost == 0 {
            return;
        }
        if cost <= 0x00ff_ffff {
            self.emit(Op::fuel(cost));
        } else {
            self.emit_aux(Op::a_only(OP_FUEL_LONG, 0), cost);
        }
    }

    fn emit_load_k(&mut self, a: u8, k: u32) {
        if let Ok(k16) = u16::try_from(k) {
            self.emit(Op::ad(OP_LOADK, a, k16));
        } else {
            self.emit_aux(Op::a_only(OP_LOADK_LONG, a), k);
        }
    }

    fn alloc_site(&mut self, k: u32) -> Option<u16> {
        let _ = u16::try_from(k).ok()?;
        let f = self.f();
        let ks = f
            .constants
            .get(k as usize)
            .copied()
            .and_then(SlotVal::as_string)?;
        let slot = u16::try_from(f.sites.len()).ok()?;
        f.sites.push(ks);
        Some(slot)
    }

    fn emit_field_site(&mut self, op_short: u8, op_long: u8, a: u8, b: u8, site: u16) {
        if let Ok(s8) = u8::try_from(site) {
            self.emit(Op::abc(op_short, a, b, s8));
        } else {
            self.emit_aux(Op::ab(op_long, a, b), u32::from(site));
        }
    }

    fn emit_get_global(&mut self, a: u8, k: u32) {
        if let Some(site) = self.alloc_site(k) {
            self.emit(Op::ad(OP_GETGLOBAL, a, site));
        } else {
            self.emit_aux(Op::a_only(OP_GETGLOBAL_LONG, a), k);
        }
    }

    fn emit_set_global(&mut self, b: u8, k: u32) {
        if let Some(site) = self.alloc_site(k) {
            self.emit(Op::ad(OP_SETGLOBAL, b, site));
        } else {
            self.emit_aux(Op::a_only(OP_SETGLOBAL_LONG, b), k);
        }
    }

    fn string_key_index(&mut self, key: Rk) -> Option<u32> {
        if key.0 < Rk::CONSTANT {
            return None;
        }
        let idx = usize::from(key.0 - Rk::CONSTANT);
        if self.f().constants.get(idx).is_some_and(|v| v.is_string()) {
            u32::try_from(idx).ok()
        } else {
            None
        }
    }

    fn emit_get_table(&mut self, a: u8, table: u8, key: Rk) {
        if let Some(k) = self.string_key_index(key) {
            if let Some(site) = self.alloc_site(k) {
                self.emit_field_site(OP_GETFIELD, OP_GETFIELD_LONG, a, table, site);
                return;
            }
        }
        if key.0 < Rk::CONSTANT {
            self.emit(Op::abc(OP_GETTABLE_R, a, table, key.0 as u8));
        } else if let Ok(k8) = u8::try_from(key.0 - Rk::CONSTANT) {
            self.emit(Op::abc(OP_GETTABLE_K, a, table, k8));
        } else {
            self.emit_aux(Op::ab(OP_GETTABLE_AUX, a, table), u32::from(key.0));
        }
    }

    fn emit_set_table(&mut self, table: u8, key: Rk, value: Rk) {
        if value.0 < Rk::CONSTANT {
            if let Some(k) = self.string_key_index(key) {
                if let Some(site) = self.alloc_site(k) {
                    self.emit_field_site(OP_SETFIELD, OP_SETFIELD_LONG, table, value.0 as u8, site);
                    return;
                }
            }
        }
        if key.0 < Rk::CONSTANT && value.0 < Rk::CONSTANT {
            self.emit(Op::abc(OP_SETTABLE_RR, table, key.0 as u8, value.0 as u8));
        } else if key.0 < Rk::CONSTANT
            && let Ok(k8) = u8::try_from(value.0 - Rk::CONSTANT)
        {
            self.emit(Op::abc(OP_SETTABLE_RK, table, key.0 as u8, k8));
        } else if value.0 < Rk::CONSTANT
            && key.0 >= Rk::CONSTANT
            && let Ok(k8) = u8::try_from(key.0 - Rk::CONSTANT)
        {
            self.emit(Op::abc(OP_SETTABLE_KR, table, k8, value.0 as u8));
        } else {
            let aux = u32::from(key.0) | (u32::from(value.0) << 16);
            self.emit_aux(Op::a_only(OP_SETTABLE_AUX, table), aux);
        }
    }

    fn pc(&mut self) -> usize {
        self.f().code.len()
    }

    fn jump(&mut self) -> usize {
        self.emit(Op::jump(0))
    }

    fn loop_back_offset(here: usize, target: usize) -> Option<i32> {
        let offset = target as i128 - (here as i128 + 2);
        i32::try_from(offset).ok()
    }

    /// Points the jump at `from` to `to`.
    fn patch(&mut self, from: usize, to: usize) -> Compile<()> {
        let line = self.f().line;
        let code = &mut self.f().code;
        match code[from].op() {
            OP_JUMP => {
                let offset = to as i128 - from as i128 - 1;
                if !(-(1i128 << 23)..(1i128 << 23)).contains(&offset) {
                    return Err(self.syntax(line, "control structure too long"));
                }
                code[from] = Op::jump(offset as i32);
            }
            OP_FORPREP => {
                let offset = to as i128 - from as i128 - 2;
                let Ok(offset) = i32::try_from(offset) else {
                    return Err(self.syntax(line, "control structure too long"));
                };
                code[from + 1] = Op::aux(offset as u32);
            }
            other => unreachable!("patching opcode {other}"),
        }
        Ok(())
    }

    fn emit_loop_back(&mut self, op_short: u8, op_long: u8, a: u8, target: usize) -> Compile<()> {
        let here = self.pc();
        let back = (here + 1) - target;
        if let Ok(d) = u16::try_from(back) {
            self.emit(Op::ad(op_short, a, d));
        } else {
            let line = self.f().line;
            let Some(offset) = Self::loop_back_offset(here, target) else {
                return Err(self.syntax(line, "control structure too long"));
            };
            self.emit_aux(Op::a_only(op_long, a), offset as u32);
        }
        Ok(())
    }

    fn patch_here(&mut self, jumps: Vec<usize>) -> Compile<()> {
        let here = self.pc();
        for jump in jumps {
            self.patch(jump, here)?;
        }
        Ok(())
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
        let existing = match value.decode() {
            SlotKind::Number(n) => f.numbers.get(&n.to_bits()).copied(),
            SlotKind::String(s) => f.strings.get(&s).copied(),
            SlotKind::Nil => f.nil,
            SlotKind::Boolean(b) => f.booleans[usize::from(b)],
            _ => unreachable!("a constant is a number, string, boolean or nil"),
        };
        if let Some(k) = existing {
            return Ok(k);
        }
        let k = u32::try_from(f.constants.len()).map_err(|_| ParseError::Limit(Limit::Memory))?;
        f.constants.push(value);
        match value.decode() {
            SlotKind::Number(n) => {
                f.numbers.insert(n.to_bits(), k);
            }
            SlotKind::String(s) => {
                f.strings.insert(s, k);
            }
            SlotKind::Nil => f.nil = Some(k),
            SlotKind::Boolean(b) => f.booleans[usize::from(b)] = Some(k),
            _ => {}
        }
        Ok(k)
    }

    fn intern_string(&mut self, bytes: &[u8]) -> Compile<LocalHandle> {
        self.heap.intern(bytes).map_err(from_limit)
    }

    fn string_constant(&mut self, bytes: &[u8]) -> Compile<u32> {
        let s = self.intern_string(bytes)?;
        self.constant(SlotVal::string(s))
    }

    /// The constant an expression folds to, if it is one.
    fn constant_of(&mut self, e: &Expr) -> Compile<Option<SlotVal>> {
        Ok(Some(match &e.kind {
            ExprKind::Nil => SlotVal::NIL,
            ExprKind::True => SlotVal::TRUE,
            ExprKind::False => SlotVal::FALSE,
            ExprKind::Number(n) => SlotVal::canonical_number(*n),
            ExprKind::String(s) => SlotVal::string(self.intern_string(s)?),
            ExprKind::Unary(UnOp::Neg, inner) => match inner.kind {
                ExprKind::Number(n) => SlotVal::canonical_number(crate::number::neg(n)),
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
        self.scope
            .declare(&name, (function, position), &mut WorkRecorder);
        let captured = capture != CaptureMode::None;
        if captured {
            self.emit(Op::a_only(OP_NEWCELL, register));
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
        self.heap.fuel.spend(fuel).map_err(ParseError::Limit)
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
        let plan = self.fuel_analyzer.block_plan(body);
        let entry_burn = ast_fuel::function_entry_burn(params.len(), plan.entry_weight);
        self.emit_fuel(entry_burn);
        let first = self.alloc(params.len() as u32)?;
        for (i, param) in params.iter().enumerate() {
            self.declare_local(param.clone(), first + i as u8)?;
        }
        self.block_with_plan(body, &plan, None, false, false)?;
        self.f().line = if line == 0 { 0 } else { end_line };
        self.emit(Op::ab(OP_RETURN, 0, 1));
        // The parameters are in no block: they end with the function.
        let f = self.functions.last().expect("the function being compiled");
        for local in f.locals.iter().rev() {
            self.scope.end(&local.name, &mut WorkRecorder);
        }
        let f = self.functions.pop().expect("the function being compiled");
        let proto = Proto {
            code: f.code,
            lines: f.lines.into_boxed_slice(),
            constants: f.constants,
            sites: f
                .sites
                .into_iter()
                .map(|key| FieldSite {
                    key,
                    pic: AtomicU64::new(PIC_EMPTY),
                })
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
        self.heap.charge(bytes).map_err(from_limit)?;
        self.charged_protos = self.charged_protos.saturating_add(bytes);
        self.leave();
        Ok(Arc::new(proto))
    }

    fn block_with_plan(
        &mut self,
        block: &Block,
        plan: &BlockPlan,
        entry_burn: Option<u32>,
        is_loop: bool,
        is_repeat: bool,
    ) -> Compile<()> {
        self.begin_block(is_loop, is_repeat);
        self.statements_with_plan(block, plan, entry_burn)?;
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

    fn statements_with_plan(
        &mut self,
        block: &Block,
        plan: &BlockPlan,
        entry_burn: Option<u32>,
    ) -> Compile<()> {
        self.enter()?;
        if let Some(burn) = entry_burn {
            self.emit_fuel(burn);
        }
        // Where the labels that end the block begin; looked for once, since looking from each statement is quadratic
        // in a block of labels.
        let trailing_labels = block
            .statements
            .iter()
            .rposition(|s| !matches!(s, Statement::Label { .. }))
            .map_or(0, |last| last + 1);
        work::visit(Work::Steps, block.statements.len() - trailing_labels + 1);
        for (i, statement) in block.statements.iter().enumerate() {
            self.emit_fuel(plan.before_stmt[i]);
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
            self.emit_fuel(plan.before_ret);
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
            self.scope.end(&local.name, &mut WorkRecorder);
        }
        f.locals.truncate(block.active);
        f.free = block.free;
        let breaks = block.breaks;
        if block.is_loop {
            self.patch_here(breaks)?;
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
            let price = luagee_core::fuel::compile_goto_propagate(list.len(), name.len());
            self.pay(price)?;
            work::visit(Work::Steps, price as usize);
            let parent = self.f().blocks.last_mut().expect("an enclosing block");
            if let Some(&pc) = parent.labels.get(&name) {
                for goto in list {
                    self.patch(goto.jump, pc)?;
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
            Statement::Do(block) => {
                let plan = self.fuel_analyzer.block_plan(block);
                self.block_with_plan(block, &plan, Some(plan.entry_weight), false, false)
            }
            Statement::While { condition, body } => {
                let start = self.pc();
                self.f().line = condition.line;
                self.emit_fuel(ast_fuel::while_header_burn(condition));
                let exits = self.jump_if(condition, false)?;
                self.begin_block(true, false);
                let plan = self.fuel_analyzer.block_plan(body);
                self.statements_with_plan(body, &plan, Some(plan.entry_weight))?;
                let back = self.jump();
                self.patch(back, start)?;
                self.patch_here(exits)?;
                self.end_block()
            }
            Statement::Repeat { body, condition } => {
                let start = self.pc();
                self.begin_block(true, true);
                self.begin_block(false, true);
                let plan = self.fuel_analyzer.block_plan(body);
                self.statements_with_plan(
                    body,
                    &plan,
                    Some(ast_fuel::repeat_body_burn(plan.entry_weight)),
                )?;
                self.f().line = condition.line;
                self.emit_fuel(ast_fuel::expr_cost(condition));
                let again = self.jump_if(condition, false)?;
                for jump in again {
                    self.patch(jump, start)?;
                }
                self.end_block()?;
                self.end_block()
            }
            Statement::If { arms, otherwise } => {
                let if_plan = self.fuel_analyzer.if_plan(arms, otherwise.as_ref());
                let mut escapes = Vec::new();
                for (i, (condition, block)) in arms.iter().enumerate() {
                    let (then_diff, else_diff) = if_plan.arms[i];
                    let skip = self.jump_if(condition, false)?;
                    let plan = self.fuel_analyzer.block_plan(block);
                    self.block_with_plan(block, &plan, Some(then_diff), false, false)?;
                    if i + 1 < arms.len() || otherwise.is_some() || else_diff > 0 {
                        escapes.push(self.jump());
                    }
                    self.patch_here(skip)?;
                    if else_diff > 0 {
                        self.emit_fuel(else_diff);
                    }
                }
                if let Some(block) = otherwise {
                    let plan = self.fuel_analyzer.block_plan(block);
                    self.block_with_plan(block, &plan, None, false, false)?;
                }
                self.patch_here(escapes)?;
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
                    self.emit(Op::ab(OP_LOADNIL, register, 0));
                }
                let captured = self.declare_local(name.clone(), register)?;
                if captured {
                    let temp = self.alloc(1)?;
                    self.closure(body, temp)?;
                    self.emit(Op::ab(OP_SETCELL, register, temp));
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
            self.patch(jump, pc)?;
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
            self.patch(goto.jump, pc)?;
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
                let k = self.constant(SlotVal::number(1.0))?;
                self.emit_load_k(r, k);
            }
        }
        self.f().line = line;
        let prep = self.emit_aux(Op::a_only(OP_FORPREP, base), 0);
        self.begin_block(true, false);
        let body_start = self.pc();
        let plan = self.fuel_analyzer.block_plan(body);
        self.emit_fuel(ast_fuel::numeric_for_body_burn(plan.entry_weight));
        let register = self.alloc(1)?;
        self.declare_local(var.clone(), register)?;
        self.block_with_plan(body, &plan, None, false, false)?;
        self.f().line = line;
        if step.is_none() {
            self.emit_loop_back(OP_FORLOOP1, OP_FORLOOP1_LONG, base, body_start)?;
        } else {
            self.emit_loop_back(OP_FORLOOP, OP_FORLOOP_LONG, base, body_start)?;
        }
        let after_loop = self.pc();
        self.patch(prep, after_loop)?;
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
        let plan = self.fuel_analyzer.block_plan(body);
        self.emit_fuel(plan.entry_weight);
        let first = self.alloc(names.len() as u32)?;
        for (i, name) in names.iter().enumerate() {
            self.declare_local(name.clone(), first + i as u8)?;
        }
        self.block_with_plan(body, &plan, None, false, false)?;
        let call = self.pc();
        // The loop's names end with its body: the iterator call after it is not theirs.
        let f = self.f();
        for local in &f.locals[f.locals.len() - names.len()..] {
            f.infos[local.info].end = call;
        }
        self.patch(to_call, call)?;
        self.f().line = call_line;
        self.emit_fuel(ast_fuel::GENERIC_FOR_STEP_COST);
        let f = self.alloc(3)?;
        self.set_free(u32::from(f));
        self.emit(Op::ab(OP_FOREACH_CALL, base, names.len() as u8));
        self.emit_loop_back(OP_FOREACH_LOOP, OP_FOREACH_LOOP_LONG, base, body_start)?;
        self.end_block()?;
        self.set_free(u32::from(base));
        Ok(())
    }

    fn emit_store_var(&mut self, var: Var, source: u8) {
        match var {
            Var::Local(register, false) => {
                self.emit(Op::ab(OP_MOVE, register, source));
            }
            Var::Local(register, true) => {
                self.emit(Op::ab(OP_SETCELL, register, source));
            }
            Var::Upvalue(upvalue, is_cell) => {
                debug_assert!(is_cell, "assigned upvalues are always cells");
                self.emit(Op::ab(OP_SETUPVAL, upvalue, source));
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
                        self.emit(Op::ab(OP_MOVE, copy, register));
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
            self.emit(Op::ab(
                OP_LOADNIL,
                saved_key_start,
                first - saved_key_start - 1,
            ));
        }
        self.set_free(base);
        Ok(())
    }

    fn ret(&mut self, values: &[Expr]) -> Compile<()> {
        if let [single] = values {
            if matches!(single.kind, ExprKind::Call(..) | ExprKind::Method(..)) {
                let base = self.alloc(0)?;
                let args = self.call_setup(single)?;
                self.emit(Op::ab(OP_TAILCALL, base, args));
                self.emit(Op::ab(OP_RETURN, base, 0));
                return Ok(());
            }
            if let ExprKind::Name(name) = &single.kind {
                if let Var::Local(register, false) = self.resolve(name)? {
                    self.emit(Op::ab(OP_RETURN, register, 2));
                    return Ok(());
                }
            }
        }
        let base = self.alloc(0)?;
        let open = values.last().is_some_and(Expr::is_multi);
        if open {
            self.expr_list_open(values)?;
            self.emit(Op::ab(OP_RETURN, base, 0));
        } else {
            self.expr_list(values, values.len())?;
            self.emit(Op::ab(OP_RETURN, base, values.len() as u8 + 1));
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
            self.emit(Op::ab(OP_LOADNIL, first, (count - given - 1) as u8));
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
        if let Some(site) = self.alloc_site(k) {
            self.emit_field_site(OP_SELFFIELD, OP_SELFFIELD_LONG, a, object, site);
        } else {
            let key = self.rk_constant(k)?;
            self.emit_aux(Op::ab(OP_SELFMETHOD_AUX, a, object), u32::from(key.0));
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
        self.emit(Op::abc(OP_CALL, base, args, want.encode()));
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
                self.emit(Op::ab(OP_VARARG, a, want.encode()));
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
        self.emit_load_k(r, k);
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
            match value.decode() {
                SlotKind::Nil => {
                    self.emit(Op::ab(OP_LOADNIL, reg, 0));
                }
                SlotKind::Boolean(b) => {
                    self.emit(Op::abc(OP_LOADBOOL, reg, u8::from(b), 0));
                }
                _ => {
                    let k = self.constant(value)?;
                    self.emit_load_k(reg, k);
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
                self.emit(Op::ab(OP_MOVE, reg, temp));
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
                        self.emit(Op::ab(OP_MOVE, reg, register));
                    }
                }
                Var::Local(register, true) => {
                    self.emit(Op::ab(OP_GETCELL, reg, register));
                }
                Var::Upvalue(upvalue, true) => {
                    self.emit(Op::ab(OP_GETUPVAL, reg, upvalue));
                }
                Var::Upvalue(upvalue, false) => {
                    self.emit(Op::ab(OP_GETUPVAL_VAL, reg, upvalue));
                }
                Var::Global(k) => {
                    self.emit_get_global(reg, k);
                }
            },
            ExprKind::Index(table, key) => {
                if let (ExprKind::Name(obj), ExprKind::String(field)) = (&table.kind, &key.kind) {
                    if let Var::Upvalue(upvalue, false) = self.resolve(obj)? {
                        let k = self.string_constant(field)?;
                        if let Some(site) = self.alloc_site(k) {
                            self.f().line = e.line;
                            self.emit_field_site(
                                OP_GETUPVAL_FIELD,
                                OP_GETUPVAL_FIELD_LONG,
                                reg,
                                upvalue,
                                site,
                            );
                            self.set_free(saved);
                            self.leave();
                            return Ok(());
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
                    UnOp::Neg => Op::ab(OP_NEG, reg, b),
                    UnOp::Not => Op::ab(OP_NOT, reg, b),
                    UnOp::Len => Op::ab(OP_LEN, reg, b),
                });
            }
            ExprKind::Binary(op, _, _) => match op {
                BinOp::And | BinOp::Or => self.logical_to_reg(e, *op, reg)?,
                BinOp::Concat => self.concat_to_reg(e, reg)?,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    let jumps = self.jump_if(e, true)?;
                    self.emit(Op::abc(OP_LOADBOOL, reg, 0, 1));
                    self.patch_here(jumps)?;
                    self.emit(Op::abc(OP_LOADBOOL, reg, 1, 0));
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
                    self.emit(Op::abc(OP_CALL, result, args, Want::Fixed(1).encode()));
                    written = result;
                }
                _ => unreachable!("a suffix"),
            }
            self.set_free(base + 1);
        }
        if written != reg {
            self.emit(Op::ab(OP_MOVE, reg, written));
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
            let b_reg = accumulator.0 < Rk::CONSTANT;
            let c_reg = c.0 < Rk::CONSTANT;
            let b_k8 = if !b_reg {
                u8::try_from(accumulator.0 - Rk::CONSTANT).ok()
            } else {
                None
            };
            let c_k8 = if !c_reg {
                u8::try_from(c.0 - Rk::CONSTANT).ok()
            } else {
                None
            };
            match (op, b_reg, c_reg, b_k8, c_k8) {
                (ArithOp::Add, true, true, _, _) => {
                    self.emit(Op::abc(OP_ADD_RR, a, accumulator.0 as u8, c.0 as u8));
                }
                (ArithOp::Add, true, false, _, Some(k8)) => {
                    self.emit(Op::abc(OP_ADD_RK, a, accumulator.0 as u8, k8));
                }
                (ArithOp::Add, false, true, Some(k8), _) => {
                    self.emit(Op::abc(OP_ADD_KR, a, k8, c.0 as u8));
                }
                (ArithOp::Sub, true, true, _, _) => {
                    self.emit(Op::abc(OP_SUB_RR, a, accumulator.0 as u8, c.0 as u8));
                }
                (ArithOp::Sub, true, false, _, Some(k8)) => {
                    self.emit(Op::abc(OP_SUB_RK, a, accumulator.0 as u8, k8));
                }
                (ArithOp::Sub, false, true, Some(k8), _) => {
                    self.emit(Op::abc(OP_SUB_KR, a, k8, c.0 as u8));
                }
                (ArithOp::Mul, true, true, _, _) => {
                    self.emit(Op::abc(OP_MUL_RR, a, accumulator.0 as u8, c.0 as u8));
                }
                (ArithOp::Mul, true, false, _, Some(k8)) => {
                    self.emit(Op::abc(OP_MUL_RK, a, accumulator.0 as u8, k8));
                }
                (ArithOp::Mul, false, true, Some(k8), _) => {
                    self.emit(Op::abc(OP_MUL_KR, a, k8, c.0 as u8));
                }
                (ArithOp::Div, true, true, _, _) => {
                    self.emit(Op::abc(OP_DIV_RR, a, accumulator.0 as u8, c.0 as u8));
                }
                (ArithOp::Div, true, false, _, Some(k8)) => {
                    self.emit(Op::abc(OP_DIV_RK, a, accumulator.0 as u8, k8));
                }
                (ArithOp::Div, false, true, Some(k8), _) => {
                    self.emit(Op::abc(OP_DIV_KR, a, k8, c.0 as u8));
                }
                (ArithOp::Mod, true, true, _, _) => {
                    self.emit(Op::abc(OP_MOD_RR, a, accumulator.0 as u8, c.0 as u8));
                }
                (ArithOp::Mod, true, false, _, Some(k8)) => {
                    self.emit(Op::abc(OP_MOD_RK, a, accumulator.0 as u8, k8));
                }
                _ => {
                    let aux = u32::from(accumulator.0) | (u32::from(c.0) << 16);
                    self.emit_aux(Op::ab(OP_ARITH_AUX, a, op as u8), aux);
                }
            }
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
        self.emit(Op::abc(OP_CONCAT, reg, first, last));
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
            self.emit(Op::ab(OP_TEST, target, test_flags(op == BinOp::Or, false)));
            ends.push(self.jump());
            self.f().line = right.line;
            self.emit_fuel(ast_fuel::expr_cost(right));
            self.expr_to_reg(right, target)?;
        }
        self.patch_here(ends)?;
        if target != reg {
            self.emit(Op::ab(OP_MOVE, reg, target));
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
                let jumps = self.jump_if(first, decisive)?;
                if decisive == when {
                    out.extend(jumps);
                } else {
                    past.extend(jumps);
                }
                for &operand in mid {
                    self.f().line = operand.line;
                    self.emit_fuel(ast_fuel::expr_cost(operand));
                    let jumps = self.jump_if(operand, decisive)?;
                    if decisive == when {
                        out.extend(jumps);
                    } else {
                        past.extend(jumps);
                    }
                }
                self.f().line = last.line;
                self.emit_fuel(ast_fuel::expr_cost(last));
                out.extend(self.jump_if(last, when)?);
                self.patch_here(past)?;
                out
            }
            ExprKind::Binary(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                left,
                right,
            ) => {
                let (kind, swap, negate) = match op {
                    BinOp::Eq => (CMP_EQ, false, false),
                    BinOp::Ne => (CMP_EQ, false, true),
                    BinOp::Lt => (CMP_LT, false, false),
                    BinOp::Le => (CMP_LE, false, false),
                    BinOp::Gt => (CMP_LT, true, false),
                    _ => (CMP_LE, true, false),
                };
                let b = self.expr_to_rk(left)?;
                let c = self.expr_to_rk(right)?;
                let (b, c) = if swap { (c, b) } else { (b, c) };
                let clear = u8::from(b.0 < Rk::CONSTANT && u32::from(b.0) >= saved)
                    | (u8::from(c.0 < Rk::CONSTANT && u32::from(c.0) >= saved) << 1);
                self.f().line = e.line;
                let expect = when != negate;
                if b.0 < Rk::CONSTANT && c.0 < Rk::CONSTANT {
                    let opcode = match kind {
                        CMP_EQ => OP_EQ_RR,
                        CMP_LT => OP_LT_RR,
                        _ => OP_LE_RR,
                    };
                    self.emit(Op::abc(
                        opcode,
                        cmp_flags(expect, clear),
                        b.0 as u8,
                        c.0 as u8,
                    ));
                } else if b.0 < Rk::CONSTANT
                    && let Ok(k8) = u8::try_from(c.0 - Rk::CONSTANT)
                {
                    let opcode = match kind {
                        CMP_EQ => OP_EQ_RK,
                        CMP_LT => OP_LT_RK,
                        _ => OP_LE_RK,
                    };
                    self.emit(Op::abc(opcode, cmp_flags(expect, clear), b.0 as u8, k8));
                } else if c.0 < Rk::CONSTANT
                    && b.0 >= Rk::CONSTANT
                    && let Ok(k8) = u8::try_from(b.0 - Rk::CONSTANT)
                {
                    if kind == CMP_EQ {
                        // Constants are never tables/userdata, so `K == R` never triggers `__eq` and is symmetric.
                        let swapped_clear = (clear >> 1) & 1;
                        self.emit(Op::abc(
                            OP_EQ_RK,
                            cmp_flags(expect, swapped_clear),
                            c.0 as u8,
                            k8,
                        ));
                    } else {
                        let opcode = if kind == CMP_LT { OP_LT_KR } else { OP_LE_KR };
                        self.emit(Op::abc(opcode, cmp_flags(expect, clear), k8, c.0 as u8));
                    }
                } else {
                    let aux = u32::from(b.0) | (u32::from(c.0) << 16);
                    self.emit_aux(Op::ab(OP_CMP_AUX, cmp_flags(expect, clear), kind), aux);
                }
                vec![self.jump()]
            }
            _ => {
                let a = self.expr_to_any(e)?;
                let clear = u32::from(a) >= saved;
                self.emit(Op::ab(OP_TEST, a, test_flags(when, clear)));
                vec![self.jump()]
            }
        };
        self.set_free(saved);
        self.leave();
        Ok(jumps)
    }

    fn emit_set_list(&mut self, table: u8, count: u8, start: u32) {
        if let Ok(s8) = u8::try_from(start) {
            self.emit(Op::abc(OP_SETLIST, table, count, s8));
        } else {
            self.emit_aux(Op::ab(OP_SETLIST_LONG, table, count), start);
        }
    }

    fn flush_list(&mut self, table: u8, pending: &mut u32, stored: &mut u32) {
        if *pending > 0 {
            self.emit_set_list(table, *pending as u8 + 1, *stored + 1);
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
            let ks = self.heap.intern(bytes).map_err(from_limit)?;
            // Root every template key in `Proto::constants` so GC traces it automatically.
            let _ = self.constant(SlotVal::string(ks))?;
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
        if let Ok(t16) = u16::try_from(template) {
            self.emit(Op::ad(OP_DUPTABLE, reg, t16));
        } else {
            self.emit_aux(Op::a_only(OP_DUPTABLE_LONG, reg), template);
        }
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
        let a16 = array.min(u16::MAX as usize) as u16;
        let h16 = hash.min(u16::MAX as usize) as u16;
        if let (Ok(a8), Ok(h8)) = (u8::try_from(a16), u8::try_from(h16)) {
            self.emit(Op::abc(OP_NEWTABLE, reg, a8, h8));
        } else {
            let aux = u32::from(a16) | (u32::from(h16) << 16);
            self.emit_aux(Op::a_only(OP_NEWTABLE_LONG, reg), aux);
        }
        let mut pending = 0u32;
        let mut stored = 0u32;
        for (i, field) in fields.iter().enumerate() {
            match field {
                Field::Positional(value) => {
                    let last = i + 1 == fields.len();
                    if last && value.is_multi() {
                        self.multi(value, Want::All)?;
                        self.emit_set_list(reg, 0, stored + 1);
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
        if let Ok(p16) = u16::try_from(index) {
            self.emit(Op::ad(OP_CLOSURE, reg, p16));
        } else {
            self.emit_aux(Op::a_only(OP_CLOSURE_LONG, reg), index);
        }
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
            fuel_analyzer: FuelAnalyzer::new(),
        };
        let last_cached = u32::from(u16::MAX);
        let long = last_cached + 1;
        compiler.f().constants.resize(long as usize, SlotVal::ZERO);
        compiler.f().constants[last_cached as usize] = SlotVal::string(source);
        compiler.emit_get_global(0, last_cached);
        compiler.emit_get_global(0, long);
        compiler.emit_set_global(0, long);
        assert!(compiler.method_setup(0, 0, b"method").is_ok());
        assert_eq!(compiler.f().sites.len(), 1);
    }

    #[test]
    fn jump_and_forprep_offset_overflow_returns_syntax_error_instead_of_panicking() {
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
            fuel_analyzer: FuelAnalyzer::new(),
        };

        // OP_JUMP: exact 24-bit signed maximum succeeds; one past it returns syntax error and leaves code unchanged.
        let j = compiler.jump();
        assert!(compiler.patch(j, j + (1 << 23)).is_ok());
        assert_eq!(compiler.f().code[j].sbx24(), (1 << 23) - 1);
        let err = compiler
            .patch(j, j + 1 + (1 << 23))
            .expect_err("24-bit positive jump overflow must fail cleanly");
        assert!(
            matches!(
                &err,
                ParseError::Syntax(msg) if msg.message.contains("control structure too long")
            ),
            "unexpected error: {err:?}"
        );
        assert_eq!(compiler.f().code[j].sbx24(), (1 << 23) - 1);

        // OP_FORPREP: exact 32-bit signed maximum succeeds; one past it returns syntax error.
        let prep = compiler.emit_aux(Op::a_only(OP_FORPREP, 0), 0);
        assert!(compiler.patch(prep, prep + 2 + i32::MAX as usize).is_ok());
        assert_eq!(compiler.f().code[prep + 1].0 as i32, i32::MAX);
        let err = compiler
            .patch(prep, prep + 2 + i32::MAX as usize + 1)
            .expect_err("32-bit OP_FORPREP overflow must fail cleanly");
        assert!(
            matches!(
                &err,
                ParseError::Syntax(msg) if msg.message.contains("control structure too long")
            ),
            "unexpected error: {err:?}"
        );

        // OP_JUMP: exact 24-bit signed minimum (-(1 << 23)) succeeds; one further back fails and leaves code unchanged.
        let min_from = (1 << 23) - 1;
        let underflow_from = 1 << 23;
        compiler.f().code.resize(underflow_from + 1, Op::jump(0));
        assert!(compiler.patch(min_from, 0).is_ok());
        assert_eq!(compiler.f().code[min_from].sbx24(), -(1 << 23));
        let err = compiler
            .patch(underflow_from, 0)
            .expect_err("24-bit negative jump overflow must fail cleanly");
        assert!(
            matches!(
                &err,
                ParseError::Syntax(msg) if msg.message.contains("control structure too long")
            ),
            "unexpected error: {err:?}"
        );
        assert_eq!(compiler.f().code[underflow_from].sbx24(), 0);

        // Long loop-back offset: i32::MIN succeeds; one further back is rejected instead of wrapping.
        assert_eq!(
            Compiler::loop_back_offset((i32::MAX as usize) - 1, 0),
            Some(i32::MIN)
        );
        assert_eq!(Compiler::loop_back_offset(i32::MAX as usize, 0), None);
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
        let crate::heap::Function::Lua { proto, .. } = lua.vm().heap.functions.get(func.to_local())
        else {
            panic!("expected Lua prototype");
        };
        assert!(
            !proto
                .code
                .iter()
                .enumerate()
                .any(|(i, op)| !proto.is_aux(i) && op.op() == OP_MOVE),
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

    #[test]
    fn syntax_check_matches_interpreter_errors_verbatim() {
        let many_locals: Vec<String> = (1..=201).map(|i| format!("a{i}")).collect();
        let many_params: Vec<String> = (1..=201).map(|i| format!("p{i}")).collect();
        let up_names: Vec<String> = (1..=61).map(|i| format!("u{i}")).collect();
        let up_uses: Vec<String> = (1..=61).map(|i| format!("u{i} = 2")).collect();
        let cases = [
            "return +".to_owned(),
            "x = = 1".to_owned(),
            "x = ".to_owned(),
            "for i = 1 do end".to_owned(),
            "goto nowhere".to_owned(),
            "do goto a; goto b end".to_owned(),
            "break".to_owned(),
            "local x = 'open".to_owned(),
            "return return".to_owned(),
            "x = }".to_owned(),
            "local function f() return ... end".to_owned(),
            "::a:: ::a::".to_owned(),
            "do goto a; local x = 1; ::a:: return x end".to_owned(),
            "do local a = 1; goto t end; local b = 2; ::t:: return b".to_owned(),
            "repeat goto a; local x = 1; ::a:: until x".to_owned(),
            "x = 08e".to_owned(),
            "--[[ open".to_owned(),
            "local x = f\n(1)".to_owned(),
            "a.b:c = 1".to_owned(),
            "\x1bLuaQ".to_owned(),
            format!("local {} = 1", many_locals.join(", ")),
            format!(
                "x = 1\nlocal function f()\nlocal {} = 1\nend",
                many_locals.join(", ")
            ),
            format!("return function({}) end", many_params.join(",")),
            format!(
                "local {}\nlocal function f()\n{}\nend",
                up_names.join(", "),
                up_uses.join("\n")
            ),
            format!("{}a = f()", "a,".repeat(254)),
            format!("local x; {}a = f()", "a,".repeat(249)),
            format!("return {}1{}", "(".repeat(250), ")".repeat(250)),
            format!("return {}'a'", "'a'..".repeat(260)),
        ];
        let limits = crate::Limits::DEFAULT;
        let keys = crate::Keys {
            hash: [1, 2],
            random: 3,
        };
        for src in cases {
            let mut lua = crate::Lua::new(limits, keys).expect("lua");
            let Err(interp) = lua.load("chunk", src.as_bytes()) else {
                panic!("interp must fail for {src:?}");
            };
            let crate::Error::Syntax {
                line: i_line,
                message: i_msg,
                ..
            } = interp
            else {
                panic!("expected syntax error from interpreter for {src:?}, got {interp:?}");
            };
            let mut fuel = luagee_core::Fuel {
                left: u64::MAX,
                limit: crate::Limit::FuelPerCall,
            };
            let check = luagee_syntax::parse_and_check(src.as_bytes(), &limits, &mut fuel)
                .expect_err("parse_and_check must fail");
            let (c_line, c_msg) = check
                .format_for_chunk("chunk")
                .expect("expected syntax error from parse_and_check");
            assert_eq!((c_line, c_msg), (i_line, i_msg), "mismatch for {src:?}");
        }
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn range(&mut self, bound: usize) -> usize {
            (self.next() as usize) % bound
        }

        fn coin(&mut self) -> bool {
            self.next() & 1 == 0
        }
    }

    fn check_lockstep(
        src: &str,
        limits: crate::Limits,
        lua: &mut crate::Lua,
    ) -> Result<(), String> {
        let interp = match lua.load("gen", src.as_bytes()) {
            Ok(_) => Ok(()),
            Err(crate::Error::Syntax { line, message, .. }) => Err((line, message)),
            Err(other) => panic!("unexpected interpreter error {other:?} for:\n{src}"),
        };
        let mut fuel = luagee_core::Fuel {
            left: u64::MAX,
            limit: crate::Limit::FuelPerCall,
        };
        let checker = match luagee_syntax::parse_and_check(src.as_bytes(), &limits, &mut fuel) {
            Ok(_) => Ok(()),
            Err(err) => Err(err
                .format_for_chunk("gen")
                .expect("expected syntax error from parse_and_check")),
        };
        assert_eq!(
            checker, interp,
            "check.rs vs compiler.rs mismatch for:\n{src}"
        );
        interp.map_err(|(_, msg)| msg)
    }

    #[test]
    fn syntax_check_matches_interpreter_on_generated_programs() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let keys = crate::Keys {
            hash: [1, 2],
            random: 3,
        };
        let base_limits = crate::Limits::DEFAULT
            .with_module_count(10_000)
            .with_scripts_size(64 << 20);
        let mut lua = crate::Lua::new(base_limits, keys).expect("lua");

        let mut accepted = 0usize;
        let mut rejected_complex = 0usize;
        let mut rejected_locals = 0usize;
        let mut rejected_upvalues = 0usize;
        let mut rejected_goto = 0usize;
        let mut rejected_depth = 0usize;

        // 1. Deterministic near-limit register-pressure sweep across expression and statement shapes.
        let keyed = |n: usize| {
            (0..n)
                .map(|i| format!("k{i}=1"))
                .collect::<Vec<_>>()
                .join(",")
        };
        let items = |n: usize| vec!["1"; n].join(",");
        let mut expressions: Vec<String> = [
            "1",
            "t",
            "u",
            "t.x",
            "u.x",
            "t[p0]",
            "u.x.y",
            "p0",
            "p0.x",
            "p0[p1]",
            "p0.x.y",
            "p0:m()",
            "p0:m(1)",
            "t:m()",
            "u:m()",
            "p0.x:m()",
            "p0.x.y:m(p1)",
            "g()",
            "g(1)",
            "g(g())",
            "g()()",
            "...",
            "(...)",
            "p0+p1",
            "p0+p1+p2",
            "g()+1",
            "g()+g()+g()",
            "p0..p1",
            "g()..g()",
            "p0 and p1",
            "p0 and g() or t",
            "not g()",
            "-g()",
            "#p0",
            "p0==p1",
            "g()<g()",
            "t.x~=u.x",
            "{}",
            "{g()}",
            "{g(),1}",
            "{...}",
            "{[p0]=g()}",
            "{1,x=g(),2}",
            "{x=g()}",
            "function() return t end",
            "function() return u, p0 end",
        ]
        .map(String::from)
        .to_vec();
        for n in [15, 16, 17] {
            expressions.push(format!("{{{}}}", keyed(n)));
        }
        for n in [49, 50, 51] {
            expressions.push(format!("{{{}}}", items(n)));
        }
        let statements = [
            "g()",
            "p0:m()",
            "p0 = g()",
            "p0 = p1",
            "u = g()",
            "u.x = g()",
            "t.x = 1",
            "p0[g()] = g()",
            "p0, p1 = g()",
            "p0, p1 = 1",
            "p0[p1], p1 = 1, 2",
            "p0[p1], p0[p2], p1, p2 = 1",
            "p0[p1], p0[p1], p1 = g()",
            "local a",
            "local a, b, c",
            "local a = g()",
            "local a, b = g()",
            "local a, b = ...",
            "for i = 1, 2 do end",
            "for i = 1, g(), 3 do end",
            "for a in g() do end",
            "for a, b, c, d in p0, p1 do end",
            "local function r() end",
            "local function r() return r end",
            "function p0.f() end",
            "if p0 == g() then end",
            "while g() do end",
            "repeat local z until z.x",
            "do local a = g() end",
            "return g()",
            "return p0, g()",
            "return ...",
            "return p0",
        ];
        let head = "local t, u = {} u = {}\nlocal function f(...)\n";
        let locals = |n: usize| (0..n).map(|i| format!("local p{i} ")).collect::<String>();
        let locals_180 = locals(180);
        let loop_open = "for i = 1, 2 do ".repeat(17);
        let loop_close = "end ".repeat(17);
        let mut sweep_total = 0usize;
        let mut run_sweep = |src: &str| {
            sweep_total += 1;
            match check_lockstep(src, base_limits, &mut lua) {
                Ok(()) => accepted += 1,
                Err(msg) if msg.contains("too complex") => rejected_complex += 1,
                Err(_) => {}
            }
        };
        for expr in &expressions {
            // 180 locals, the called function, then argument counts bracketing the register limit.
            let widest = if expr.len() > 90 { 70 } else { 71 };
            for args in (0..4).chain(10..20).chain(48..widest) {
                let src = format!(
                    "{head}{locals_180}\nreturn g({}{expr})\nend",
                    "1,".repeat(args)
                );
                run_sweep(&src);
            }
        }
        for stmt in statements {
            // Seventeen nested numeric loops take 3 registers each besides their control variables so statements
            // hit the 250-register boundary at every fill level.
            for count in 170..=184 {
                let src = format!(
                    "{head}{}\n{loop_open}{stmt} {loop_close}\nend",
                    locals(count)
                );
                run_sweep(&src);
            }
        }
        assert_eq!(sweep_total, 2415);

        // 2. Local and upvalue limit boundaries (both default and tight upvalue limit).
        let tight_up_limits = base_limits.with_function_upvalues(12);
        let mut tight_lua = crate::Lua::new(tight_up_limits, keys).expect("lua");
        for _ in 0..160 {
            if rng.coin() {
                let n = 195 + rng.range(12);
                let names: Vec<String> = (1..=n).map(|i| format!("v{i}")).collect();
                let src = if rng.coin() {
                    format!("local {} = 1\nreturn v1", names.join(","))
                } else {
                    format!("return function({}) return v1 end", names.join(","))
                };
                match check_lockstep(&src, base_limits, &mut lua) {
                    Ok(()) => accepted += 1,
                    Err(msg) if msg.contains("local variables") => rejected_locals += 1,
                    Err(_) => {}
                }
            } else {
                let n = 8 + rng.range(10);
                let decls: Vec<String> = (1..=n).map(|i| format!("u{i}")).collect();
                let mut src = format!("local {} = 1\n", decls.join(","));
                for i in 1..=n {
                    if rng.coin() {
                        src.push_str(&format!("u{i} = {{ x = {i} }}\n"));
                    }
                }
                let depth = 1 + rng.range(3);
                for _ in 0..depth {
                    src.push_str("local function f()\n");
                }
                let uses: Vec<String> = (1..=n)
                    .map(|i| {
                        if rng.coin() {
                            format!("u{i}.x")
                        } else {
                            format!("u{i}")
                        }
                    })
                    .collect();
                src.push_str(&format!("return {}\n", uses.join(",")));
                for _ in 0..depth {
                    src.push_str("end\n");
                }
                match check_lockstep(&src, tight_up_limits, &mut tight_lua) {
                    Ok(()) => accepted += 1,
                    Err(msg) if msg.contains("upvalues") => rejected_upvalues += 1,
                    Err(_) => {}
                }
            }
        }

        // 3. Goto, label, repeat-until, break, and vararg scope boundaries.
        let label_names = ["a", "b", "c"];
        for _ in 0..180 {
            let mut src = String::new();
            let in_func = rng.coin();
            let vararg = rng.coin();
            if in_func {
                src.push_str(if vararg {
                    "local function f(...)\n"
                } else {
                    "local function f()\n"
                });
            }
            let block_kind = rng.range(4);
            match block_kind {
                0 => src.push_str("do\n"),
                1 => src.push_str("while true do\n"),
                2 => src.push_str("repeat\n"),
                _ => src.push_str("if true then\n"),
            }
            let n_stmts = 2 + rng.range(6);
            for s in 0..n_stmts {
                match rng.range(6) {
                    0 => src.push_str(&format!("local x{s} = 1\n")),
                    1 => src.push_str(&format!("::{}::\n", label_names[rng.range(3)])),
                    2 => src.push_str(&format!("goto {}\n", label_names[rng.range(3)])),
                    3 => src.push_str("break\n"),
                    4 => src.push_str("local _ = ...\n"),
                    _ => src.push_str("do local y = 1 end\n"),
                }
            }
            match block_kind {
                2 => src.push_str("until x0\n"),
                _ => src.push_str("end\n"),
            }
            if rng.coin() {
                src.push_str(&format!("::{}::\n", label_names[rng.range(3)]));
            }
            if in_func {
                src.push_str("end\n");
            }
            match check_lockstep(&src, base_limits, &mut lua) {
                Ok(()) => accepted += 1,
                Err(msg)
                    if msg.contains("label")
                        || msg.contains("<goto")
                        || msg.contains("break")
                        || msg.contains("...") =>
                {
                    rejected_goto += 1;
                }
                Err(_) => {}
            }
        }

        // 4. Syntax-depth boundary programs.
        let shallow_limits = base_limits.with_syntax_depth(14);
        let mut shallow_lua = crate::Lua::new(shallow_limits, keys).expect("lua");
        for _ in 0..120 {
            let depth = 4 + rng.range(24);
            let mut src = String::new();
            match rng.range(4) {
                0 => {
                    src.push_str("return ");
                    for _ in 0..depth {
                        src.push('(');
                    }
                    src.push('1');
                    for _ in 0..depth {
                        src.push(')');
                    }
                }
                1 => {
                    for _ in 0..depth {
                        src.push_str("do ");
                    }
                    src.push_str("local x = 1 ");
                    for _ in 0..depth {
                        src.push_str("end ");
                    }
                }
                2 => {
                    src.push_str("return ");
                    for _ in 0..depth {
                        src.push('{');
                    }
                    src.push('1');
                    for _ in 0..depth {
                        src.push('}');
                    }
                }
                _ => {
                    for _ in 0..depth {
                        src.push_str("return function() ");
                    }
                    src.push_str("return 1 ");
                    for _ in 0..depth {
                        src.push_str("end ");
                    }
                }
            }
            match check_lockstep(&src, shallow_limits, &mut shallow_lua) {
                Ok(()) => accepted += 1,
                Err(msg) if msg.contains("syntax levels") => rejected_depth += 1,
                Err(_) => {}
            }
        }

        assert!(accepted > 100, "expected accepted programs, got {accepted}");
        assert!(
            rejected_complex > 10,
            "expected register-limit rejections, got {rejected_complex}"
        );
        assert!(
            rejected_locals > 10,
            "expected local-limit rejections, got {rejected_locals}"
        );
        assert!(
            rejected_upvalues > 10,
            "expected upvalue-limit rejections, got {rejected_upvalues}"
        );
        assert!(
            rejected_goto > 20,
            "expected goto/scope rejections, got {rejected_goto}"
        );
        assert!(
            rejected_depth > 10,
            "expected syntax-depth rejections, got {rejected_depth}"
        );
    }
}
