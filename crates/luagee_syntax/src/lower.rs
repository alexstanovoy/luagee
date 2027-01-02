//! Shared single-pass lowering driver (`Lower<B: Backend>`) for Lua 5.1 / LuaJIT ASTs.
//!
//! Enforces lexical scoping, local/upvalue/register limits, `goto`/label resolution, capture propagation,
//! expression-chain linearization, register allocation, and canonical static fuel placement once for both
//! `luagee_syntax::parse_and_check` (zero-bytecode checking backend) and `luagee::compiler` (register bytecode
//! backend).

use std::collections::BTreeMap;

use luagee_core::fuel::{compile_capture, compile_goto_propagate};
use luagee_core::work::{Work, WorkSink};
use luagee_core::{number, shown};

use crate::ast::{BinOp, Block, Expr, ExprKind, Field, FunctionBody, Name, Statement, UnOp};
use crate::fuel::{self as ast_fuel, BlockPlan, FuelAnalyzer};
use crate::lexer::SyntaxError;
use crate::parser::{CaptureMode, ParseError};
use crate::scope::ScopeIndex;

/// The registers a function may use (Lua 5.1's limit is 250).
pub const MAX_REGISTERS: u32 = 250;
/// The locals a function may have active at once (LuaJIT's and Lua 5.1's limit).
pub const MAX_LOCALS: usize = 200;
/// Maximum constant pool index that fits directly in an inline `RK` operand (`u16::MAX - 256`).
pub const MAX_RK_CONSTANT: u32 = (u16::MAX - 256) as u32;
/// Values a table constructor flushes per `SetList` batch.
const FIELDS_PER_FLUSH: u32 = 50;

/// Result of lowering a syntactic construct.
pub type LowerResult<T> = Result<T, ParseError>;

/// Constant value folded from an AST expression.
#[derive(Clone, Copy, Debug)]
pub enum ConstValue<'a> {
    Nil,
    Bool(bool),
    Number(f64),
    String(&'a [u8]),
}

/// An operand in a register or an inline constant slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand<K> {
    Reg(u8),
    Const(K),
}

/// A resolved variable binding: `(register, captured)`, `(upvalue_index, is_cell)`, or global constant.
#[derive(Clone, Copy, Debug)]
pub enum Var<K> {
    Local(u8, bool),
    Upvalue(u8, bool),
    Global(K),
}

/// How an enclosing function's binding is captured: `(register, is_cell)` or `(parent_upvalue, is_cell)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureSource {
    Local(u8, bool),
    Upvalue(u8, bool),
}

/// How many values a multi-valued expression (`call` or `...`) should produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    Fixed(u8),
    All,
}

impl Want {
    /// Encodes the result count in Lua's `OP_CALL` / `OP_VARARG` convention (`0 = all`, `n + 1 = n`).
    #[inline(always)]
    #[must_use]
    pub fn encode(self) -> u8 {
        match self {
            Want::Fixed(n) => {
                debug_assert!(n < u8::MAX, "Want::Fixed must fit encoded in u8");
                n + 1
            }
            Want::All => 0,
        }
    }
}

/// Canonical comparison kind (after `>`/`>=` operand swap and `~=` negation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpKind {
    Eq,
    Lt,
    Le,
}

/// Loop back-edge kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopBack {
    For,
    For1,
    ForEach,
}

/// Abstract instruction emitted by [`Lower`] into a [`Backend`].
#[derive(Clone, Copy, Debug)]
pub enum Inst<K, Rk> {
    Fuel(u32),
    Move(u8, u8),
    LoadNil(u8, u8),
    LoadBool(u8, bool, bool),
    LoadK(u8, K),
    SetCell(u8, u8),
    LoadVar(u8, Var<K>),
    StoreVar(Var<K>, u8),
    GetTable(u8, u8, Operand<Rk>),
    SetTable(u8, Operand<Rk>, Operand<Rk>),
    SelfMethodAux(u8, u8, Operand<Rk>),
    Unary(UnOp, u8, u8),
    Arith(BinOp, u8, Operand<Rk>, Operand<Rk>),
    Concat(u8, u8, u8),
    Cmp(CmpKind, bool, u8, Operand<Rk>, Operand<Rk>),
    Test(u8, bool, bool),
    Call(u8, u8, Want),
    TailCall(u8, u8),
    Return(u8, u8),
    VarArg(u8, Want),
    ForEachCall(u8, u8),
    NewTable(u8, usize, usize),
    SetList(u8, u8, u32),
}

/// Code-generation and validation hooks consumed by [`Lower`].
///
/// Monomorphized at every call site (no `dyn`); default no-op implementations let zero-bytecode validators override
/// only the hooks that affect limits, constants, or inline-cache sites.
pub trait Backend: WorkSink {
    type CompiledFn;
    type Const: Copy;
    type RkConst: Copy;
    type LocalMeta: Copy + Default;
    type Jump: Copy + Default;
    type Label: Copy + Default;
    type Template: Copy + Default;

    const EMITS_FUEL: bool = false;

    fn spend_fuel(&mut self, amount: u64) -> LowerResult<()>;
    fn on_enter(&mut self, _depth: u32, _line: u32) -> LowerResult<()> {
        Ok(())
    }
    fn on_upvalue_count(&mut self, _count: u8, _line: u32, _defined: u32) {}

    fn begin_function(&mut self, line: u32);
    fn finish_function(
        &mut self,
        upvalues: BTreeMap<Name, (u8, bool)>,
        registers: u32,
        params: u8,
        vararg: bool,
        lines: (u32, u32),
    ) -> LowerResult<Self::CompiledFn>;

    fn set_line(&mut self, _line: u32) {}
    fn pc(&self) -> Self::Label {
        Self::Label::default()
    }

    fn declare_local(&mut self, _name: &Name, _register: u8, _captured: bool) -> Self::LocalMeta {
        Self::LocalMeta::default()
    }
    fn end_local(&mut self, _meta: Self::LocalMeta, _at: Self::Label) {}
    fn record_capture(&mut self, _function: usize, _source: CaptureSource) {}

