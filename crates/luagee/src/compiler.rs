//! The syntax tree to register bytecode, driven by `luagee_syntax::lower::Lower<BytecodeBackend>`.
//!
//! All lexical scoping, local/upvalue/register/goto limits, expression linearization, and static fuel placement
//! live in `luagee_syntax::lower::Lower`; this module supplies only the compact 4-byte bytecode emitter,
//! `Heap` string interning, inline-cache site allocation, record table templates, and `Proto` construction.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64};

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
use crate::work::{self, Work, WorkSink};
use luagee_syntax::fuel::FuelAnalyzer;
use luagee_syntax::lower::{
    Backend, CaptureSource, CmpKind, ConstValue, Inst, LoopBack, Lower, Operand, Var,
};
use luagee_syntax::{BinOp, Name, ParseError, ParsedChunk, SyntaxError, UnOp};

type Compile<T> = Result<T, ParseError>;

fn from_limit(error: LuaError) -> ParseError {
    match error {
        LuaError::Limit(limit) => ParseError::Limit(limit),
        LuaError::Runtime(_) => unreachable!("limit-bounded compiler work only fails at a limit"),
    }
}

/// The fuel a function pays for each upvalue it takes (re-exported for `work::tests`).
#[cfg(test)]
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
    let backend = BytecodeBackend {
        heap,
        chunk,
        source,
        fns: Vec::new(),
        charged_protos: 0,
        fuel_analyzer: FuelAnalyzer::for_chunk(&parsed.block, &parsed.captured),
    };
    let mut lower = Lower::new(backend, &parsed.captured, max_depth, max_upvalues);
    match lower.lower_chunk(&parsed.block, parsed.end_line) {
        Ok(proto) => Ok((proto, lower.into_backend().charged_protos)),
        Err(error) => {
            let backend = lower.into_backend();
            backend.heap.memory = backend.heap.memory.saturating_sub(backend.charged_protos);
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Bytecode backend.

#[derive(Default)]
struct FnCode {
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
    infos: Vec<LocalInfo>,
    line: u32,
}

#[inline(always)]
fn to_rk(op: Operand<u16>) -> Rk {
    match op {
        Operand::Reg(r) => Rk(u16::from(r)),
        Operand::Const(k) => Rk(Rk::CONSTANT + k),
    }
}

fn upvalue_names(indices: BTreeMap<Name, (u8, bool)>) -> Vec<Name> {
    let mut named: Vec<(u8, Name)> = indices
        .into_iter()
        .map(|(name, (index, _))| (index, name))
        .collect();
    named.sort_unstable_by_key(|&(index, _)| index);
    named.into_iter().map(|(_, name)| name).collect()
}

impl FnCode {
    #[inline(always)]
    fn emit(&mut self, op: Op) -> usize {
        self.code.push(op);
        self.lines.push(self.line);
        self.code.len() - 1
    }

    #[inline(always)]
    fn emit_aux(&mut self, op: Op, aux: u32) -> usize {
        let pc = self.code.len();
        self.code.push(op);
        self.lines.push(self.line);
        self.code.push(Op::aux(aux));
        self.lines.push(self.line | AUX_LINE_BIT);
        pc
    }

    #[inline(always)]
    fn emit_ad_or_long(&mut self, short: u8, long: u8, a: u8, value: u32) {
        if let Ok(d16) = u16::try_from(value) {
            self.emit(Op::ad(short, a, d16));
        } else {
            self.emit_aux(Op::a_only(long, a), value);
        }
    }

    fn alloc_site(&mut self, k: u32) -> Option<u16> {
        let _ = u16::try_from(k).ok()?;
        let ks = self
            .constants
            .get(k as usize)
            .copied()
            .and_then(SlotVal::as_string)?;
        let slot = u16::try_from(self.sites.len()).ok()?;
        self.sites.push(ks);
        Some(slot)
    }

    #[inline(always)]
    fn emit_u8_or_aux(&mut self, short: u8, long: u8, a: u8, b: u8, value: u32) {
        if let Ok(c) = u8::try_from(value) {
            self.emit(Op::abc(short, a, b, c));
        } else {
            self.emit_aux(Op::ab(long, a, b), value);
        }
    }

    fn try_emit_field_site(&mut self, short: u8, long: u8, a: u8, b: u8, k: u32) -> bool {
        let Some(site) = self.alloc_site(k) else {
            return false;
        };
        self.emit_u8_or_aux(short, long, a, b, u32::from(site));
        true
    }

    fn emit_rk_aux(&mut self, op: Op, lhs: Operand<u16>, rhs: Operand<u16>) {
        let aux = u32::from(to_rk(lhs).0) | (u32::from(to_rk(rhs).0) << 16);
        self.emit_aux(op, aux);
    }

    fn emit_global(&mut self, short: u8, long: u8, reg: u8, k: u32) {
        if let Some(site) = self.alloc_site(k) {
            self.emit(Op::ad(short, reg, site));
        } else {
            self.emit_aux(Op::a_only(long, reg), k);
        }
    }

    fn string_key_index(&self, key: Operand<u16>) -> Option<u32> {
        let Operand::Const(k) = key else { return None };
        self.constants
            .get(usize::from(k))
            .is_some_and(|v| v.is_string())
            .then_some(u32::from(k))
    }

    fn constant(&mut self, value: SlotVal) -> Compile<u32> {
        let existing = match value.decode() {
            SlotKind::Number(n) => self.numbers.get(&n.to_bits()).copied(),
            SlotKind::String(s) => self.strings.get(&s).copied(),
            SlotKind::Nil => self.nil,
            SlotKind::Boolean(b) => self.booleans[usize::from(b)],
            _ => unreachable!("a constant is a number, string, boolean or nil"),
        };
        if let Some(k) = existing {
            return Ok(k);
        }
        let k =
            u32::try_from(self.constants.len()).map_err(|_| ParseError::Limit(Limit::Memory))?;
        self.constants.push(value);
        match value.decode() {
            SlotKind::Number(n) => {
                self.numbers.insert(n.to_bits(), k);
            }
            SlotKind::String(s) => {
                self.strings.insert(s, k);
            }
            SlotKind::Nil => self.nil = Some(k),
            SlotKind::Boolean(b) => self.booleans[usize::from(b)] = Some(k),
            _ => {}
        }
        Ok(k)
    }

    fn loop_back_offset(here: usize, target: usize) -> Option<i32> {
        i32::try_from(target as i128 - (here as i128 + 2)).ok()
    }

    fn patch(&mut self, from: usize, to: usize) -> Compile<()> {
        let too_long = |line| {
            ParseError::Syntax(SyntaxError {
                line,
                message: "control structure too long".into(),
            })
        };
        match self.code[from].op() {
            OP_JUMP => {
                let offset = to as i128 - from as i128 - 1;
                if !(-(1i128 << 23)..(1i128 << 23)).contains(&offset) {
                    return Err(too_long(self.line));
                }
                self.code[from] = Op::jump(offset as i32);
            }
            OP_FORPREP => {
                let Ok(offset) = i32::try_from(to as i128 - from as i128 - 2) else {
                    return Err(too_long(self.line));
                };
                self.code[from + 1] = Op::aux(offset as u32);
            }
            other => unreachable!("patching opcode {other}"),
        }
        Ok(())
    }

    fn emit_load_var(&mut self, dst: u8, var: Var<u32>) {
        let op = match var {
            Var::Local(r, false) if r != dst => Op::ab(OP_MOVE, dst, r),
            Var::Local(_, false) => return,
            Var::Local(r, true) => Op::ab(OP_GETCELL, dst, r),
            Var::Upvalue(i, true) => Op::ab(OP_GETUPVAL, dst, i),
            Var::Upvalue(i, false) => Op::ab(OP_GETUPVAL_VAL, dst, i),
            Var::Global(k) => return self.emit_global(OP_GETGLOBAL, OP_GETGLOBAL_LONG, dst, k),
        };
        self.emit(op);
    }

    fn emit_store_var(&mut self, var: Var<u32>, src: u8) {
        let op = match var {
            Var::Local(r, false) => Op::ab(OP_MOVE, r, src),
            Var::Local(r, true) => Op::ab(OP_SETCELL, r, src),
            Var::Upvalue(i, is_cell) => {
                debug_assert!(is_cell, "assigned upvalues are always cells");
                Op::ab(OP_SETUPVAL, i, src)
            }
            Var::Global(k) => return self.emit_global(OP_SETGLOBAL, OP_SETGLOBAL_LONG, src, k),
        };
        self.emit(op);
    }

    fn emit_get_table(&mut self, dst: u8, table: u8, key: Operand<u16>) {
        if let Some(k) = self.string_key_index(key)
            && self.try_emit_field_site(OP_GETFIELD, OP_GETFIELD_LONG, dst, table, k)
        {
            return;
        }
        match key {
            Operand::Reg(r) => {
                self.emit(Op::abc(OP_GETTABLE_R, dst, table, r));
            }
            Operand::Const(k) if k <= u16::from(u8::MAX) => {
                self.emit(Op::abc(OP_GETTABLE_K, dst, table, k as u8));
            }
            _ => {
                self.emit_aux(Op::ab(OP_GETTABLE_AUX, dst, table), u32::from(to_rk(key).0));
            }
        }
    }

    fn emit_set_table(&mut self, table: u8, key: Operand<u16>, value: Operand<u16>) {
        if let Operand::Reg(vr) = value
            && let Some(k) = self.string_key_index(key)
            && self.try_emit_field_site(OP_SETFIELD, OP_SETFIELD_LONG, table, vr, k)
        {
            return;
        }
        match (key, value) {
            (Operand::Reg(kr), Operand::Reg(vr)) => {
                self.emit(Op::abc(OP_SETTABLE_RR, table, kr, vr));
            }
            (Operand::Reg(kr), Operand::Const(vk)) if vk <= u16::from(u8::MAX) => {
                self.emit(Op::abc(OP_SETTABLE_RK, table, kr, vk as u8));
            }
            (Operand::Const(kk), Operand::Reg(vr)) if kk <= u16::from(u8::MAX) => {
                self.emit(Op::abc(OP_SETTABLE_KR, table, kk as u8, vr));
            }
            _ => self.emit_rk_aux(Op::a_only(OP_SETTABLE_AUX, table), key, value),
        }
    }

    fn emit_arith(&mut self, op: BinOp, dst: u8, lhs: Operand<u16>, rhs: Operand<u16>) {
        let (arith, fast) = match op {
            BinOp::Add => (ArithOp::Add, Some((OP_ADD_RR, OP_ADD_RK, Some(OP_ADD_KR)))),
            BinOp::Sub => (ArithOp::Sub, Some((OP_SUB_RR, OP_SUB_RK, Some(OP_SUB_KR)))),
            BinOp::Mul => (ArithOp::Mul, Some((OP_MUL_RR, OP_MUL_RK, Some(OP_MUL_KR)))),
            BinOp::Div => (ArithOp::Div, Some((OP_DIV_RR, OP_DIV_RK, Some(OP_DIV_KR)))),
            BinOp::Mod => (ArithOp::Mod, Some((OP_MOD_RR, OP_MOD_RK, None))),
            _ => (ArithOp::Pow, None),
        };
        if let Some((rr, rk, kr)) = fast {
            match (lhs, rhs) {
                (Operand::Reg(b), Operand::Reg(c)) => {
                    self.emit(Op::abc(rr, dst, b, c));
                    return;
                }
                (Operand::Reg(b), Operand::Const(c)) if c <= u16::from(u8::MAX) => {
                    self.emit(Op::abc(rk, dst, b, c as u8));
                    return;
                }
                (Operand::Const(b), Operand::Reg(c)) if b <= u16::from(u8::MAX) => {
                    if let Some(op_kr) = kr {
                        self.emit(Op::abc(op_kr, dst, b as u8, c));
                        return;
                    }
                }
                _ => {}
            }
        }
        self.emit_rk_aux(Op::ab(OP_ARITH_AUX, dst, arith as u8), lhs, rhs);
    }

    fn emit_cmp(
        &mut self,
        kind: CmpKind,
        expect: bool,
        clear: u8,
        lhs: Operand<u16>,
        rhs: Operand<u16>,
    ) {
        let (cmp_kind, rr, rk) = match kind {
            CmpKind::Eq => (CMP_EQ, OP_EQ_RR, OP_EQ_RK),
            CmpKind::Lt => (CMP_LT, OP_LT_RR, OP_LT_RK),
            CmpKind::Le => (CMP_LE, OP_LE_RR, OP_LE_RK),
        };
        match (lhs, rhs) {
            (Operand::Reg(b), Operand::Reg(c)) => {
                self.emit(Op::abc(rr, cmp_flags(expect, clear), b, c));
            }
            (Operand::Reg(b), Operand::Const(c)) if c <= u16::from(u8::MAX) => {
                self.emit(Op::abc(rk, cmp_flags(expect, clear), b, c as u8));
            }
            (Operand::Const(b), Operand::Reg(c)) if b <= u16::from(u8::MAX) => {
                if cmp_kind == CMP_EQ {
                    let swapped = (clear >> 1) & 1;
                    self.emit(Op::abc(OP_EQ_RK, cmp_flags(expect, swapped), c, b as u8));
                } else {
                    let opcode = if cmp_kind == CMP_LT {
                        OP_LT_KR
                    } else {
                        OP_LE_KR
                    };
                    self.emit(Op::abc(opcode, cmp_flags(expect, clear), b as u8, c));
                }
            }
            _ => self.emit_rk_aux(
                Op::ab(OP_CMP_AUX, cmp_flags(expect, clear), cmp_kind),
                lhs,
                rhs,
            ),
        }
    }

    fn emit_new_table(&mut self, reg: u8, array: usize, hash: usize) {
        let a16 = array.min(u16::MAX as usize) as u16;
        let h16 = hash.min(u16::MAX as usize) as u16;
        if let (Ok(a8), Ok(h8)) = (u8::try_from(a16), u8::try_from(h16)) {
            self.emit(Op::abc(OP_NEWTABLE, reg, a8, h8));
        } else {
            self.emit_aux(
                Op::a_only(OP_NEWTABLE_LONG, reg),
                u32::from(a16) | (u32::from(h16) << 16),
            );
        }
    }
}

struct BytecodeBackend<'h> {
    heap: &'h mut Heap,
    chunk: Arc<str>,
    source: LocalHandle,
    fns: Vec<FnCode>,
    charged_protos: usize,
    fuel_analyzer: FuelAnalyzer,
}

impl BytecodeBackend<'_> {
    #[inline(always)]
    fn cur(&mut self) -> &mut FnCode {
        self.fns.last_mut().expect("active function")
    }
}