    fn constant(&mut self, value: ConstValue<'_>) -> LowerResult<Self::Const>;
    fn const_to_rk(&mut self, k: Self::Const) -> Option<Self::RkConst>;

    fn emit(&mut self, _inst: Inst<Self::Const, Self::RkConst>) {}
    fn emit_jump(&mut self) -> Self::Jump {
        Self::Jump::default()
    }
    fn patch(&mut self, _from: Self::Jump, _to: Self::Label) -> LowerResult<()> {
        Ok(())
    }
    fn emit_for_prep(&mut self, _base: u8) -> Self::Jump {
        Self::Jump::default()
    }
    fn emit_loop_back(
        &mut self,
        _kind: LoopBack,
        _base: u8,
        _target: Self::Label,
    ) -> LowerResult<()> {
        Ok(())
    }

    fn emit_get_upval_field(&mut self, dst: u8, upvalue: u8, field: &[u8]) -> LowerResult<bool>;
    fn emit_self_field(&mut self, dst: u8, object: u8, k: Self::Const) -> bool;

    fn register_table_template(&mut self, keys: &[&[u8]]) -> LowerResult<Self::Template>;
    fn emit_dup_table(&mut self, _reg: u8, _template: Self::Template) {}
    fn emit_closure(&mut self, _reg: u8, _compiled: Self::CompiledFn) {}
}

struct LocalVar<M> {
    name: Name,
    register: u8,
    capture: CaptureMode,
    meta: M,
}

struct PendingGoto<J> {
    jump: J,
    order: usize,
    active: usize,
    line: u32,
}

struct BlockState<J, L> {
    active: usize,
    free: u32,
    is_loop: bool,
    is_repeat: bool,
    breaks: Vec<J>,
    labels: BTreeMap<Name, L>,
    gotos: BTreeMap<Name, Vec<PendingGoto<J>>>,
}

struct FunctionFrame<B: Backend> {
    upvalues: BTreeMap<Name, (u8, bool)>,
    locals: Vec<LocalVar<B::LocalMeta>>,
    blocks: Vec<BlockState<B::Jump, B::Label>>,
    free: u32,
    registers: u32,
    line: u32,
    defined: u32,
    vararg: bool,
}

/// Shared single-pass lowering driver generic over [`Backend`].
pub struct Lower<'c, B: Backend> {
    backend: B,
    functions: Vec<FunctionFrame<B>>,
    scope: ScopeIndex<(usize, usize)>,
    captured: &'c [CaptureMode],
    fuel: FuelAnalyzer<'c>,
    depth: u32,
    max_depth: u32,
    max_upvalues: usize,
    goto_order: usize,
}

fn constant_of(e: &Expr) -> Option<ConstValue<'_>> {
    Some(match &e.kind {
        ExprKind::Nil => ConstValue::Nil,
        ExprKind::True => ConstValue::Bool(true),
        ExprKind::False => ConstValue::Bool(false),
        ExprKind::Number(n) => ConstValue::Number(*n),
        ExprKind::String(s) => ConstValue::String(s),
        ExprKind::Unary(UnOp::Neg, inner) => match inner.kind {
            ExprKind::Number(n) => ConstValue::Number(number::neg(n)),
            _ => return None,
        },
        _ => return None,
    })
}

impl<'c, B: Backend> Lower<'c, B> {
    /// Creates a new lowering driver over `backend` and `captured` declaration metadata.
    #[must_use]
    pub fn new(backend: B, captured: &'c [CaptureMode], max_depth: u32, max_upvalues: u8) -> Self {
        Self {
            backend,
            functions: Vec::new(),
            scope: ScopeIndex::new(),
            captured,
            fuel: FuelAnalyzer::for_chunk(captured),
            depth: 0,
            max_depth,
            max_upvalues: usize::from(max_upvalues),
            goto_order: 0,
        }
    }

    /// Lowers a parsed chunk (vararg main function with zero parameters).
    pub fn lower_chunk(&mut self, block: &Block, end_line: u32) -> LowerResult<B::CompiledFn> {
        self.function(&[], true, block, (0, end_line), 0)
    }

    /// Consumes the driver and returns its backend.
    #[must_use]
    pub fn into_backend(self) -> B {
        self.backend
    }

    #[inline(always)]
    fn top(&self) -> &FunctionFrame<B> {
        self.functions.last().expect("a function")
    }

    #[inline(always)]
    fn f(&mut self) -> &mut FunctionFrame<B> {
        self.functions.last_mut().expect("a function")
    }

    #[inline(always)]
    fn cur_block(&mut self) -> &mut BlockState<B::Jump, B::Label> {
        self.f().blocks.last_mut().expect("a block")
    }

    #[inline(always)]
    fn set_line(&mut self, line: u32) {
        self.f().line = line;
        self.backend.set_line(line);
    }

    fn patch_here(&mut self, jumps: Vec<B::Jump>) -> LowerResult<()> {
        let here = self.backend.pc();
        for jump in jumps {
            self.backend.patch(jump, here)?;
        }
        Ok(())
    }

    fn syntax(&self, line: u32, message: impl Into<String>) -> ParseError {
        ParseError::Syntax(SyntaxError {
            line,
            message: message.into(),
        })
    }

    fn enter(&mut self) -> LowerResult<()> {
        self.depth += 1;
        let line = self.functions.last().map_or(0, |f| f.line);
        if self.depth > self.max_depth.saturating_mul(2) {
            return Err(self.syntax(line, "chunk has too many syntax levels"));
        }
        self.backend.on_enter(self.depth, line)
    }

    fn alloc(&mut self, count: u32) -> LowerResult<u8> {
        let f = self.f();
        let line = f.line;
        let first = f.free;
        f.free += count;
        if f.free > MAX_REGISTERS {
            return Err(self.syntax(line, "function or expression too complex"));
        }
        f.registers = f.registers.max(f.free);
        Ok(first as u8)
    }

    fn limit(&self, function: usize, limit: usize, what: &str) -> ParseError {
        let message = match self.functions[function].defined {
            0 => format!("main function has more than {limit} {what}"),
            defined => format!("function at line {defined} has more than {limit} {what}"),
        };
        self.syntax(self.top().line, message)
    }

    #[inline(always)]
    fn emit(&mut self, inst: Inst<B::Const, B::RkConst>) {
        self.backend.emit(inst);
    }

    #[inline(always)]
    fn emit_fuel(&mut self, cost: u32) {
        if B::EMITS_FUEL && cost > 0 {
            self.backend.emit(Inst::Fuel(cost));
        }
    }

    #[inline(always)]
    fn emit_expr_fuel(&mut self, e: &Expr) {
        if B::EMITS_FUEL {
            self.emit_fuel(ast_fuel::expr_cost(e));
        }
    }

    #[inline(always)]
    fn plan_block(&mut self, block: &Block) -> Option<BlockPlan> {
        B::EMITS_FUEL.then(|| self.fuel.block_plan(block))
    }

    #[inline(always)]
    fn plan_block_with_decls(
        &mut self,
        block: &Block,
        first_decl: u32,
        decl_count: usize,
    ) -> Option<BlockPlan> {
        B::EMITS_FUEL.then(|| {
            self.fuel
                .block_plan_with_decls(block, first_decl, decl_count)
        })
    }

    // --- variables ---------------------------------------------------------------------------------------

    fn declare_local(&mut self, name: &Name, register: u8, decl: u32) -> LowerResult<bool> {
        let capture = self.captured[decl as usize];
        if self.top().locals.len() >= MAX_LOCALS {
            return Err(self.limit(self.functions.len() - 1, MAX_LOCALS, "local variables"));
        }
        let function = self.functions.len() - 1;
        let captured = capture != CaptureMode::None;
        let meta = self.backend.declare_local(name, register, captured);
        let f = self.f();
        let position = f.locals.len();
        f.locals.push(LocalVar {
            name: name.clone(),
            register,
            capture,
            meta,
        });
        self.scope
            .declare(name, (function, position), &mut self.backend);
        Ok(captured)
    }

    fn resolve(&mut self, name: &Name) -> LowerResult<Var<B::Const>> {
        let current = self.functions.len() - 1;
        self.backend.visit(Work::Names, 1);
        match self.scope.innermost(name).copied() {
            Some((function, position)) if function == current => {
                let local = &self.functions[current].locals[position];
                Ok(Var::Local(
                    local.register,
                    local.capture != CaptureMode::None,
                ))
            }
            Some((owner, _)) => {
                let (index, is_cell) = self.upvalue(current, owner, name)?;
                Ok(Var::Upvalue(index, is_cell))
            }
            None => Ok(Var::Global(
                self.backend.constant(ConstValue::String(name))?,
            )),
        }
    }

    fn upvalue(&mut self, function: usize, owner: usize, name: &Name) -> LowerResult<(u8, bool)> {
        assert!(
            owner < function,
            "an upvalue comes from an enclosing function"
        );
        if let Some(&entry) = self.functions[function].upvalues.get(name) {
            return Ok(entry);
        }
        let parent = function - 1;
        let (source, is_cell) = if owner == parent {
            let (_, position) = *self.scope.innermost(name).expect("owner's local is active");
            let local = &self.functions[parent].locals[position];
            assert_ne!(
                local.capture,
                CaptureMode::None,
                "the resolver marks every local a nested function uses"
            );
            let is_cell = local.capture == CaptureMode::Cell;
            (CaptureSource::Local(local.register, is_cell), is_cell)
        } else {
            let (parent_idx, is_cell) = self.upvalue(parent, owner, name)?;
            (CaptureSource::Upvalue(parent_idx, is_cell), is_cell)
        };
        if self.functions[function].upvalues.len() >= self.max_upvalues {
            return Err(self.limit(function, self.max_upvalues, "upvalues"));
        }
        let next_count = (self.functions[function].upvalues.len() + 1) as u8;
        self.backend.on_upvalue_count(
            next_count,
            self.top().line,
            self.functions[function].defined,
        );
        let cost = compile_capture();
        self.backend.spend_fuel(cost)?;
        self.backend.visit(Work::Steps, cost as usize);
        let index = u8::try_from(self.functions[function].upvalues.len())
            .expect("the limit is a u8, so every index below it fits");
        self.backend.record_capture(function, source);
        self.functions[function]
            .upvalues
            .insert(name.clone(), (index, is_cell));
        Ok((index, is_cell))
    }

    // --- functions and blocks ----------------------------------------------------------------------------

    fn function(
        &mut self,
        params: &[Name],
        vararg: bool,
        body: &Block,
        (line, end_line): (u32, u32),
        first_decl: u32,
    ) -> LowerResult<B::CompiledFn> {
        self.enter()?;
        self.backend.begin_function(line);
        self.functions.push(FunctionFrame {
            upvalues: BTreeMap::new(),
            locals: Vec::new(),
            blocks: Vec::new(),
            free: 0,
            registers: 2,
            line,
            defined: line,
            vararg,
        });
        if params.len() > MAX_LOCALS {
            return Err(self.limit(self.functions.len() - 1, MAX_LOCALS, "local variables"));
        }
        let plan = self.plan_block_with_decls(body, first_decl, params.len());
        self.emit_fuel(plan.as_ref().map_or(0, |p| {
            ast_fuel::function_entry_burn(params.len(), p.entry_weight)
        }));
        let first = self.alloc(params.len() as u32)?;
        for (i, param) in params.iter().enumerate() {
            self.declare_local(param, first + i as u8, first_decl + i as u32)?;
        }
        self.block_with_plan(body, plan.as_ref(), 0, false, false)?;
        self.set_line(if line == 0 { 0 } else { end_line });
        self.emit(Inst::Return(0, 1));
        for local in self
            .functions
            .last()
            .expect("a function")
            .locals
            .iter()
            .rev()
        {
            self.scope.end(&local.name, &mut self.backend);
        }
        let frame = self.functions.pop().expect("a function");
        let compiled = self.backend.finish_function(
            frame.upvalues,
            frame.registers,
            params.len() as u8,
            vararg,
            (line, end_line),
        )?;
        self.depth -= 1;
        Ok(compiled)
    }

    fn block_with_plan(
        &mut self,
        block: &Block,
        plan: Option<&BlockPlan>,
        entry_burn: u32,
        is_loop: bool,
        is_repeat: bool,
    ) -> LowerResult<()> {
        self.begin_block(is_loop, is_repeat);
        self.statements_with_plan(block, plan, entry_burn)?;
        self.end_block()
    }

    fn begin_block(&mut self, is_loop: bool, is_repeat: bool) {
        let f = self.f();
        f.blocks.push(BlockState {
            active: f.locals.len(),
            free: f.free,
            is_loop,
            is_repeat,
            breaks: Vec::new(),
            labels: BTreeMap::new(),
            gotos: BTreeMap::new(),
        });
    }

    fn statements_with_plan(
        &mut self,
        block: &Block,
        plan: Option<&BlockPlan>,
        entry_burn: u32,
    ) -> LowerResult<()> {
        self.enter()?;
        self.emit_fuel(entry_burn);
        // Where the labels that end the block begin; scanned once since looking from each statement is quadratic
        // in a block of labels.
        let trailing_labels = block
            .statements
            .iter()
            .rposition(|s| !matches!(s, Statement::Label { .. }))
            .map_or(0, |last| last + 1);
        self.backend
            .visit(Work::Steps, block.statements.len() - trailing_labels + 1);
        for (i, statement) in block.statements.iter().enumerate() {
            self.emit_fuel(plan.map_or(0, |p| p.before_stmt[i]));
            let at_end = block.ret.is_none() && i + 1 >= trailing_labels;
            self.statement(statement, at_end)?;
            let f = self.f();
            let block_free = f.blocks.last().expect("a block").free;
            let free = f
                .locals
                .last()
                .map_or(block_free, |l| u32::from(l.register) + 1);
            f.free = free.max(block_free);
        }
        if let Some((values, line)) = &block.ret {
            self.set_line(*line);
            self.emit_fuel(plan.map_or(0, |p| p.before_ret));
            self.ret(values)?;
        }
        self.depth -= 1;
        Ok(())
    }