impl WorkSink for BytecodeBackend<'_> {
    #[inline(always)]
    fn visit(&mut self, work: Work, units: usize) {
        work::visit(work, units);
    }
}

impl Backend for BytecodeBackend<'_> {
    type CompiledFn = Arc<Proto>;
    type Const = u32;
    type RkConst = u16;
    type LocalMeta = usize;
    type Jump = usize;
    type Label = usize;
    type Template = u32;

    const EMITS_FUEL: bool = true;

    #[inline(always)]
    fn spend_fuel(&mut self, amount: u64) -> Compile<()> {
        self.heap.fuel.spend(amount).map_err(ParseError::Limit)
    }

    #[inline(always)]
    fn begin_function(&mut self, line: u32) {
        self.fns.push(FnCode {
            line,
            ..FnCode::default()
        });
    }

    fn finish_function(
        &mut self,
        upvalues: BTreeMap<Name, (u8, bool)>,
        registers: u32,
        params: u8,
        vararg: bool,
        (line, end_line): (u32, u32),
    ) -> Compile<Arc<Proto>> {
        let f = self.fns.pop().expect("active function");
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
                .collect(),
            templates: f.templates.into_boxed_slice(),
            protos: f.protos,
            captures: f.captures.into_boxed_slice(),
            locals: f.infos.into_boxed_slice(),
            upvalue_names: upvalue_names(upvalues).into_boxed_slice(),
            params,
            vararg,
            registers: registers as u8,
            pool_id: AtomicU32::new(u32::MAX),
            #[cfg(feature = "profile")]
            profile_id: AtomicU32::new(u32::MAX),
            chunk: self.chunk.clone(),
            source: self.source,
            line,
            end_line,
            visited: AtomicU64::new(0),
        };
        let bytes = proto.bytes();
        self.heap.charge(bytes).map_err(from_limit)?;
        self.charged_protos = self.charged_protos.saturating_add(bytes);
        Ok(Arc::new(proto))
    }

    #[inline(always)]
    fn set_line(&mut self, line: u32) {
        self.cur().line = line;
    }

    #[inline(always)]
    fn pc(&self) -> usize {
        self.fns.last().expect("active function").code.len()
    }

    #[inline(always)]
    fn fuel_analyzer(&mut self) -> Option<&mut FuelAnalyzer> {
        Some(&mut self.fuel_analyzer)
    }

    fn declare_local(&mut self, name: &Name, register: u8, captured: bool) -> usize {
        let f = self.cur();
        let info = f.infos.len();
        f.infos.push(LocalInfo {
            name: name.clone(),
            register,
            start: f.code.len(),
            end: usize::MAX,
        });
        if captured {
            f.emit(Op::a_only(OP_NEWCELL, register));
        }
        info
    }

    #[inline(always)]
    fn end_local(&mut self, meta: usize, at: usize) {
        let info = &mut self.cur().infos[meta];
        info.end = info.end.min(at);
    }

    #[inline(always)]
    fn record_capture(&mut self, function: usize, source: CaptureSource) {
        self.fns[function].captures.push(match source {
            CaptureSource::Local(r, true) => Capture::CellReg(r),
            CaptureSource::Local(r, false) => Capture::ValueReg(r),
            CaptureSource::Upvalue(i, true) => Capture::CellUpval(i),
            CaptureSource::Upvalue(i, false) => Capture::ValueUpval(i),
        });
    }

    fn constant(&mut self, value: ConstValue<'_>) -> Compile<u32> {
        let slot = match value {
            ConstValue::Nil => SlotVal::NIL,
            ConstValue::Bool(true) => SlotVal::TRUE,
            ConstValue::Bool(false) => SlotVal::FALSE,
            ConstValue::Number(n) => SlotVal::canonical_number(n),
            ConstValue::String(s) => SlotVal::string(self.heap.intern(s).map_err(from_limit)?),
        };
        self.cur().constant(slot)
    }

    #[inline(always)]
    fn const_to_rk(&mut self, k: u32) -> Option<u16> {
        (k <= Rk::MAX_CONSTANT).then_some(k as u16)
    }

    #[inline(always)]
    fn emit(&mut self, inst: Inst<u32, u16>) {
        let f = self.cur();
        match inst {
            Inst::Fuel(cost) if cost <= 0x00ff_ffff => {
                f.emit(Op::fuel(cost));
            }
            Inst::Fuel(cost) => {
                f.emit_aux(Op::a_only(OP_FUEL_LONG, 0), cost);
            }
            Inst::Move(a, b) => {
                f.emit(Op::ab(OP_MOVE, a, b));
            }
            Inst::LoadNil(a, n) => {
                f.emit(Op::ab(OP_LOADNIL, a, n));
            }
            Inst::LoadBool(a, v, skip) => {
                f.emit(Op::abc(OP_LOADBOOL, a, u8::from(v), u8::from(skip)));
            }
            Inst::LoadK(a, k) => f.emit_ad_or_long(OP_LOADK, OP_LOADK_LONG, a, k),
            Inst::SetCell(a, b) => {
                f.emit(Op::ab(OP_SETCELL, a, b));
            }
            Inst::LoadVar(dst, var) => f.emit_load_var(dst, var),
            Inst::StoreVar(var, src) => f.emit_store_var(var, src),
            Inst::GetTable(dst, t, k) => f.emit_get_table(dst, t, k),
            Inst::SetTable(t, k, v) => f.emit_set_table(t, k, v),
            Inst::SelfMethodAux(a, obj, key) => {
                f.emit_aux(Op::ab(OP_SELFMETHOD_AUX, a, obj), u32::from(to_rk(key).0));
            }
            Inst::Unary(op, a, b) => {
                let code = match op {
                    UnOp::Neg => OP_NEG,
                    UnOp::Not => OP_NOT,
                    UnOp::Len => OP_LEN,
                };
                f.emit(Op::ab(code, a, b));
            }
            Inst::Arith(op, a, b, c) => f.emit_arith(op, a, b, c),
            Inst::Concat(a, b, c) => {
                f.emit(Op::abc(OP_CONCAT, a, b, c));
            }
            Inst::Cmp(k, exp, clr, b, c) => f.emit_cmp(k, exp, clr, b, c),
            Inst::Test(a, exp, clr) => {
                f.emit(Op::ab(OP_TEST, a, test_flags(exp, clr)));
            }
            Inst::Call(a, args, want) => {
                f.emit(Op::abc(OP_CALL, a, args, want.encode()));
            }
            Inst::TailCall(a, args) => {
                f.emit(Op::ab(OP_TAILCALL, a, args));
            }
            Inst::Return(a, n) => {
                f.emit(Op::ab(OP_RETURN, a, n));
            }
            Inst::VarArg(a, want) => {
                f.emit(Op::ab(OP_VARARG, a, want.encode()));
            }
            Inst::ForEachCall(a, n) => {
                f.emit(Op::ab(OP_FOREACH_CALL, a, n));
            }
            Inst::NewTable(reg, array, hash) => f.emit_new_table(reg, array, hash),
            Inst::SetList(table, count, start) => {
                f.emit_u8_or_aux(OP_SETLIST, OP_SETLIST_LONG, table, count, start);
            }
        }
    }

    #[inline(always)]
    fn emit_jump(&mut self) -> usize {
        self.cur().emit(Op::jump(0))
    }

    #[inline(always)]
    fn patch(&mut self, from: usize, to: usize) -> Compile<()> {
        self.cur().patch(from, to)
    }

    #[inline(always)]
    fn emit_for_prep(&mut self, base: u8) -> usize {
        self.cur().emit_aux(Op::a_only(OP_FORPREP, base), 0)
    }

    fn emit_loop_back(&mut self, kind: LoopBack, a: u8, target: usize) -> Compile<()> {
        let (op_short, op_long) = match kind {
            LoopBack::For => (OP_FORLOOP, OP_FORLOOP_LONG),
            LoopBack::For1 => (OP_FORLOOP1, OP_FORLOOP1_LONG),
            LoopBack::ForEach => (OP_FOREACH_LOOP, OP_FOREACH_LOOP_LONG),
        };
        let f = self.cur();
        let here = f.code.len();
        if let Ok(d) = u16::try_from((here + 1) - target) {
            f.emit(Op::ad(op_short, a, d));
        } else {
            let Some(offset) = FnCode::loop_back_offset(here, target) else {
                return Err(ParseError::Syntax(SyntaxError {
                    line: f.line,
                    message: "control structure too long".into(),
                }));
            };
            f.emit_aux(Op::a_only(op_long, a), offset as u32);
        }
        Ok(())
    }

    fn emit_get_upval_field(&mut self, dst: u8, upvalue: u8, field: &[u8]) -> Compile<bool> {
        let k = self.constant(ConstValue::String(field))?;
        Ok(self.cur().try_emit_field_site(
            OP_GETUPVAL_FIELD,
            OP_GETUPVAL_FIELD_LONG,
            dst,
            upvalue,
            k,
        ))
    }

    #[inline(always)]
    fn emit_self_field(&mut self, dst: u8, object: u8, k: u32) -> bool {
        self.cur()
            .try_emit_field_site(OP_SELFFIELD, OP_SELFFIELD_LONG, dst, object, k)
    }

    fn register_table_template(&mut self, raw_keys: &[&[u8]]) -> Compile<u32> {
        let mut keys = Vec::with_capacity(raw_keys.len());
        for &bytes in raw_keys {
            let ks = self.heap.intern(bytes).map_err(from_limit)?;
            let _ = self.cur().constant(SlotVal::string(ks))?;
            keys.push(ks);
        }
        let f = self.cur();
        let template = f.templates.len() as u32;
        f.templates.push(TableTemplate {
            keys: keys.into_boxed_slice(),
        });
        Ok(template)
    }

    #[inline(always)]
    fn emit_dup_table(&mut self, reg: u8, template: u32) {
        self.cur()
            .emit_ad_or_long(OP_DUPTABLE, OP_DUPTABLE_LONG, reg, template);
    }

    #[inline(always)]
    fn emit_closure(&mut self, reg: u8, compiled: Arc<Proto>) {
        let f = self.cur();
        let index = f.protos.len() as u32;
        f.protos.push(compiled);
        f.emit_ad_or_long(OP_CLOSURE, OP_CLOSURE_LONG, reg, index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_beyond_u16_do_not_reserve_inline_caches() {
        let mut heap = Heap::new(1 << 24, [17, 19], 1);
        let source = heap.intern(b"test").unwrap();
        let mut backend = BytecodeBackend {
            heap: &mut heap,
            chunk: "test".into(),
            source,
            fns: vec![FnCode {
                line: 1,
                ..FnCode::default()
            }],
            charged_protos: 0,
            fuel_analyzer: FuelAnalyzer::new(),
        };
        let last_cached = u32::from(u16::MAX);
        let long = last_cached + 1;
        backend.cur().constants.resize(long as usize, SlotVal::ZERO);
        backend.cur().constants[last_cached as usize] = SlotVal::string(source);
        backend
            .cur()
            .emit_global(OP_GETGLOBAL, OP_GETGLOBAL_LONG, 0, last_cached);
        backend
            .cur()
            .emit_global(OP_GETGLOBAL, OP_GETGLOBAL_LONG, 0, long);
        backend
            .cur()
            .emit_global(OP_SETGLOBAL, OP_SETGLOBAL_LONG, 0, long);
        let k = backend.constant(ConstValue::String(b"method")).unwrap();
        assert!(!backend.emit_self_field(0, 0, k));
        assert_eq!(backend.cur().sites.len(), 1);
    }

    #[test]
    fn jump_and_forprep_offset_overflow_returns_syntax_error_instead_of_panicking() {
        let mut f = FnCode {
            line: 1,
            ..FnCode::default()
        };

        // OP_JUMP: exact 24-bit signed maximum succeeds; one past it returns syntax error and leaves code unchanged.
        let j = f.emit(Op::jump(0));
        assert!(f.patch(j, j + (1 << 23)).is_ok());
        assert_eq!(f.code[j].sbx24(), (1 << 23) - 1);
        let err = f
            .patch(j, j + 1 + (1 << 23))
            .expect_err("24-bit positive jump overflow must fail cleanly");
        assert!(
            matches!(
                &err,
                ParseError::Syntax(msg) if msg.message.contains("control structure too long")
            ),
            "unexpected error: {err:?}"
        );
        assert_eq!(f.code[j].sbx24(), (1 << 23) - 1);

        // OP_FORPREP: exact 32-bit signed maximum succeeds; one past it returns syntax error.
        let prep = f.emit_aux(Op::a_only(OP_FORPREP, 0), 0);
        assert!(f.patch(prep, prep + 2 + i32::MAX as usize).is_ok());
        assert_eq!(f.code[prep + 1].0 as i32, i32::MAX);
        let err = f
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
        f.code.resize(underflow_from + 1, Op::jump(0));
        assert!(f.patch(min_from, 0).is_ok());
        assert_eq!(f.code[min_from].sbx24(), -(1 << 23));
        let err = f
            .patch(underflow_from, 0)
            .expect_err("24-bit negative jump overflow must fail cleanly");
        assert!(
            matches!(
                &err,
                ParseError::Syntax(msg) if msg.message.contains("control structure too long")
            ),
            "unexpected error: {err:?}"
        );
        assert_eq!(f.code[underflow_from].sbx24(), 0);

        // Long loop-back offset: i32::MIN succeeds; one further back is rejected instead of wrapping.
        assert_eq!(
            FnCode::loop_back_offset((i32::MAX as usize) - 1, 0),
            Some(i32::MIN)
        );
        assert_eq!(FnCode::loop_back_offset(i32::MAX as usize, 0), None);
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

    fn run_metered_load(
        src: &str,
        limits: crate::Limits,
        keys: crate::Keys,
    ) -> (Result<Vec<crate::Value>, crate::Error>, u64) {
        let mut lua = crate::Lua::new(limits, keys).expect("lua");
        let driver = format!("local s = [====[\n{src}]====] return load(s)");
        let res = lua.exec("load_fuel", driver.as_bytes());
        (res, lua.tick_fuel_left())
    }

    fn load_driver_overhead(limits: crate::Limits, keys: crate::Keys) -> u64 {
        let mut empty_fuel = luagee_core::Fuel {
            left: limits.fuel_per_call,
            limit: crate::Limit::FuelPerCall,
        };
        luagee_syntax::parse_and_check(b"", &limits, &mut empty_fuel).expect("empty parses");
        let empty_check = limits.fuel_per_call - empty_fuel.left;
        let (empty_res, empty_left) = run_metered_load("", limits, keys);
        assert!(matches!(
            empty_res.expect("empty load succeeds").as_slice(),
            [crate::Value::Function(_)]
        ));
        (limits.fuel_per_tick - empty_left)
            .checked_sub(luagee_core::fuel::base_load_source(0) + empty_check)
            .expect("driver overhead")
    }

    fn assert_compile_fuel_parity(src: &str, limits: crate::Limits, keys: crate::Keys) {
        let driver_overhead = load_driver_overhead(limits, keys);
        let mut fuel = luagee_core::Fuel {
            left: limits.fuel_per_call,
            limit: crate::Limit::FuelPerCall,
        };
        luagee_syntax::parse_and_check(src.as_bytes(), &limits, &mut fuel)
            .expect("parse_and_check succeeds");
        let check_fuel = limits.fuel_per_call - fuel.left;
        let expected_load_fuel =
            driver_overhead + luagee_core::fuel::base_load_source(src.len()) + check_fuel;

        let (res, tick_left) = run_metered_load(src, limits, keys);
        assert!(matches!(
            res.expect("metered load succeeds").as_slice(),
            [crate::Value::Function(_)]
        ));
        let actual_load_fuel = limits.fuel_per_tick - tick_left;
        assert_eq!(
            actual_load_fuel, expected_load_fuel,
            "metered load(s) fuel diverged from parse_and_check"
        );

        let mut exact_check = luagee_core::Fuel {
            left: check_fuel,
            limit: crate::Limit::FuelPerCall,
        };
        luagee_syntax::parse_and_check(src.as_bytes(), &limits, &mut exact_check)
            .expect("parse_and_check must succeed at exact fuel");
        assert_eq!(exact_check.left, 0);

        let mut tight_check = luagee_core::Fuel {
            left: check_fuel - 1,
            limit: crate::Limit::FuelPerCall,
        };
        assert_eq!(
            luagee_syntax::parse_and_check(src.as_bytes(), &limits, &mut tight_check).err(),
            Some(luagee_syntax::CheckError::Limit(crate::Limit::FuelPerCall))
        );

        let exact_limits = limits
            .with_fuel_per_call(expected_load_fuel)
            .with_fuel_per_tick(expected_load_fuel);
        let (exact_res, exact_left) = run_metered_load(src, exact_limits, keys);
        assert!(matches!(
            exact_res
                .expect("metered load must succeed at exact fuel")
                .as_slice(),
            [crate::Value::Function(_)]
        ));
        assert_eq!(exact_left, 0);

        let tight_limits = limits
            .with_fuel_per_call(expected_load_fuel - 1)
            .with_fuel_per_tick(expected_load_fuel);
        let (tight_res, _) = run_metered_load(src, tight_limits, keys);
        assert_eq!(
            tight_res.err(),
            Some(crate::Error::Limit(crate::Limit::FuelPerCall))
        );
    }

    #[test]
    fn compile_fuel_matches_parse_and_check_exactly_across_captures_and_gotos() {
        let keys = crate::Keys {
            hash: [7, 11],
            random: 13,
        };
        let budget = 1u64 << 40;
        let limits = crate::Limits::DEFAULT
            .with_fuel_per_call(budget)
            .with_fuel_per_tick(budget)
            .with_memory(16 << 20);

        let cap_names: Vec<String> = (1..=15).map(|i| format!("u{i}")).collect();
        let cap_uses: Vec<String> = (1..=15).map(|i| format!("_ = u{i}")).collect();
        let nested_captures = format!(
            "local {} = 1\n{}{}\n{}",
            cap_names.join(","),
            "local function f() ".repeat(25),
            cap_uses.join("; "),
            "end ".repeat(25)
        );
        let nested_gotos = format!(
            "{}{}{} ::done:: return 1",
            "do ".repeat(35),
            "goto done; ".repeat(60),
            "end ".repeat(35)
        );
        let mixed = concat!(
            "local t = { a = 1, b = 2, c = 3 }\n",
            "local function rec(n)\n",
            "  if n <= 0 then return t.a elseif n == 1 then return t.b else return rec(n - 1) end\n",
            "end\n",
            "local s = 0\n",
            "for i = 1, 5 do s = s + i end\n",
            "repeat s = s - 1 until s <= 0\n",
            "return rec(3), (t.a and t.b or t.c)\n",
        )
        .to_owned();

        for src in [nested_captures, nested_gotos, mixed] {
            assert_compile_fuel_parity(&src, limits, keys);
        }
    }

    #[test]
    fn const_pool_retry_restores_fuel_and_matches_metered_load_exactly() {
        let keys = crate::Keys {
            hash: [19, 23],
            random: 29,
        };
        let make_retry_src = |stmt: &str, count: usize| {
            let mut src = String::with_capacity(count * stmt.len() + 256);
            src.push_str(concat!(
                "local x, y = 1, 2\n",
                "local function f1() return x end\n",
                "do do do goto g1 end end end\n",
                "::g1::\n",
            ));
            for _ in 0..count {
                src.push_str(stmt);
            }
            src.push_str(concat!(
                "local function f2() return y end\n",
                "do do do goto g2 end end end\n",
                "::g2::\n",
                "return f1() + f2()\n",
            ));
            src
        };

        // 13,100 `b.c""` calls record 5 constant refs each (65,500 > 65,280), triggering the
        // exact ConstPool retry inside unmodified Limits::DEFAULT (including fuel_per_call = 500,000).
        let default_retry = make_retry_src("b.c\"\"\n", 13_100);
        assert_compile_fuel_parity(&default_retry, crate::Limits::DEFAULT, keys);

        // 21,800 `a = b` statements record 3 constant refs each (65,400 > 65,280), triggering the
        // exact ConstPool retry within default module_size/memory/fuel_per_tick.
        let assign_retry = make_retry_src("a = b\n", 21_800);
        let assign_limits =
            crate::Limits::DEFAULT.with_fuel_per_call(crate::Limits::DEFAULT.fuel_per_tick);
        assert_compile_fuel_parity(&assign_retry, assign_limits, keys);
    }

    #[test]
    fn limit_frontier_matches_tightened_interpreter_and_checker_errors() {
        let keys = crate::Keys {
            hash: [3, 5],
            random: 7,
        };
        let src = concat!(
            "local a, b, c, d = 1, 2, 3, 4\n",
            "local s1 = '0123456789abcdef0123'\n",
            "local s2 = [[\n",
            "0123456789abcdef0123456789abcdef\n",
            "]]\n",
            "local function f()\n",
            "  local x = ((((((a + b) + c) + d))))\n",
            "  return x, s1, s2\n",
            "end\n",
            "return f()\n",
        );
        let generous = crate::Limits::DEFAULT;
        let mut fuel = luagee_core::Fuel {
            left: u64::MAX,
            limit: crate::Limit::FuelPerCall,
        };
        let parsed = luagee_syntax::parse_and_check(src.as_bytes(), &generous, &mut fuel)
            .expect("generous parse_and_check succeeds");
        assert!(
            !parsed.limit_events.is_empty(),
            "expected non-empty limit frontier"
        );

        for event in parsed.limit_events {
            let tighter = match event {
                luagee_syntax::LimitEvent::StringLen { len, .. } if len > 16 => {
                    generous.with_string_length(len - 1)
                }
                luagee_syntax::LimitEvent::SyntaxDepth { depth, .. } if depth > 1 => {
                    generous.with_syntax_depth(depth - 1)
                }
                luagee_syntax::LimitEvent::Upvalues { count, .. } if count > 1 => {
                    generous.with_function_upvalues(count - 1)
                }
                _ => continue,
            };
            let mut lua = crate::Lua::new(tighter, keys).expect("lua");
            let err =
                check_lockstep(src, tighter, &mut lua).expect_err("tightened limit must reject");
            match event {
                luagee_syntax::LimitEvent::StringLen { .. } => {
                    assert!(err.contains("string too long"), "unexpected: {err}");
                }
                luagee_syntax::LimitEvent::SyntaxDepth { .. } => {
                    assert!(err.contains("syntax levels"), "unexpected: {err}");
                }
                luagee_syntax::LimitEvent::Upvalues { defined, .. } => {
                    assert!(
                        err.contains(&format!("function at line {defined} has more than")),
                        "unexpected: {err}"
                    );
                }
            }
        }
    }

    #[test]
    fn site_exhaustion_and_large_constant_pool_match_between_checker_and_compiler() {
        let keys = crate::Keys {
            hash: [13, 17],
            random: 19,
        };
        let big_limits = crate::Limits::DEFAULT
            .with_memory(128 << 20)
            .with_module_size(8 << 20)
            .with_scripts_size(32 << 20)
            .with_fuel_per_call(1 << 40)
            .with_fuel_per_tick(1 << 40);
        let mut lua = crate::Lua::new(big_limits, keys).expect("lua");

        // 1. Exhaust the 65,536-entry inline-cache site table in a single function, then access an
        // immutable upvalue's field at register 249. Before exhaustion OP_GETUPVAL_FIELD fits in 250
        // registers; once sites are full, falling back to loading the upvalue needs register 251.
        let locals: Vec<String> = (1..=180).map(|i| format!("l{i}")).collect();
        let concats = "'a'..".repeat(68);
        let make_site_src = |sites: usize| {
            let mut s = String::with_capacity(sites * 6 + 1024);
            s.push_str("local t = { x = 'z' }\nlocal function f()\nlocal ");
            s.push_str(&locals.join(","));
            s.push('\n');
            for _ in 0..sites {
                s.push_str("g = 1\n");
            }
            s.push_str("return ");
            s.push_str(&concats);
            s.push_str("t.x\nend\nreturn #f()\n");
            s
        };
        let fits_sites = make_site_src(65_535);
        assert!(check_lockstep(&fits_sites, big_limits, &mut lua).is_ok());
        let over_sites = make_site_src(65_536);
        let err = check_lockstep(&over_sites, big_limits, &mut lua)
            .expect_err("65,536 prior sites must exhaust OP_GETUPVAL_FIELD and overflow 250 regs");
        assert!(err.contains("too complex"), "unexpected error: {err}");

        // 2. Exceed 65,280 distinct constants so constant #65,281 spills out of inline RK into a temp
        // register at the exact 250-register boundary.
        let make_const_src = |distinct: usize| {
            let mut s = String::with_capacity(distinct * 12 + 1024);
            s.push_str("local function f()\nlocal ");
            s.push_str(&locals.join(","));
            s.push('\n');
            for i in 1..=distinct {
                s.push_str(&format!("l1 = {i}\n"));
            }
            // 180 locals + 1 callee + 68 args + 1 arg `l1 + <new const>`: inline RK fits in 250 regs,
            // while spilling `<new const>` past 65,280 needs 251 regs.
            s.push_str("return g(");
            for _ in 0..68 {
                s.push_str("l1,");
            }
            s.push_str(&format!("l1 + {})\nend\nreturn f\n", distinct + 1));
            s
        };
        // 1..=65278 (65,278 constants) + global "g" (index 65,278) leaves index 65,279 = MAX_RK_CONSTANT
        // for `65279`; one more constant pushes `65280` to index 65,280 > MAX_RK_CONSTANT, spilling a temp reg.
        let fits_consts = make_const_src(65_278);
        assert!(check_lockstep(&fits_consts, big_limits, &mut lua).is_ok());
        let spill_consts = make_const_src(65_279);
        let err = check_lockstep(&spill_consts, big_limits, &mut lua)
            .expect_err("constant past 65,280 must spill to a temp register and overflow 250 regs");
        assert!(err.contains("too complex"), "unexpected error: {err}");
    }

    fn assert_lowering_only_depth_failure(
        src: &str,
        expected_line: u32,
        depth_limit: u32,
        keys: crate::Keys,
    ) {
        let tight = crate::Limits::DEFAULT.with_syntax_depth(depth_limit);
        let unlimited = || luagee_core::Fuel {
            left: u64::MAX,
            limit: crate::Limit::FuelPerCall,
        };
        let parsed_only = luagee_syntax::parser::parse(
            src.as_bytes(),
            tight.syntax_depth,
            tight.string_length,
            tight.memory,
            &mut unlimited(),
        )
        .expect("parser::parse must accept source so only lowering rejects it");
        assert!(parsed_only.max_depth <= depth_limit);

        let expected_msg = format!("depth_pin:{expected_line}: chunk has too many syntax levels");
        let check_err = luagee_syntax::parse_and_check(src.as_bytes(), &tight, &mut unlimited())
            .expect_err("parse_and_check must reject via lowering depth limit");
        assert_eq!(
            check_err.format_for_chunk("depth_pin"),
            Some((expected_line, expected_msg.clone()))
        );

        let mut lua = crate::Lua::new(tight, keys).expect("lua");
        let load_err = lua
            .load("depth_pin", src.as_bytes())
            .expect_err("Lua::load must reject via lowering depth limit");
        assert!(
            matches!(
                load_err,
                crate::Error::Syntax { line, ref message, .. }
                    if line == expected_line && *message == expected_msg
            ),
            "unexpected Lua::load error for {src:?}: {load_err:?}"
        );

        let checked = luagee_syntax::parse_and_check(
            src.as_bytes(),
            &crate::Limits::DEFAULT,
            &mut unlimited(),
        )
        .expect("generous parse_and_check succeeds");
        let replayed = checked.limit_events.iter().find_map(|&event| match event {
            luagee_syntax::LimitEvent::SyntaxDepth { depth, line }
                if depth > tight.syntax_depth =>
            {
                Some((
                    line,
                    format!("depth_pin:{line}: chunk has too many syntax levels"),
                ))
            }
            _ => None,
        });
        assert_eq!(
            replayed,
            Some((expected_line, expected_msg)),
            "recorded LimitEvent frontier must reproduce lowering depth failure for {src:?}: {:?}",
            checked.limit_events
        );
    }

    #[test]
    fn lowering_syntax_depth_and_frontier_replay_reject_parser_accepted_sources() {
        let keys = crate::Keys {
            hash: [23, 29],
            random: 31,
        };
        for (src, expected_line, depth_limit) in [
            ("return f.a.a", 1u32, 2u32),
            ("local _ = 1\nreturn f.a.a", 2u32, 2u32),
            ("local _ = 1\nwhile f.a.a do end", 2u32, 2u32),
        ] {
            assert_lowering_only_depth_failure(src, expected_line, depth_limit, keys);
        }
    }

    #[test]
    fn e2e_lowering_semantics_match_checker_and_runtime() {
        let keys = crate::Keys {
            hash: [23, 29],
            random: 31,
        };
        // E2E Lua semantics across multi-assign key clobbering, recursive local functions,
        // DUPTABLE boundaries (16 vs 17 keys, __mode, duplicate keys), numeric/generic for, and gotos.
        let mut lua = crate::Lua::new(crate::Limits::DEFAULT, keys).expect("lua");
        let e2e = br#"
            -- Overwritten local keys in multi-target assignment.
            local t = {}
            local i, j = 1, 2
            t[i], i, t[j], j = 10, 99, 20, 88
            assert(t[1] == 10 and t[2] == 20 and i == 99 and j == 88)

            -- Recursive local function.
            local function fact(n)
                if n <= 1 then return 1 end
                return n * fact(n - 1)
            end
            local rec_res = fact(6)
            assert(rec_res == 720)

            -- DUPTABLE (16 keys) vs NEWTABLE (17 keys, duplicate keys, __mode).
            local r16 = {
                k1=1,k2=2,k3=3,k4=4,k5=5,k6=6,k7=7,k8=8,
                k9=9,k10=10,k11=11,k12=12,k13=13,k14=14,k15=15,k16=16
            }
            local r17 = {
                k1=1,k2=2,k3=3,k4=4,k5=5,k6=6,k7=7,k8=8,
                k9=9,k10=10,k11=11,k12=12,k13=13,k14=14,k15=15,k16=16,k17=17
            }
            local dup = { a = 1, a = 2 }
            local weak = setmetatable({}, { __mode = "v" })
            assert(r16.k16 == 16 and r17.k17 == 17 and dup.a == 2 and type(weak) == "table")

            -- Numeric for (default +1 and explicit step), generic for, goto/label, and varargs.
            local sum = 0
            for k = 1, 10 do sum = sum + k end
            for k = 10, 1, -2 do sum = sum + k end
            for idx, val in ipairs({ 10, 20, 30 }) do
                if idx == 2 then goto skip end
                sum = sum + val
                ::skip::
            end
            local function vsum(...)
                local a, b, c = ...
                return (a or 0) + (b or 0) + (c or 0)
            end
            return rec_res, sum, vsum(3, 4)
        "#;
        let mut fuel = luagee_core::Fuel {
            left: u64::MAX,
            limit: crate::Limit::FuelPerCall,
        };
        luagee_syntax::parse_and_check(e2e, &crate::Limits::DEFAULT, &mut fuel)
            .expect("parse_and_check accepts e2e");
        let vals = lua.exec("e2e_lower", e2e).expect("e2e runs cleanly");
        assert_eq!(
            vals,
            vec![
                crate::Value::Number(720.0),
                crate::Value::Number(125.0),
                crate::Value::Number(7.0),
            ]
        );
    }
}