    fn end_block(&mut self) -> LowerResult<()> {
        let block = self.f().blocks.pop().expect("a block");
        let end = self.backend.pc();
        let f = self.functions.last_mut().expect("a function");
        for local in &f.locals[block.active..] {
            self.backend.end_local(local.meta, end);
        }
        for local in f.locals[block.active..].iter().rev() {
            self.scope.end(&local.name, &mut self.backend);
        }
        f.locals.truncate(block.active);
        f.free = block.free;
        if block.is_loop {
            self.patch_here(block.breaks)?;
        } else if !block.breaks.is_empty() {
            let outer = self
                .f()
                .blocks
                .iter_mut()
                .rev()
                .find(|b| b.is_loop)
                .expect("break was checked to be in a loop");
            outer.breaks.extend(block.breaks);
        }
        if block.gotos.is_empty() {
            return Ok(());
        }
        if !self.top().blocks.is_empty() {
            return self.propagate_gotos(block.gotos, block.active);
        }
        let (name, goto) = block
            .gotos
            .iter()
            .flat_map(|(name, list)| list.iter().map(move |goto| (name, goto)))
            .min_by_key(|(_, goto)| goto.order)
            .expect("a pending goto");
        Err(self.syntax(goto.line, format!("undefined label '{}'", shown(name))))
    }

    fn propagate_gotos(
        &mut self,
        gotos: BTreeMap<Name, Vec<PendingGoto<B::Jump>>>,
        active: usize,
    ) -> LowerResult<()> {
        for (name, list) in gotos {
            // A jump can cross many blocks; its token paid for recording it, so each transfer pays separately.
            let price = compile_goto_propagate(list.len(), name.len());
            self.backend.spend_fuel(price)?;
            self.backend.visit(Work::Steps, price as usize);
            if let Some(&pc) = self.cur_block().labels.get(&name) {
                for goto in list {
                    self.backend.patch(goto.jump, pc)?;
                }
                continue;
            }
            let moved = list.into_iter().map(|goto| PendingGoto {
                active: goto.active.min(active),
                ..goto
            });
            self.cur_block()
                .gotos
                .entry(name)
                .or_default()
                .extend(moved);
        }
        Ok(())
    }

    // --- statements --------------------------------------------------------------------------------------

    fn statement(&mut self, statement: &Statement, at_end: bool) -> LowerResult<()> {
        match statement {
            Statement::Call(e) => {
                self.set_line(e.line);
                let base = self.top().free;
                self.call(e, Want::Fixed(0))?;
                self.f().free = base;
                Ok(())
            }
            Statement::Local {
                names,
                values,
                line,
                first_decl,
            } => {
                self.set_line(*line);
                let base = self.alloc(0)?;
                self.expr_list(values, names.len())?;
                for (i, name) in names.iter().enumerate() {
                    self.declare_local(name, base + i as u8, *first_decl + i as u32)?;
                }
                self.f().free = u32::from(base) + names.len() as u32;
                Ok(())
            }
            Statement::Assign {
                targets,
                values,
                line,
            } => {
                self.set_line(*line);
                self.assign(targets, values)
            }
            Statement::Do(block) => {
                let plan = self.plan_block(block);
                let burn = plan.as_ref().map_or(0, |p| p.entry_weight);
                self.block_with_plan(block, plan.as_ref(), burn, false, false)
            }
            Statement::While { condition, body } => self.while_stmt(condition, body),
            Statement::Repeat { body, condition } => self.repeat_stmt(body, condition),
            Statement::If { arms, otherwise } => self.if_stmt(arms, otherwise.as_ref()),
            Statement::NumericFor {
                var,
                start,
                limit,
                step,
                body,
                line,
                decl,
            } => self.numeric_for(var, start, limit, step.as_ref(), body, (*line, *decl)),
            Statement::GenericFor {
                names,
                values,
                body,
                line,
                call_line,
                first_decl,
            } => self.generic_for(names, values, body, (*line, *call_line), *first_decl),
            Statement::LocalFunction { name, body, decl } => self.local_fn_stmt(name, body, *decl),
            Statement::Break { line } => {
                self.set_line(*line);
                if !self.top().blocks.iter().any(|b| b.is_loop) {
                    return Err(self.syntax(*line, "no loop to break near 'break'"));
                }
                let jump = self.backend.emit_jump();
                self.cur_block().breaks.push(jump);
                Ok(())
            }
            Statement::Goto { label, line } => self.goto(label, *line),
            Statement::Label { name, line } => self.label(name, *line, at_end),
        }
    }

    fn while_stmt(&mut self, condition: &Expr, body: &Block) -> LowerResult<()> {
        let start = self.backend.pc();
        self.set_line(condition.line);
        if B::EMITS_FUEL {
            self.emit_fuel(ast_fuel::while_header_burn(condition));
        }
        let exits = self.jump_if(condition, false)?;
        self.begin_block(true, false);
        let plan = self.plan_block(body);
        self.statements_with_plan(
            body,
            plan.as_ref(),
            plan.as_ref().map_or(0, |p| p.entry_weight),
        )?;
        let back = self.backend.emit_jump();
        self.backend.patch(back, start)?;
        self.patch_here(exits)?;
        self.end_block()
    }

    fn repeat_stmt(&mut self, body: &Block, condition: &Expr) -> LowerResult<()> {
        let start = self.backend.pc();
        self.begin_block(true, true);
        self.begin_block(false, true);
        let plan = self.plan_block(body);
        let burn = plan
            .as_ref()
            .map_or(0, |p| ast_fuel::repeat_body_burn(p.entry_weight));
        self.statements_with_plan(body, plan.as_ref(), burn)?;
        self.set_line(condition.line);
        self.emit_expr_fuel(condition);
        for jump in self.jump_if(condition, false)? {
            self.backend.patch(jump, start)?;
        }
        self.end_block()?;
        self.end_block()
    }

    fn if_stmt(&mut self, arms: &[(Expr, Block)], otherwise: Option<&Block>) -> LowerResult<()> {
        let if_plan = B::EMITS_FUEL.then(|| self.fuel.if_plan(arms, otherwise));
        let mut escapes = Vec::new();
        for (i, (condition, block)) in arms.iter().enumerate() {
            let (then_diff, else_diff) = if_plan.as_ref().map_or((0, 0), |p| p.arms[i]);
            let skip = self.jump_if(condition, false)?;
            let plan = self.plan_block(block);
            self.block_with_plan(block, plan.as_ref(), then_diff, false, false)?;
            if i + 1 < arms.len() || otherwise.is_some() || else_diff > 0 {
                escapes.push(self.backend.emit_jump());
            }
            self.patch_here(skip)?;
            self.emit_fuel(else_diff);
        }
        if let Some(block) = otherwise {
            let plan = self.plan_block(block);
            self.block_with_plan(block, plan.as_ref(), 0, false, false)?;
        }
        self.patch_here(escapes)
    }

    fn local_fn_stmt(&mut self, name: &Name, body: &FunctionBody, decl: u32) -> LowerResult<()> {
        self.set_line(body.line);
        let register = self.alloc(1)?;
        // A recursive function's cell must start nil even when this register previously held another local,
        // so clear the slot before `declare_local` wraps it in a cell.
        if self.captured[decl as usize] != CaptureMode::None {
            self.emit(Inst::LoadNil(register, 0));
        }
        let captured = self.declare_local(name, register, decl)?;
        if captured {
            let temp = self.alloc(1)?;
            self.closure(body, temp)?;
            self.emit(Inst::SetCell(register, temp));
        } else {
            self.closure(body, register)?;
        }
        Ok(())
    }

    fn goto(&mut self, name: &Name, line: u32) -> LowerResult<()> {
        self.set_line(line);
        let jump = self.backend.emit_jump();
        if let Some(&pc) = self.cur_block().labels.get(name) {
            return self.backend.patch(jump, pc);
        }
        let order = self.goto_order;
        self.goto_order += 1;
        let active = self.top().locals.len();
        self.cur_block()
            .gotos
            .entry(name.clone())
            .or_default()
            .push(PendingGoto {
                jump,
                order,
                active,
                line,
            });
        Ok(())
    }

    fn label(&mut self, name: &Name, line: u32, at_end: bool) -> LowerResult<()> {
        if self.cur_block().labels.contains_key(name) {
            return Err(self.syntax(line, format!("duplicate label '{}'", shown(name))));
        }
        let pc = self.backend.pc();
        let active = {
            let f = self.top();
            let block = f.blocks.last().expect("a block");
            // A label at the end of its block is outside the block's locals (not in a repeat, whose test sees them).
            if at_end && !block.is_repeat {
                block.active
            } else {
                f.locals.len()
            }
        };
        let pending = self.cur_block().gotos.remove(name).unwrap_or_default();
        for goto in pending {
            if goto.active < active {
                let local = &self.top().locals[goto.active].name;
                return Err(self.syntax(
                    goto.line,
                    format!(
                        "<goto {}> jumps into the scope of local '{}'",
                        shown(name),
                        shown(local)
                    ),
                ));
            }
            self.backend.patch(goto.jump, pc)?;
        }
        self.cur_block().labels.insert(name.clone(), pc);
        Ok(())
    }

    fn numeric_for(
        &mut self,
        var: &Name,
        start: &Expr,
        limit: &Expr,
        step: Option<&Expr>,
        body: &Block,
        (line, decl): (u32, u32),
    ) -> LowerResult<()> {
        self.set_line(line);
        let base = self.alloc(0)?;
        self.expr_to_next(start)?;
        self.expr_to_next(limit)?;
        let r = self.alloc(1)?;
        match step {
            Some(step) => self.expr_to_reg(step, r)?,
            None => {
                let k = self.backend.constant(ConstValue::Number(1.0))?;
                self.emit(Inst::LoadK(r, k));
            }
        }
        self.set_line(line);
        let prep = self.backend.emit_for_prep(base);
        self.begin_block(true, false);
        let body_start = self.backend.pc();
        let plan = self.plan_block_with_decls(body, decl, 1);
        self.emit_fuel(
            plan.as_ref()
                .map_or(0, |p| ast_fuel::numeric_for_body_burn(p.entry_weight)),
        );
        let register = self.alloc(1)?;
        self.declare_local(var, register, decl)?;
        self.block_with_plan(body, plan.as_ref(), 0, false, false)?;
        self.set_line(line);
        let kind = if step.is_none() {
            LoopBack::For1
        } else {
            LoopBack::For
        };
        self.backend.emit_loop_back(kind, base, body_start)?;
        let after_loop = self.backend.pc();
        self.backend.patch(prep, after_loop)?;
        self.end_block()?;
        self.f().free = u32::from(base);
        Ok(())
    }

    fn generic_for(
        &mut self,
        names: &[Name],
        values: &[Expr],
        body: &Block,
        (line, call_line): (u32, u32),
        first_decl: u32,
    ) -> LowerResult<()> {
        self.set_line(line);
        let base = self.alloc(0)?;
        self.expr_list(values, 3)?;
        self.f().free = u32::from(base) + 3;
        let to_call = self.backend.emit_jump();
        self.begin_block(true, false);
        let body_start = self.backend.pc();
        let plan = self.plan_block_with_decls(body, first_decl, names.len());
        self.emit_fuel(plan.as_ref().map_or(0, |p| p.entry_weight));
        let first = self.alloc(names.len() as u32)?;
        for (i, name) in names.iter().enumerate() {
            self.declare_local(name, first + i as u8, first_decl + i as u32)?;
        }
        self.block_with_plan(body, plan.as_ref(), 0, false, false)?;
        let call = self.backend.pc();
        let start = self.top().locals.len() - names.len();
        for local in &self.functions.last().expect("a function").locals[start..] {
            self.backend.end_local(local.meta, call);
        }
        self.backend.patch(to_call, call)?;
        self.set_line(call_line);
        self.emit_fuel(ast_fuel::GENERIC_FOR_STEP_COST);
        let free = self.alloc(3)?;
        self.f().free = u32::from(free);
        self.emit(Inst::ForEachCall(base, names.len() as u8));
        self.backend
            .emit_loop_back(LoopBack::ForEach, base, body_start)?;
        self.end_block()?;
        self.f().free = u32::from(base);
        Ok(())
    }

    // --- assignments and returns -------------------------------------------------------------------------

    fn assign(&mut self, targets: &[Expr], values: &[Expr]) -> LowerResult<()> {
        let base = self.top().free;
        if let ([target], [value]) = (targets, values) {
            match &target.kind {
                ExprKind::Name(name) => match self.resolve(name)? {
                    Var::Local(register, false) => self.expr_to_reg(value, register)?,
                    var => {
                        let v = self.expr_to_any(value)?;
                        self.emit(Inst::StoreVar(var, v));
                    }
                },
                ExprKind::Index(table, key) => {
                    let table = self.expr_to_any(table)?;
                    let key = self.expr_to_rk(key)?;
                    let value = self.expr_to_rk(value)?;
                    self.emit(Inst::SetTable(table, key, value));
                }
                _ => unreachable!("the parser only builds names and indexes as targets"),
            }
            self.f().free = base;
            return Ok(());
        }
        self.assign_multi(targets, values)?;
        self.f().free = base;
        Ok(())
    }

    fn assign_multi(&mut self, targets: &[Expr], values: &[Expr]) -> LowerResult<()> {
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
        let saved_key_start = self.alloc(0)?;
        let mut overwritten = [false; MAX_REGISTERS as usize];
        let mut saved_keys = [None; MAX_REGISTERS as usize];
        for (var, key) in places.iter_mut().rev() {
            match (var, key) {
                (Var::Local(register, false), None) => overwritten[usize::from(*register)] = true,
                (_, Some(key)) => {
                    if let Operand::Reg(register) = *key
                        && overwritten[usize::from(register)]
                    {
                        let copy = match saved_keys[usize::from(register)] {
                            Some(copy) => copy,
                            None => {
                                let copy = self.alloc(1)?;
                                self.emit(Inst::Move(copy, register));
                                saved_keys[usize::from(register)] = Some(copy);
                                copy
                            }
                        };
                        *key = Operand::Reg(copy);
                    }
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
                    self.emit(Inst::SetTable(table, key, Operand::Reg(source)));
                }
                (var, _) => self.emit(Inst::StoreVar(var, source)),
            }
        }
        // The frame is scanned for GC roots even after the compiler reclaims these saved-key slots.
        if saved_key_start < first {
            self.emit(Inst::LoadNil(saved_key_start, first - saved_key_start - 1));
        }
        Ok(())
    }

    fn ret(&mut self, values: &[Expr]) -> LowerResult<()> {
        if let [single] = values {
            if matches!(single.kind, ExprKind::Call(..) | ExprKind::Method(..)) {
                let base = self.alloc(0)?;
                let args = self.call_setup(single)?;
                self.emit(Inst::TailCall(base, args));
                self.emit(Inst::Return(base, 0));
                return Ok(());
            }
            if let ExprKind::Name(name) = &single.kind
                && let Var::Local(register, false) = self.resolve(name)?
            {
                self.emit(Inst::Return(register, 2));
                return Ok(());
            }
        }
        let base = self.alloc(0)?;
        if values.last().is_some_and(Expr::is_multi) {
            self.expr_list_open(values)?;
            self.emit(Inst::Return(base, 0));
        } else {
            self.expr_list(values, values.len())?;
            self.emit(Inst::Return(base, values.len() as u8 + 1));
        }
        Ok(())
    }

    // --- expression lists & calls ------------------------------------------------------------------------

    fn expr_list(&mut self, values: &[Expr], count: usize) -> LowerResult<()> {
        let base = self.top().free;
        for (i, value) in values.iter().enumerate() {
            if i + 1 == values.len() && value.is_multi() && i < count {
                let wanted = count - i;
                let end = u32::try_from(count).ok().and_then(|c| base.checked_add(c));
                if wanted >= usize::from(u8::MAX) || end.is_none_or(|end| end > MAX_REGISTERS) {
                    return Err(self.syntax(self.top().line, "function or expression too complex"));
                }
                self.multi(value, Want::Fixed(wanted as u8))?;
                self.f().free = base + count as u32;
                self.alloc(0)?;
                return Ok(());
            }
            self.expr_to_next(value)?;
        }
        let given = values.len();
        if given < count {
            let first = self.alloc((count - given) as u32)?;
            self.emit(Inst::LoadNil(first, (count - given - 1) as u8));
        }
        self.f().free = base + count as u32;
        Ok(())
    }

    fn expr_list_open(&mut self, values: &[Expr]) -> LowerResult<()> {
        let (last, rest) = values.split_last().expect("an open list has a last value");
        for value in rest {
            self.expr_to_next(value)?;
        }
        self.multi(last, Want::All)
    }

    fn call_setup(&mut self, e: &Expr) -> LowerResult<u8> {
        let base = self.top().free;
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

    fn method_setup(&mut self, base: u32, object: u8, name: &[u8]) -> LowerResult<()> {
        self.f().free = base;
        let a = self.alloc(2)?;
        let k = self.backend.constant(ConstValue::String(name))?;
        if !self.backend.emit_self_field(a, object, k) {
            let key = self.rk_constant(k)?;
            self.emit(Inst::SelfMethodAux(a, object, key));
        }
        self.f().free = base + 2;
        Ok(())
    }

    fn call_arguments(&mut self, base: u32, args: &[Expr], line: u32) -> LowerResult<u8> {
        self.set_line(line);
        let field = if args.last().is_some_and(Expr::is_multi) {
            self.expr_list_open(args)?;
            0
        } else {
            for arg in args {
                self.expr_to_next(arg)?;
            }
            (self.top().free - base) as u8
        };
        self.set_line(line);
        Ok(field)
    }

    fn call(&mut self, e: &Expr, want: Want) -> LowerResult<()> {
        let base = self.alloc(0)?;
        let args = self.call_setup(e)?;
        self.emit(Inst::Call(base, args, want));
        self.f().free = u32::from(base);
        Ok(())
    }

    fn multi(&mut self, e: &Expr, want: Want) -> LowerResult<()> {
        let base = self.top().free;
        match e.kind {
            ExprKind::Dots => {
                if !self.top().vararg {
                    return Err(self.syntax(
                        e.line,
                        "cannot use '...' outside a vararg function near '...'",
                    ));
                }
                let a = self.alloc(0)?;
                self.emit(Inst::VarArg(a, want));
            }
            _ => self.call(e, want)?,
        }
        if let Want::Fixed(n) = want {
            self.f().free = base;
            self.alloc(u32::from(n))?;
        }
        Ok(())
    }

    // --- single expressions ------------------------------------------------------------------------------

    fn expr_to_next(&mut self, e: &Expr) -> LowerResult<u8> {
        let r = self.alloc(1)?;
        self.expr_to_reg(e, r)?;
        Ok(r)
    }

    fn expr_to_any(&mut self, e: &Expr) -> LowerResult<u8> {
        if let ExprKind::Name(name) = &e.kind
            && let Var::Local(register, false) = self.resolve(name)?
        {
            return Ok(register);
        }
        self.expr_to_next(e)
    }

    fn rk_constant(&mut self, k: B::Const) -> LowerResult<Operand<B::RkConst>> {
        if let Some(rk) = self.backend.const_to_rk(k) {
            return Ok(Operand::Const(rk));
        }
        let r = self.alloc(1)?;
        self.emit(Inst::LoadK(r, k));
        Ok(Operand::Reg(r))
    }

    fn expr_to_rk(&mut self, e: &Expr) -> LowerResult<Operand<B::RkConst>> {
        if let Some(value) = constant_of(e) {
            let k = self.backend.constant(value)?;
            return self.rk_constant(k);
        }
        Ok(Operand::Reg(self.expr_to_any(e)?))
    }

    /// Whether an expression that needs the registers above its target, or writes it before reading every operand,
    /// must go through a temporary: unless the target is the newest register and belongs to no active local.
    fn needs_temp(&self, register: u8) -> bool {
        if u32::from(register) + 1 != self.top().free {
            return true;
        }
        // Active locals sit in rising register order, so binary search finds the owner without a 200-local scan
        // on every expression.
        let locals = &self.top().locals;
        debug_assert!(
            locals
                .windows(2)
                .all(|pair| pair[0].register < pair[1].register),
            "active locals have rising registers"
        );
        let at = locals.partition_point(|l| l.register < register);
        locals.get(at).is_some_and(|l| l.register == register)
    }

    fn expr_to_reg(&mut self, e: &Expr, reg: u8) -> LowerResult<()> {
        self.enter()?;
        let saved = self.top().free;
        self.set_line(e.line);
        if let Some(value) = constant_of(e) {
            match value {
                ConstValue::Nil => self.emit(Inst::LoadNil(reg, 0)),
                ConstValue::Bool(v) => self.emit(Inst::LoadBool(reg, v, false)),
                _ => {
                    let k = self.backend.constant(value)?;
                    self.emit(Inst::LoadK(reg, k));
                }
            }
        } else if e
            .suffix_receiver()
            .is_some_and(|receiver| receiver.suffix_receiver().is_some())
        {
            self.suffix_chain_to_reg(e, reg)?;
        } else {
            self.expr_kind_to_reg(e, reg)?;
        }
        self.f().free = saved;
        self.depth -= 1;
        Ok(())
    }

    fn expr_kind_to_reg(&mut self, e: &Expr, reg: u8) -> LowerResult<()> {
        match &e.kind {
            ExprKind::Dots | ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::Table(_)
                if self.needs_temp(reg) =>
            {
                let temp = self.alloc(1)?;
                self.expr_to_reg(e, temp)?;
                self.emit(Inst::Move(reg, temp));
            }
            ExprKind::Dots | ExprKind::Call(..) | ExprKind::Method(..) => {
                self.f().free = u32::from(reg);
                self.multi(e, Want::Fixed(1))?;
            }
            ExprKind::Table(fields) => self.table(fields, reg)?,
            ExprKind::Function(body) => self.closure(body, reg)?,
            ExprKind::Name(name) => {
                let var = self.resolve(name)?;
                self.emit(Inst::LoadVar(reg, var));
            }
            ExprKind::Index(table, key) => {
                if let (ExprKind::Name(obj), ExprKind::String(field)) = (&table.kind, &key.kind)
                    && let Var::Upvalue(index, false) = self.resolve(obj)?
                {
                    self.set_line(e.line);
                    if self.backend.emit_get_upval_field(reg, index, field)? {
                        return Ok(());
                    }
                }
                let table = self.expr_to_any(table)?;
                let key = self.expr_to_rk(key)?;
                self.set_line(e.line);
                self.emit(Inst::GetTable(reg, table, key));
            }
            ExprKind::Paren(inner) => self.expr_to_reg(inner, reg)?,
            ExprKind::Unary(op, inner) => {
                let src = self.expr_to_any(inner)?;
                self.set_line(e.line);
                self.emit(Inst::Unary(*op, reg, src));
            }
            ExprKind::Binary(op, _, _) => match op {
                BinOp::And | BinOp::Or => self.logical_to_reg(e, *op, reg)?,
                BinOp::Concat => self.concat_to_reg(e, reg)?,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    let jumps = self.jump_if(e, true)?;
                    self.emit(Inst::LoadBool(reg, false, true));
                    self.patch_here(jumps)?;
                    self.emit(Inst::LoadBool(reg, true, false));
                }
                _ => self.arith_to_reg(e, reg)?,
            },
            ExprKind::Nil
            | ExprKind::True
            | ExprKind::False
            | ExprKind::Number(_)
            | ExprKind::String(_) => unreachable!("folded above"),
        }
        Ok(())
    }

    fn suffix_chain_to_reg(&mut self, e: &Expr, reg: u8) -> LowerResult<()> {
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
            self.set_line(suffix.line);
            match &suffix.kind {
                ExprKind::Index(_, key) => {
                    let key = self.expr_to_rk(key)?;
                    self.set_line(suffix.line);
                    let target = if index == last { reg } else { result };
                    self.emit(Inst::GetTable(target, result, key));
                    written = target;
                }
                ExprKind::Call(_, args) | ExprKind::Method(_, _, args) => {
                    if let ExprKind::Method(_, name, _) = &suffix.kind {
                        self.method_setup(base, result, name)?;
                    }
                    let args = self.call_arguments(base, args, suffix.line)?;
                    self.emit(Inst::Call(result, args, Want::Fixed(1)));
                    written = result;
                }
                _ => unreachable!("a suffix"),
            }
            self.f().free = base + 1;
        }
        if written != reg {
            self.emit(Inst::Move(reg, written));
        }
        Ok(())
    }

    fn arith_to_reg(&mut self, e: &Expr, reg: u8) -> LowerResult<()> {
        let mut spine = Vec::new();
        let mut node = e;
        while let ExprKind::Binary(
            op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow),
            left,
            right,
        ) = &node.kind
        {
            spine.push((*op, right.as_ref(), node.line));
            node = left;
        }
        let saved = self.top().free;
        let mut acc = self.expr_to_rk(node)?;
        let temp = if spine.len() > 1 {
            Some(self.alloc(1)?)
        } else {
            None
        };
        let steps = spine.len();
        for (i, (op, right, line)) in spine.into_iter().rev().enumerate() {
            let rhs = self.expr_to_rk(right)?;
            self.set_line(line);
            let dst = if i + 1 == steps {
                reg
            } else {
                temp.expect("a temporary for a chain")
            };
            self.emit(Inst::Arith(op, dst, acc, rhs));
            acc = Operand::Reg(dst);
            self.f().free = temp.map_or(saved, |t| u32::from(t) + 1);
        }
        self.f().free = saved;
        Ok(())
    }

    fn concat_to_reg(&mut self, e: &Expr, reg: u8) -> LowerResult<()> {
        let mut operands = Vec::new();
        let mut node = e;
        while let ExprKind::Binary(BinOp::Concat, left, right) = &node.kind {
            operands.push(left.as_ref());
            node = right;
        }
        operands.push(node);
        let first = self.top().free as u8;
        for operand in &operands {
            self.expr_to_next(operand)?;
        }
        self.set_line(e.line);
        self.emit(Inst::Concat(reg, first, first + (operands.len() - 1) as u8));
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

    fn logical_to_reg(&mut self, e: &Expr, op: BinOp, reg: u8) -> LowerResult<()> {
        let (first, rights) = Self::logical_spine(e, op);
        let target = if self.needs_temp(reg) {
            self.alloc(1)?
        } else {
            reg
        };
        self.expr_to_reg(first, target)?;
        let mut ends = Vec::new();
        for right in rights {
            self.emit(Inst::Test(target, op == BinOp::Or, false));
            ends.push(self.backend.emit_jump());
            self.set_line(right.line);
            self.emit_expr_fuel(right);
            self.expr_to_reg(right, target)?;
        }
        self.patch_here(ends)?;
        if target != reg {
            self.emit(Inst::Move(reg, target));
        }
        Ok(())
    }

    // --- conditional jumps -------------------------------------------------------------------------------

    fn jump_if(&mut self, e: &Expr, when: bool) -> LowerResult<Vec<B::Jump>> {
        self.enter()?;
        let saved = self.top().free;
        self.set_line(e.line);
        let jumps = match &e.kind {
            ExprKind::Nil | ExprKind::False => {
                if when {
                    Vec::new()
                } else {
                    vec![self.backend.emit_jump()]
                }
            }
            ExprKind::True | ExprKind::Number(_) | ExprKind::String(_) => {
                if when {
                    vec![self.backend.emit_jump()]
                } else {
                    Vec::new()
                }
            }
            ExprKind::Unary(UnOp::Not, inner) => self.jump_if(inner, !when)?,
            ExprKind::Paren(inner) => self.jump_if(inner, when)?,
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), _, _) => {
                self.jump_if_logical(e, *op, when)?
            }
            ExprKind::Binary(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                left,
                right,
            ) => self.jump_if_cmp(*op, left, right, e.line, when, saved)?,
            _ => {
                let a = self.expr_to_any(e)?;
                self.emit(Inst::Test(a, when, u32::from(a) >= saved));
                vec![self.backend.emit_jump()]
            }
        };
        self.f().free = saved;
        self.depth -= 1;
        Ok(jumps)
    }

    fn jump_if_logical(&mut self, e: &Expr, op: BinOp, when: bool) -> LowerResult<Vec<B::Jump>> {
        let (first, rights) = Self::logical_spine(e, op);
        let decisive = op == BinOp::Or;
        let (last, mid) = rights.split_last().expect("two operands at least");
        let (mut out, mut past) = (Vec::new(), Vec::new());
        let mut route = |jumps: Vec<B::Jump>| {
            if decisive == when {
                out.extend(jumps);
            } else {
                past.extend(jumps);
            }
        };
        route(self.jump_if(first, decisive)?);
        for &operand in mid {
            self.set_line(operand.line);
            self.emit_expr_fuel(operand);
            route(self.jump_if(operand, decisive)?);
        }
        self.set_line(last.line);
        self.emit_expr_fuel(last);
        out.extend(self.jump_if(last, when)?);
        self.patch_here(past)?;
        Ok(out)
    }

    fn jump_if_cmp(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
        line: u32,
        when: bool,
        saved: u32,
    ) -> LowerResult<Vec<B::Jump>> {
        let (kind, swap, negate) = match op {
            BinOp::Eq => (CmpKind::Eq, false, false),
            BinOp::Ne => (CmpKind::Eq, false, true),
            BinOp::Lt => (CmpKind::Lt, false, false),
            BinOp::Le => (CmpKind::Le, false, false),
            BinOp::Gt => (CmpKind::Lt, true, false),
            _ => (CmpKind::Le, true, false),
        };
        let (lhs, rhs) = (self.expr_to_rk(left)?, self.expr_to_rk(right)?);
        let (lhs, rhs) = if swap { (rhs, lhs) } else { (lhs, rhs) };
        let clear = u8::from(matches!(lhs, Operand::Reg(r) if u32::from(r) >= saved))
            | (u8::from(matches!(rhs, Operand::Reg(r) if u32::from(r) >= saved)) << 1);
        self.set_line(line);
        self.emit(Inst::Cmp(kind, when != negate, clear, lhs, rhs));
        Ok(vec![self.backend.emit_jump()])
    }

    // --- tables & closures -------------------------------------------------------------------------------

    fn flush_list(&mut self, table: u8, pending: &mut u32, stored: &mut u32) {
        if *pending > 0 {
            self.emit(Inst::SetList(table, *pending as u8 + 1, *stored + 1));
            *stored += *pending;
            *pending = 0;
            self.f().free = u32::from(table) + 1;
        }
    }

    fn try_dup_table(&mut self, fields: &[Field], reg: u8) -> LowerResult<bool> {
        let len = fields.len();
        if len == 0
            || len > 16
            || self.top().free != u32::from(reg) + 1
            || u32::from(reg) + 1 + len as u32 > MAX_REGISTERS
        {
            return Ok(false);
        }
        // Check eligibility before interning anything: all fields must be distinct string literal keys
        // (excluding "__mode" and "__gc", which require full metatable hooks via SetTable instead of DUPTABLE).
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
        let template = self.backend.register_table_template(&raw_keys)?;
        for field in fields {
            let Field::Keyed(_, value) = field else {
                unreachable!("checked above")
            };
            self.expr_to_next(value)?;
        }
        self.backend.emit_dup_table(reg, template);
        self.f().free = u32::from(reg) + 1;
        Ok(true)
    }

    fn table(&mut self, fields: &[Field], reg: u8) -> LowerResult<()> {
        if self.try_dup_table(fields, reg)? {
            return Ok(());
        }
        let array = fields
            .iter()
            .filter(|f| matches!(f, Field::Positional(_)))
            .count();
        self.emit(Inst::NewTable(reg, array, fields.len() - array));
        let (mut pending, mut stored) = (0u32, 0u32);
        for (i, field) in fields.iter().enumerate() {
            match field {
                Field::Positional(value) => {
                    if i + 1 == fields.len() && value.is_multi() {
                        self.multi(value, Want::All)?;
                        self.emit(Inst::SetList(reg, 0, stored + 1));
                        self.f().free = u32::from(reg) + 1;
                        return Ok(());
                    }
                    self.expr_to_next(value)?;
                    pending += 1;
                    if pending == FIELDS_PER_FLUSH {
                        self.flush_list(reg, &mut pending, &mut stored);
                    }
                }
                Field::Keyed(key, value) => {
                    self.flush_list(reg, &mut pending, &mut stored);
                    let saved = self.top().free;
                    let (key, value) = (self.expr_to_rk(key)?, self.expr_to_rk(value)?);
                    self.emit(Inst::SetTable(reg, key, value));
                    self.f().free = saved;
                }
            }
        }
        self.flush_list(reg, &mut pending, &mut stored);
        self.f().free = u32::from(reg) + 1;
        Ok(())
    }

    fn closure(&mut self, body: &FunctionBody, reg: u8) -> LowerResult<()> {
        let compiled = self.function(
            &body.params,
            body.vararg,
            &body.body,
            (body.line, body.end_line),
            body.first_decl,
        )?;
        self.set_line(body.line);
        self.backend.emit_closure(reg, compiled);
        Ok(())
    }
}
