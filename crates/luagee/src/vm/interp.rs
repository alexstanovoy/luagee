//! Bytecode dispatch loop, metamethod-aware operations, inline field caches, and register naming for error messages.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::heap::{FastBuiltin, Function, LuaUpvalues, NativeFn, ResumableBuiltin};
use crate::number;
use crate::proto::{
    ArithOp, CMP_EQ, CMP_LT, Capture, OP_ADD_KR, OP_ADD_RK, OP_ADD_RR, OP_ARITH_AUX, OP_CALL,
    OP_CLOSURE, OP_CLOSURE_LONG, OP_CMP_AUX, OP_CONCAT, OP_DIV_KR, OP_DIV_RK, OP_DIV_RR,
    OP_DUPTABLE, OP_DUPTABLE_LONG, OP_EQ_RK, OP_EQ_RR, OP_FOREACH_CALL, OP_FOREACH_LOOP,
    OP_FOREACH_LOOP_LONG, OP_FORLOOP, OP_FORLOOP_LONG, OP_FORLOOP1, OP_FORLOOP1_LONG, OP_FORPREP,
    OP_FUEL, OP_FUEL_LONG, OP_GETCELL, OP_GETFIELD, OP_GETFIELD_LONG, OP_GETGLOBAL,
    OP_GETGLOBAL_LONG, OP_GETTABLE_AUX, OP_GETTABLE_K, OP_GETTABLE_R, OP_GETUPVAL,
    OP_GETUPVAL_FIELD, OP_GETUPVAL_FIELD_LONG, OP_GETUPVAL_VAL, OP_HOT_END, OP_JUMP, OP_LE_KR,
    OP_LE_RK, OP_LE_RR, OP_LEN, OP_LOADBOOL, OP_LOADK, OP_LOADK_LONG, OP_LOADNIL, OP_LT_KR,
    OP_LT_RK, OP_LT_RR, OP_MOD_RK, OP_MOD_RR, OP_MOVE, OP_MUL_KR, OP_MUL_RK, OP_MUL_RR, OP_NEG,
    OP_NEWCELL, OP_NEWTABLE, OP_NEWTABLE_LONG, OP_NOT, OP_RETURN, OP_SELFFIELD, OP_SELFFIELD_LONG,
    OP_SELFMETHOD_AUX, OP_SETCELL, OP_SETFIELD, OP_SETFIELD_LONG, OP_SETGLOBAL, OP_SETGLOBAL_LONG,
    OP_SETLIST, OP_SETLIST_LONG, OP_SETTABLE_AUX, OP_SETTABLE_KR, OP_SETTABLE_RK, OP_SETTABLE_RR,
    OP_SETUPVAL, OP_SUB_KR, OP_SUB_RK, OP_SUB_RR, OP_TAILCALL, OP_TEST, OP_VARARG, Op, Proto, Rk,
    pic_record,
};
use crate::value::{LocalHandle, SlotKind, SlotVal, Value};

use super::cont::{CallStep, ContKind, IndexStep, ReturnStep, SetIndexStep};
use super::{
    CallSite, Exec, Frame, LuaError, PROTO_CACHE_LEN, Pending, RunCache, Traceback,
    VALUES_PER_FUEL, Vm,
};

/// Saves the running frame's position before an instruction's slow path, which may run a metamethod: what that
/// metamethod's `error(message, 2)` and a native's messages report.
macro_rules! save_pc {
    ($vm:ident, $pc:expr) => {
        $vm.frames.last_mut().expect("a running frame").pc = $pc
    };
}

#[inline(always)]
fn proto_cache_slot(proto: &Arc<Proto>) -> usize {
    let addr = Arc::as_ptr(proto) as usize;
    ((addr >> 7) ^ (addr >> 13)) & (PROTO_CACHE_LEN - 1)
}

type HostCache = [Option<Arc<crate::heap::HostFn>>; super::HOST_CACHE_LEN];

struct HotFrame {
    func: LocalHandle,
    base: usize,
    pc: usize,
    fuel: u64,
    proto_slot: usize,
    proto_id: u32,
    frame_env: LocalHandle,
    uv_inline: [SlotVal; 4],
}

#[derive(Clone, Copy)]
struct HotCtx {
    index_name: LocalHandle,
    /// True when no table-read observer is installed to record missing fields.
    quiet: bool,
    mode_name: LocalHandle,
    ipairs_fn: Option<LocalHandle>,
    next_fn: Option<LocalHandle>,
    call_depth: usize,
    conts_len: usize,
    math_mode: crate::MathMode,
    can_fast_builtin: bool,
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_fast_builtin_call(
    fast: FastBuiltin,
    heap: &crate::heap::Heap,
    regs: &mut [SlotVal],
    f_idx: usize,
    argc: usize,
    want: usize,
    fuel: u64,
    math_mode: crate::MathMode,
) -> Option<u64> {
    if f_idx + want > regs.len() || f_idx + 1 + argc > regs.len() {
        return None;
    }
    let (res, spent) = eval_fast_builtin(
        fast,
        heap,
        &regs[f_idx + 1..f_idx + 1 + argc],
        fuel,
        math_mode,
    )?;
    if let (Some(val), true) = (res, want >= 1) {
        regs[f_idx] = val;
        regs[f_idx + 1..].fill(SlotVal::NIL);
    } else {
        regs[f_idx..].fill(SlotVal::NIL);
    }
    Some(spent)
}

#[inline(always)]
fn eval_fast_builtin(
    fast: FastBuiltin,
    heap: &crate::heap::Heap,
    call_args: &[SlotVal],
    fuel: u64,
    math_mode: crate::MathMode,
) -> Option<(Option<SlotVal>, u64)> {
    match fast {
        FastBuiltin::BitToBit => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::number(f64::from(number::to_bit(x)))), 0))
        }
        FastBuiltin::BitBnot => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::number(f64::from(!number::to_bit(x)))), 0))
        }
        FastBuiltin::BitBswap => {
            let x = call_args.first()?.as_number()?;
            Some((
                Some(SlotVal::number(f64::from(number::to_bit(x).swap_bytes()))),
                0,
            ))
        }
        FastBuiltin::BitBand | FastBuiltin::BitBor | FastBuiltin::BitBxor => {
            let first = call_args.first()?.as_number()?;
            let total_fuel = luagee_core::fuel::arg_loop(call_args.len());
            if fuel < total_fuel {
                return None;
            }
            let mut acc = number::to_bit(first);
            match fast {
                FastBuiltin::BitBand => {
                    for &arg in &call_args[1..] {
                        let y = arg.as_number()?;
                        acc &= number::to_bit(y);
                    }
                }
                FastBuiltin::BitBor => {
                    for &arg in &call_args[1..] {
                        let y = arg.as_number()?;
                        acc |= number::to_bit(y);
                    }
                }
                _ => {
                    for &arg in &call_args[1..] {
                        let y = arg.as_number()?;
                        acc ^= number::to_bit(y);
                    }
                }
            }
            Some((Some(SlotVal::number(f64::from(acc))), total_fuel))
        }
        FastBuiltin::BitLshift
        | FastBuiltin::BitRshift
        | FastBuiltin::BitArshift
        | FastBuiltin::BitRol
        | FastBuiltin::BitRor => {
            if call_args.len() < 2 {
                return None;
            }
            let (Some(x), Some(n)) = (call_args[0].as_number(), call_args[1].as_number()) else {
                return None;
            };
            let x = number::to_bit(x);
            let n = number::to_bit(n);
            let res = match fast {
                FastBuiltin::BitLshift => luagee_core::bit::lshift(x, n),
                FastBuiltin::BitRshift => luagee_core::bit::rshift(x, n),
                FastBuiltin::BitArshift => luagee_core::bit::arshift(x, n),
                FastBuiltin::BitRol => luagee_core::bit::rol(x, n),
                _ => luagee_core::bit::ror(x, n),
            };
            Some((Some(SlotVal::number(f64::from(res))), 0))
        }
        FastBuiltin::StringByte => {
            let s = call_args.first()?.as_string()?;
            if call_args.len() >= 3 && !call_args[2].is_nil() {
                return None;
            }
            let idx = match call_args.get(1) {
                None => 1i64,
                Some(&v) if v.is_nil() => 1i64,
                Some(&v) => i64::from(number::to_int32_indefinite(v.as_number()?)),
            };
            let bytes = heap.string(s);
            let Some(pos) = luagee_core::string::byte_at(bytes.len(), idx) else {
                return Some((None, 0));
            };
            let cost = luagee_core::fuel::string_byte(1);
            if fuel < cost {
                None
            } else {
                Some((Some(SlotVal::number(f64::from(bytes[pos]))), cost))
            }
        }
        FastBuiltin::StringLen => {
            let s = call_args.first()?.as_string()?;
            Some((Some(SlotVal::number(heap.string(s).len() as f64)), 0))
        }
        FastBuiltin::MathAbs => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::canonical_number(number::math::abs(x))), 0))
        }
        FastBuiltin::MathFloor => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::canonical_number(number::math::floor(x))), 0))
        }
        FastBuiltin::MathCeil => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::canonical_number(number::math::ceil(x))), 0))
        }
        FastBuiltin::MathSqrt => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::canonical_number(number::math::sqrt(x))), 0))
        }
        FastBuiltin::MathRad => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::canonical_number(number::math::rad(x))), 0))
        }
        FastBuiltin::MathDeg => {
            let x = call_args.first()?.as_number()?;
            Some((Some(SlotVal::canonical_number(number::math::deg(x))), 0))
        }
        FastBuiltin::MathSin => {
            let x = call_args.first()?.as_number()?;
            let res = if math_mode == crate::MathMode::Deterministic {
                SlotVal::number(number::det::sin(x))
            } else {
                SlotVal::canonical_number(number::math::sin(x))
            };
            Some((Some(res), 0))
        }
        FastBuiltin::MathCos => {
            let x = call_args.first()?.as_number()?;
            let res = if math_mode == crate::MathMode::Deterministic {
                SlotVal::number(number::det::cos(x))
            } else {
                SlotVal::canonical_number(number::math::cos(x))
            };
            Some((Some(res), 0))
        }
        FastBuiltin::MathMin | FastBuiltin::MathMax => {
            let mut best = call_args.first()?.as_number()?;
            let total_fuel = luagee_core::fuel::arg_loop(call_args.len());
            if fuel < total_fuel {
                return None;
            }
            if fast == FastBuiltin::MathMin {
                for &arg in &call_args[1..] {
                    let x = arg.as_number()?;
                    if x < best {
                        best = x;
                    }
                }
            } else {
                for &arg in &call_args[1..] {
                    let x = arg.as_number()?;
                    if x > best {
                        best = x;
                    }
                }
            }
            Some((Some(SlotVal::number(best)), total_fuel))
        }
    }
}

#[inline(always)]
fn hot_fill_stack(stack: &mut Vec<SlotVal>, nil_from: usize, target_len: usize) {
    let cur_len = stack.len();
    if target_len <= cur_len {
        if nil_from < target_len {
            stack[nil_from..target_len].fill(SlotVal::NIL);
        }
        stack.truncate(target_len);
    } else {
        if nil_from < cur_len {
            stack[nil_from..cur_len].fill(SlotVal::NIL);
        }
        while stack.len() < target_len {
            stack.push(SlotVal::NIL);
        }
    }
}

#[inline(always)]
fn pic_get_entry_poly(tbl: &crate::table::Table, ks: LocalHandle, packed: u64) -> Option<SlotVal> {
    let mut rest = packed >> 16;
    for _ in 0..3 {
        let s = (rest & 0xffff) as usize;
        if s == 0xffff {
            break;
        }
        if let Some(entry) = tbl.entries_get(s) {
            if entry.key.eq_handle(ks) && !entry.value.is_nil() {
                return Some(entry.value);
            }
        }
        rest >>= 16;
    }
    None
}

#[inline(always)]
fn pic_get_entry(tbl: &crate::table::Table, ks: LocalHandle, packed: u64) -> Option<SlotVal> {
    let s0 = (packed & 0xffff) as usize;
    if let Some(entry) = tbl.entries_get(s0) {
        if entry.key.eq_handle(ks) && !entry.value.is_nil() {
            return Some(entry.value);
        }
    }
    if (packed >> 16) as u16 != u16::MAX {
        return pic_get_entry_poly(tbl, ks, packed);
    }
    None
}

#[inline(always)]
fn pic_set_entry(
    tbl: &mut crate::table::Table,
    ks: LocalHandle,
    packed: u64,
    value: SlotVal,
    allow_nil: bool,
) -> bool {
    let s0 = (packed & 0xffff) as usize;
    if let Some(entry) = tbl.entries_get_mut(s0) {
        if entry.key.eq_handle(ks) && (!entry.value.is_nil() || allow_nil) {
            let was_nil = entry.value.is_nil();
            entry.value = value;
            if was_nil {
                tbl.clear_tmcache();
            }
            return true;
        }
    }
    let mut rest = packed >> 16;
    if (rest as u16) != u16::MAX {
        for _ in 0..3 {
            let s = (rest & 0xffff) as usize;
            if s == 0xffff {
                break;
            }
            if let Some(entry) = tbl.entries_get_mut(s) {
                if entry.key.eq_handle(ks) && (!entry.value.is_nil() || allow_nil) {
                    let was_nil = entry.value.is_nil();
                    entry.value = value;
                    if was_nil {
                        tbl.clear_tmcache();
                    }
                    return true;
                }
            }
            rest >>= 16;
        }
    }
    false
}

#[inline(always)]
fn hot_field_lookup<const FLAT: bool>(
    heap: &crate::heap::Heap,
    object: SlotVal,
    ks: LocalHandle,
    packed: u64,
    index_name: LocalHandle,
    fuel: &mut u64,
) -> Option<SlotVal> {
    let s0 = (packed & 0xffff) as usize;
    if let Some(t) = object.as_table() {
        let tbl = heap.tables.get_mode::<FLAT>(t);
        if let Some(entry) = tbl.entries_get(s0) {
            if entry.key.eq_handle(ks) && !entry.value.is_nil() {
                return Some(entry.value);
            }
        }
        let poly = (packed >> 16) as u16 != u16::MAX;
        if poly {
            if let Some(val) = pic_get_entry_poly(tbl, ks, packed) {
                return Some(val);
            }
        }
        let mt = tbl.metatable?;
        if *fuel < 1 {
            return None;
        }
        let k_hash = heap.strings.get_mode::<FLAT>(ks).hash;
        if !tbl.lacks_string_fast(ks, k_hash) {
            return None;
        }
        let methods = heap
            .tables
            .get_mode::<FLAT>(mt)
            .get_index_table_fast(index_name)?;
        let mtbl = heap.tables.get_mode::<FLAT>(methods);
        if let Some(entry) = mtbl.entries_get(s0) {
            if entry.key.eq_handle(ks) && !entry.value.is_nil() {
                *fuel -= 1;
                return Some(entry.value);
            }
        }
        if poly {
            if let Some(val) = pic_get_entry_poly(mtbl, ks, packed) {
                *fuel -= 1;
                return Some(val);
            }
        }
        let mt2 = mtbl.metatable?;
        if *fuel < 2 || !mtbl.lacks_string_fast(ks, k_hash) {
            return None;
        }
        let base = heap
            .tables
            .get_mode::<FLAT>(mt2)
            .get_index_table_fast(index_name)?;
        if let Some(val) = pic_get_entry(heap.tables.get_mode::<FLAT>(base), ks, packed) {
            *fuel -= 2;
            return Some(val);
        }
        None
    } else if let Some(u) = object.as_userdata()
        && *fuel >= 1
    {
        let mt = heap.userdata.get_mode::<FLAT>(u).metatable?;
        let methods = heap
            .tables
            .get_mode::<FLAT>(mt)
            .get_index_table_fast(index_name)?;
        if let Some(val) = pic_get_entry(heap.tables.get_mode::<FLAT>(methods), ks, packed) {
            *fuel -= 1;
            return Some(val);
        }
        None
    } else {
        None
    }
}

/// How many `__index` tables the hot loop follows before leaving a read to the general path.
const HOT_HOPS: u64 = 16;

/// Out-of-line companion to [`hot_field_lookup`]: resolves longer `__index` table chains and missing fields
/// returning `nil` without disturbing register allocation in `run_hot_loop`.
#[cold]
#[inline(never)]
fn hot_field_chain(
    heap: &crate::heap::Heap,
    object: SlotVal,
    ks: LocalHandle,
    index_name: LocalHandle,
    fuel: &mut u64,
) -> Option<SlotVal> {
    let mut table = object.as_table()?;
    let hash = heap.strings.get(ks).hash;
    for hops in 0..HOT_HOPS {
        let tbl = heap.tables.get(table);
        let (value, _) = tbl.get_string_with_slot(SlotVal::string(ks), hash);
        let handler = match tbl.metatable {
            Some(mt) if value.is_nil() => {
                let index_hash = || heap.strings.get(index_name).hash;
                let meta = heap.tables.get(mt);
                meta.get_metamethod(crate::table::TM_INDEX, index_name, index_hash)
            }
            _ => SlotVal::NIL,
        };
        if handler.is_nil() {
            // Hits reachable by the inline cache take the general path once to warm the PIC.
            if !value.is_nil() && hops < 3 {
                return None;
            }
            *fuel = fuel.checked_sub(hops)?;
            return Some(value);
        }
        table = handler.as_table()?;
    }
    None
}

/// Read-only-in-Lua bindings can be cached until a host upvalue write changes the VM epoch.
#[inline(always)]
fn fill_uv_inline(
    dst: &mut [SlotVal; 4],
    uv: &LuaUpvalues,
    proto: &Proto,
    heap: &crate::heap::Heap,
) {
    for ((slot, &value), capture) in dst.iter_mut().zip(uv.as_slice()).zip(&proto.captures) {
        *slot = match capture {
            Capture::ValueReg(_) | Capture::ValueUpval(_) => captured_value(heap, value),
            Capture::CellReg(_) | Capture::CellUpval(_) => value,
        };
    }
}

#[inline(always)]
fn fill_uv_inline_mode<const FLAT: bool>(
    dst: &mut [SlotVal; 4],
    uv: &LuaUpvalues,
    proto: &Proto,
    heap: &crate::heap::Heap,
) {
    if uv.is_empty() {
        return;
    }
    for ((slot, &value), capture) in dst.iter_mut().zip(uv.as_slice()).zip(&proto.captures) {
        *slot = match capture {
            Capture::ValueReg(_) | Capture::ValueUpval(_) => {
                *heap.cells.get_mode::<FLAT>(value.as_cell_unchecked())
            }
            Capture::CellReg(_) | Capture::CellUpval(_) => value,
        };
    }
}

#[derive(Clone, Copy)]
enum HotBreak {
    ForEachCall(Op),
    Call(Op),
    TailCall(Op),
    Return(Op),
}

#[inline(always)]
fn captured_value(heap: &crate::heap::Heap, value: SlotVal) -> SlotVal {
    let Some(cell) = value.as_cell() else {
        unreachable!("a cell upvalue")
    };
    *heap.cells.get(cell)
}

/// Leaf hot-path dispatch loop for non-allocating instructions (including fast Lua calls/returns
/// and 1-hop `__index` table field/method hits) while GC is idle. Keeps `regs`, `code`, `pc`, and
/// `fuel` in registers with zero `LuaError` return slots; any slow path or allocation breaks out
/// with `hot` updated for `Vm::run`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_hot_loop<const FLAT: bool>(
    protos: &[Option<Arc<Proto>>],
    heap: &mut crate::heap::Heap,
    stack: &mut Vec<SlotVal>,
    frames: &mut Vec<Frame>,
    top: &mut usize,
    ctx: HotCtx,
    hot: &mut HotFrame,
) {
    let mut pc = hot.pc;
    let mut fuel = hot.fuel;
    'hot_frame: while let Some(proto) = protos.get(hot.proto_id as usize).and_then(Option::as_deref)
    {
        let code = &proto.code[..];
        let consts = &proto.constants[..];
        let sites = &proto.sites[..];
        'same_proto: loop {
            let uv_inline = &hot.uv_inline;
            let frame_env = hot.frame_env;
            let regs = &mut stack[hot.base..];
            macro_rules! hot_get_table {
                ($a:expr, $table:expr, $key:expr) => {{
                    let Some(t) = regs[usize::from($table)].as_table() else {
                        break 'hot_frame;
                    };
                    let key = $key;
                    if let Some(n) = key.as_number() {
                        if let Some(idx) = number::to_array_index(n) {
                            if let Some(&val) = heap.tables.get_mode::<FLAT>(t).array().get(idx) {
                                if !val.is_nil() {
                                    regs[usize::from($a)] = val;
                                    pc += 1;
                                    continue;
                                }
                            }
                        }
                        break 'hot_frame;
                    } else if let Some(s) = key.as_string() {
                        let tbl = heap.tables.get_mode::<FLAT>(t);
                        let hash = heap.strings.get_mode::<FLAT>(s).hash;
                        if let Some(val) = tbl.get_string_direct(s, hash) {
                            regs[usize::from($a)] = val;
                            pc += 1;
                            continue;
                        }
                        break 'hot_frame;
                    } else {
                        break 'hot_frame;
                    }
                }};
            }
            macro_rules! hot_set_table {
                ($table:expr, $key:expr, $val:expr) => {{
                    let Some(t) = regs[usize::from($table)].as_table() else {
                        break 'hot_frame;
                    };
                    let Some(n) = $key.as_number() else {
                        break 'hot_frame;
                    };
                    let Some(idx) = number::to_array_index(n) else {
                        break 'hot_frame;
                    };
                    let val = $val;
                    let tbl = heap.tables.get_mode_mut::<FLAT>(t);
                    let mt = tbl.metatable;
                    if let Some(slot) = tbl.array_mut().get_mut(idx) {
                        if !slot.is_nil() || mt.is_none() {
                            *slot = val;
                            pc += 1;
                            continue;
                        }
                        if let Some(mt) = mt
                            && heap
                                .tables
                                .get_mode::<FLAT>(mt)
                                .lacks_tm(crate::table::TM_NEWINDEX)
                        {
                            heap.tables.get_mode_mut::<FLAT>(t).array_mut()[idx] = val;
                            pc += 1;
                            continue;
                        }
                    } else if !val.is_nil() {
                        if mt.is_none() {
                            if tbl.try_append_fast(idx, val) {
                                pc += 1;
                                continue;
                            }
                        } else if let Some(mt) = mt
                            && heap
                                .tables
                                .get_mode::<FLAT>(mt)
                                .lacks_tm(crate::table::TM_NEWINDEX)
                            && heap
                                .tables
                                .get_mode_mut::<FLAT>(t)
                                .try_append_fast(idx, val)
                        {
                            pc += 1;
                            continue;
                        }
                    }
                    break 'hot_frame;
                }};
            }
            let event = loop {
                let op = code[pc];
                match op.op() {
                    OP_FUEL => {
                        let cost = u64::from(op.u24());
                        if fuel < cost {
                            break 'hot_frame;
                        }
                        fuel -= cost;
                        pc += 1;
                    }
                    OP_MOVE => {
                        regs[usize::from(op.a())] = regs[usize::from(op.b())];
                        pc += 1;
                    }
                    OP_LOADK => {
                        regs[usize::from(op.a())] = consts[usize::from(op.d())];
                        pc += 1;
                    }
                    OP_LOADBOOL => {
                        regs[usize::from(op.a())] = SlotVal::boolean(op.b() != 0);
                        pc += 1 + usize::from(op.c() != 0);
                    }
                    OP_LOADNIL => {
                        let a = usize::from(op.a());
                        regs[a..=a + usize::from(op.b())].fill(SlotVal::NIL);
                        pc += 1;
                    }
                    OP_GETCELL => {
                        let cell = regs[usize::from(op.b())].as_cell_unchecked();
                        regs[usize::from(op.a())] = *heap.cells.get_mode::<FLAT>(cell);
                        pc += 1;
                    }
                    OP_SETCELL => {
                        let cell = regs[usize::from(op.a())].as_cell_unchecked();
                        *heap.cells.get_mode_mut::<FLAT>(cell) = regs[usize::from(op.b())];
                        pc += 1;
                    }
                    OP_GETUPVAL => {
                        let upvalue = op.b();
                        if upvalue >= 4 {
                            break 'hot_frame;
                        }
                        let cell = uv_inline[usize::from(upvalue)].as_cell_unchecked();
                        regs[usize::from(op.a())] = *heap.cells.get_mode::<FLAT>(cell);
                        pc += 1;
                    }
                    OP_GETUPVAL_VAL => {
                        let upvalue = op.b();
                        if upvalue >= 4 {
                            break 'hot_frame;
                        }
                        regs[usize::from(op.a())] = uv_inline[usize::from(upvalue)];
                        pc += 1;
                    }
                    OP_SETUPVAL => {
                        let upvalue = op.a();
                        if upvalue >= 4 {
                            break 'hot_frame;
                        }
                        let cell = uv_inline[usize::from(upvalue)].as_cell_unchecked();
                        *heap.cells.get_mode_mut::<FLAT>(cell) = regs[usize::from(op.b())];
                        pc += 1;
                    }
                    OP_GETGLOBAL => {
                        let site = &sites[usize::from(op.d())];
                        let ks = site.key;
                        let tbl = heap.tables.get_mode::<FLAT>(frame_env);
                        let hint = (site.pic.load(Ordering::Relaxed) & 0xffff) as usize;
                        if let Some(entry) = tbl.entries_get(hint) {
                            if entry.key.eq_handle(ks) && !entry.value.is_nil() {
                                regs[usize::from(op.a())] = entry.value;
                                pc += 1;
                                continue;
                            }
                        }
                        break 'hot_frame;
                    }
                    OP_SETGLOBAL => {
                        let site = &sites[usize::from(op.d())];
                        let ks = site.key;
                        if ks == ctx.mode_name {
                            break 'hot_frame;
                        }
                        let hint = (site.pic.load(Ordering::Relaxed) & 0xffff) as usize;
                        if let Some(entry) = heap
                            .tables
                            .get_mode_mut::<FLAT>(frame_env)
                            .entries_get_mut(hint)
                        {
                            if entry.key.eq_handle(ks) && !entry.value.is_nil() {
                                entry.value = regs[usize::from(op.a())];
                                pc += 1;
                                continue;
                            }
                        }
                        break 'hot_frame;
                    }
                    OP_GETUPVAL_FIELD => {
                        let upvalue = op.b();
                        if upvalue >= 4 {
                            break 'hot_frame;
                        }
                        let Some(t) = uv_inline[usize::from(upvalue)].as_table() else {
                            break 'hot_frame;
                        };
                        let site = &sites[usize::from(op.c())];
                        let tbl = heap.tables.get_mode::<FLAT>(t);
                        let packed = site.pic.load(Ordering::Relaxed);
                        if let Some(val) = pic_get_entry(tbl, site.key, packed) {
                            regs[usize::from(op.a())] = val;
                            pc += 1;
                            continue;
                        }
                        break 'hot_frame;
                    }
                    OP_GETFIELD => {
                        let site = &sites[usize::from(op.c())];
                        let packed = site.pic.load(Ordering::Relaxed);
                        if let Some(val) = hot_field_lookup::<FLAT>(
                            heap,
                            regs[usize::from(op.b())],
                            site.key,
                            packed,
                            ctx.index_name,
                            &mut fuel,
                        ) {
                            regs[usize::from(op.a())] = val;
                            pc += 1;
                            continue;
                        }
                        if ctx.quiet {
                            if let Some(val) = hot_field_chain(
                                heap,
                                regs[usize::from(op.b())],
                                site.key,
                                ctx.index_name,
                                &mut fuel,
                            ) {
                                regs[usize::from(op.a())] = val;
                                pc += 1;
                                continue;
                            }
                        }
                        break 'hot_frame;
                    }
                    OP_SETFIELD => {
                        let Some(t) = regs[usize::from(op.a())].as_table() else {
                            break 'hot_frame;
                        };
                        let site = &sites[usize::from(op.c())];
                        let ks = site.key;
                        if ks == ctx.mode_name {
                            break 'hot_frame;
                        }
                        let packed = site.pic.load(Ordering::Relaxed);
                        let val = regs[usize::from(op.b())];
                        let tbl = heap.tables.get_mode_mut::<FLAT>(t);
                        let mt = tbl.metatable;
                        if pic_set_entry(tbl, ks, packed, val, mt.is_none()) {
                            pc += 1;
                            continue;
                        }
                        if let Some(mt) = mt
                            && heap
                                .tables
                                .get_mode::<FLAT>(mt)
                                .lacks_tm(crate::table::TM_NEWINDEX)
                            && pic_set_entry(
                                heap.tables.get_mode_mut::<FLAT>(t),
                                ks,
                                packed,
                                val,
                                true,
                            )
                        {
                            pc += 1;
                            continue;
                        }
                        break 'hot_frame;
                    }
                    OP_SELFFIELD => {
                        let receiver = regs[usize::from(op.b())];
                        let site = &sites[usize::from(op.c())];
                        let packed = site.pic.load(Ordering::Relaxed);
                        if let Some(val) = hot_field_lookup::<FLAT>(
                            heap,
                            receiver,
                            site.key,
                            packed,
                            ctx.index_name,
                            &mut fuel,
                        ) {
                            let a = usize::from(op.a());
                            regs[a + 1] = receiver;
                            regs[a] = val;
                            pc += 1;
                            continue;
                        }
                        break 'hot_frame;
                    }
                    OP_GETTABLE_R => hot_get_table!(op.a(), op.b(), regs[usize::from(op.c())]),
                    OP_GETTABLE_K => hot_get_table!(op.a(), op.b(), consts[usize::from(op.c())]),
                    OP_SETTABLE_RR => {
                        hot_set_table!(op.a(), regs[usize::from(op.b())], regs[usize::from(op.c())])
                    }
                    OP_SETTABLE_RK => hot_set_table!(
                        op.a(),
                        regs[usize::from(op.b())],
                        consts[usize::from(op.c())]
                    ),
                    OP_SETTABLE_KR => hot_set_table!(
                        op.a(),
                        consts[usize::from(op.b())],
                        regs[usize::from(op.c())]
                    ),
                    OP_ADD_RR => {
                        let x = regs[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::add(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_ADD_RK => {
                        let x = regs[usize::from(op.b())];
                        let y = consts[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::add(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_ADD_KR => {
                        let x = consts[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::add(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_SUB_RR => {
                        let x = regs[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::sub(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_SUB_RK => {
                        let x = regs[usize::from(op.b())];
                        let y = consts[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::sub(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_SUB_KR => {
                        let x = consts[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::sub(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_MUL_RR => {
                        let x = regs[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::mul(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_MUL_RK => {
                        let x = regs[usize::from(op.b())];
                        let y = consts[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::mul(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_MUL_KR => {
                        let x = consts[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::mul(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_DIV_RR => {
                        let x = regs[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::div(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_DIV_RK => {
                        let x = regs[usize::from(op.b())];
                        let y = consts[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::div(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_DIV_KR => {
                        let x = consts[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::div(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_MOD_RR => {
                        let x = regs[usize::from(op.b())];
                        let y = regs[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::modulo(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_MOD_RK => {
                        let x = regs[usize::from(op.b())];
                        let y = consts[usize::from(op.c())];
                        if x.is_number() && y.is_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::modulo(
                                x.as_f64_unchecked(),
                                y.as_f64_unchecked(),
                            ));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_NEG => {
                        if let Some(x) = regs[usize::from(op.b())].as_number() {
                            regs[usize::from(op.a())] = SlotVal::number(number::neg(x));
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_NOT => {
                        regs[usize::from(op.a())] =
                            SlotVal::boolean(!regs[usize::from(op.b())].is_truthy());
                        pc += 1;
                    }
                    OP_LEN => {
                        let val = regs[usize::from(op.b())];
                        if let Some(t) = val.as_table() {
                            regs[usize::from(op.a())] =
                                SlotVal::number(heap.tables.get_mode::<FLAT>(t).border() as f64);
                            pc += 1;
                        } else if let Some(s) = val.as_string() {
                            regs[usize::from(op.a())] = SlotVal::number(
                                heap.strings.get_mode::<FLAT>(s).bytes.len() as f64,
                            );
                            pc += 1;
                        } else {
                            break 'hot_frame;
                        }
                    }
                    OP_JUMP => {
                        pc = (pc + 1).wrapping_add_signed(op.sbx24() as isize);
                    }
                    OP_EQ_RR => {
                        let flags = op.a();
                        let b = op.b();
                        let c = op.c();
                        let x = regs[usize::from(b)];
                        let y = regs[usize::from(c)];
                        if let (Some(sa), Some(sb)) = (x.as_string(), y.as_string()) {
                            let la = heap.strings.get_mode::<FLAT>(sa).bytes.len();
                            let lb = heap.strings.get_mode::<FLAT>(sb).bytes.len();
                            let cost = luagee_core::fuel::string_long_eq(la, lb);
                            if cost > 0 {
                                if fuel < cost {
                                    break 'hot_frame;
                                }
                                fuel -= cost;
                            }
                        }
                        let result = if x == y {
                            true
                        } else if let (Some(t1), Some(t2)) = (x.as_table(), y.as_table()) {
                            let mt1 = heap.tables.get_mode::<FLAT>(t1).metatable;
                            let mt2 = heap.tables.get_mode::<FLAT>(t2).metatable;
                            if mt1.is_none_or(|m| {
                                heap.tables
                                    .get_mode::<FLAT>(m)
                                    .lacks_tm(crate::table::TM_EQ)
                            }) || mt2.is_none_or(|m| {
                                heap.tables
                                    .get_mode::<FLAT>(m)
                                    .lacks_tm(crate::table::TM_EQ)
                            }) {
                                false
                            } else {
                                break 'hot_frame;
                            }
                        } else if let (Some(u1), Some(u2)) = (x.as_userdata(), y.as_userdata()) {
                            let mt1 = heap.userdata.get_mode::<FLAT>(u1).metatable;
                            let mt2 = heap.userdata.get_mode::<FLAT>(u2).metatable;
                            if mt1.is_none_or(|m| {
                                heap.tables
                                    .get_mode::<FLAT>(m)
                                    .lacks_tm(crate::table::TM_EQ)
                            }) || mt2.is_none_or(|m| {
                                heap.tables
                                    .get_mode::<FLAT>(m)
                                    .lacks_tm(crate::table::TM_EQ)
                            }) {
                                false
                            } else {
                                break 'hot_frame;
                            }
                        } else {
                            false
                        };
                        if flags & 2 != 0 {
                            regs[usize::from(b)] = SlotVal::NIL;
                        }
                        if flags & 4 != 0 {
                            regs[usize::from(c)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(code, pc + 1, result == ((flags & 1) != 0));
                    }
                    OP_EQ_RK => {
                        // Constants are never tables/userdata, so `==` cannot invoke `__eq`.
                        let flags = op.a();
                        let b = op.b();
                        let x = regs[usize::from(b)];
                        let y = consts[usize::from(op.c())];
                        if let (Some(sa), Some(sb)) = (x.as_string(), y.as_string()) {
                            let la = heap.strings.get_mode::<FLAT>(sa).bytes.len();
                            let lb = heap.strings.get_mode::<FLAT>(sb).bytes.len();
                            let cost = luagee_core::fuel::string_long_eq(la, lb);
                            if cost > 0 {
                                if fuel < cost {
                                    break 'hot_frame;
                                }
                                fuel -= cost;
                            }
                        }
                        let result = x == y;
                        if flags & 2 != 0 {
                            regs[usize::from(b)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(code, pc + 1, result == ((flags & 1) != 0));
                    }
                    OP_LT_RR => {
                        let flags = op.a();
                        let b = op.b();
                        let c = op.c();
                        let x = regs[usize::from(b)];
                        let y = regs[usize::from(c)];
                        if !(x.is_number() && y.is_number()) {
                            break 'hot_frame;
                        }
                        if flags & 2 != 0 {
                            regs[usize::from(b)] = SlotVal::NIL;
                        }
                        if flags & 4 != 0 {
                            regs[usize::from(c)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(
                            code,
                            pc + 1,
                            (x.as_f64_unchecked() < y.as_f64_unchecked()) == ((flags & 1) != 0),
                        );
                    }
                    OP_LT_RK => {
                        let flags = op.a();
                        let b = op.b();
                        let x = regs[usize::from(b)];
                        let y = consts[usize::from(op.c())];
                        if !(x.is_number() && y.is_number()) {
                            break 'hot_frame;
                        }
                        if flags & 2 != 0 {
                            regs[usize::from(b)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(
                            code,
                            pc + 1,
                            (x.as_f64_unchecked() < y.as_f64_unchecked()) == ((flags & 1) != 0),
                        );
                    }
                    OP_LT_KR => {
                        let flags = op.a();
                        let c = op.c();
                        let x = consts[usize::from(op.b())];
                        let y = regs[usize::from(c)];
                        if !(x.is_number() && y.is_number()) {
                            break 'hot_frame;
                        }
                        if flags & 4 != 0 {
                            regs[usize::from(c)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(
                            code,
                            pc + 1,
                            (x.as_f64_unchecked() < y.as_f64_unchecked()) == ((flags & 1) != 0),
                        );
                    }
                    OP_LE_RR => {
                        let flags = op.a();
                        let b = op.b();
                        let c = op.c();
                        let x = regs[usize::from(b)];
                        let y = regs[usize::from(c)];
                        if !(x.is_number() && y.is_number()) {
                            break 'hot_frame;
                        }
                        if flags & 2 != 0 {
                            regs[usize::from(b)] = SlotVal::NIL;
                        }
                        if flags & 4 != 0 {
                            regs[usize::from(c)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(
                            code,
                            pc + 1,
                            (x.as_f64_unchecked() <= y.as_f64_unchecked()) == ((flags & 1) != 0),
                        );
                    }
                    OP_LE_RK => {
                        let flags = op.a();
                        let b = op.b();
                        let x = regs[usize::from(b)];
                        let y = consts[usize::from(op.c())];
                        if !(x.is_number() && y.is_number()) {
                            break 'hot_frame;
                        }
                        if flags & 2 != 0 {
                            regs[usize::from(b)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(
                            code,
                            pc + 1,
                            (x.as_f64_unchecked() <= y.as_f64_unchecked()) == ((flags & 1) != 0),
                        );
                    }
                    OP_LE_KR => {
                        let flags = op.a();
                        let c = op.c();
                        let x = consts[usize::from(op.b())];
                        let y = regs[usize::from(c)];
                        if !(x.is_number() && y.is_number()) {
                            break 'hot_frame;
                        }
                        if flags & 4 != 0 {
                            regs[usize::from(c)] = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(
                            code,
                            pc + 1,
                            (x.as_f64_unchecked() <= y.as_f64_unchecked()) == ((flags & 1) != 0),
                        );
                    }
                    OP_TEST => {
                        let flags = op.b();
                        let slot = &mut regs[usize::from(op.a())];
                        let truthy = slot.is_truthy();
                        if flags & 2 != 0 {
                            *slot = SlotVal::NIL;
                        }
                        pc = Vm::follow_jump(code, pc + 1, truthy == ((flags & 1) != 0));
                    }
                    OP_FORPREP => {
                        let a = usize::from(op.a());
                        let offset = code[pc + 1].raw() as i32;
                        let s = &mut regs[a..a + 4];
                        if !(s[0].is_number() && s[1].is_number() && s[2].is_number()) {
                            break 'hot_frame;
                        }
                        let start = s[0].as_f64_unchecked();
                        let limit = s[1].as_f64_unchecked();
                        let step = s[2].as_f64_unchecked();
                        if number::for_in_range(start, limit, step) {
                            s[3] = SlotVal::number(start);
                            pc += 2;
                        } else {
                            pc = (pc + 2).wrapping_add_signed(offset as isize);
                        }
                    }
                    OP_FORLOOP => {
                        let a = usize::from(op.a());
                        let s = &mut regs[a..a + 4];
                        debug_assert!(s[0].is_number() && s[1].is_number() && s[2].is_number());
                        let index = number::add(s[0].as_f64_unchecked(), s[2].as_f64_unchecked());
                        let limit = s[1].as_f64_unchecked();
                        let step = s[2].as_f64_unchecked();
                        s[0] = SlotVal::number(index);
                        if number::for_in_range(index, limit, step) {
                            s[3] = SlotVal::number(index);
                            pc = (pc + 1) - usize::from(op.d());
                        } else {
                            pc += 1;
                        }
                    }
                    OP_FORLOOP1 => {
                        let a = usize::from(op.a());
                        let s = &mut regs[a..a + 4];
                        debug_assert!(s[0].is_number() && s[1].is_number());
                        let index = number::add(s[0].as_f64_unchecked(), 1.0);
                        let limit = s[1].as_f64_unchecked();
                        s[0] = SlotVal::number(index);
                        if index <= limit {
                            s[3] = SlotVal::number(index);
                            pc = (pc + 1) - usize::from(op.d());
                        } else {
                            pc += 1;
                        }
                    }
                    OP_FOREACH_LOOP => {
                        let a = usize::from(op.a());
                        let control = regs[a + 3];
                        if !control.is_nil() {
                            regs[a + 2] = control;
                            pc = (pc + 1) - usize::from(op.d());
                        } else {
                            pc += 1;
                        }
                    }
                    OP_FOREACH_CALL => break HotBreak::ForEachCall(op),
                    OP_CALL => break HotBreak::Call(op),
                    OP_TAILCALL => break HotBreak::TailCall(op),
                    OP_RETURN => break HotBreak::Return(op),
                    _ => break 'hot_frame,
                }
            };
            match event {
                HotBreak::ForEachCall(op) => {
                    let regs = &mut stack[hot.base..];
                    let slot = usize::from(op.a());
                    let res_n = usize::from(op.b());
                    let (Some(function), Some(table)) =
                        (regs[slot].as_function(), regs[slot + 1].as_table())
                    else {
                        break 'hot_frame;
                    };
                    let control = regs[slot + 2];
                    let tbl = heap.tables.get_mode::<FLAT>(table);
                    let next = if Some(function) == ctx.ipairs_fn {
                        let Some(n) = control.as_number() else {
                            break 'hot_frame;
                        };
                        let i = n as i64;
                        if i as f64 != n || i == i64::MAX {
                            break 'hot_frame;
                        }
                        let next = i + 1;
                        let value = if next >= 1 && (next as u64) <= tbl.array().len() as u64 {
                            tbl.array()[next as usize - 1]
                        } else if !tbl.has_hash() {
                            SlotVal::NIL
                        } else {
                            break 'hot_frame;
                        };
                        (!value.is_nil()).then_some((SlotVal::number(next as f64), value))
                    } else if Some(function) == ctx.next_fn {
                        let affordable = usize::try_from(fuel).unwrap_or(usize::MAX);
                        let Some((found, skipped)) = tbl.next_fast(control, affordable) else {
                            break 'hot_frame;
                        };
                        fuel -= skipped as u64;
                        found
                    } else {
                        break 'hot_frame;
                    };
                    let results = slot + 3;
                    // Ordinary calls clear all scratch registers above the results before the next GC point.
                    regs[results..].fill(SlotVal::NIL);
                    *top = hot.base + results + res_n;
                    let loop_op = code[pc + 1];
                    if let Some((key, value)) = next {
                        regs[slot + 2] = key;
                        regs[results] = key;
                        if res_n >= 2 {
                            regs[results + 1] = value;
                        }
                        pc = if loop_op.op() == OP_FOREACH_LOOP {
                            (pc + 2) - usize::from(loop_op.d())
                        } else {
                            debug_assert_eq!(loop_op.op(), OP_FOREACH_LOOP_LONG);
                            (pc + 3).wrapping_add_signed(code[pc + 2].raw() as i32 as isize)
                        };
                    } else {
                        pc += if loop_op.op() == OP_FOREACH_LOOP {
                            2
                        } else {
                            3
                        };
                    }
                    continue 'same_proto;
                }
                HotBreak::Call(op) => {
                    let func = op.a();
                    let args = op.b();
                    let results = op.c();
                    if args == 0 || results == 0 {
                        break 'hot_frame;
                    }
                    let f_idx = usize::from(func);
                    let Some(callee) = stack[hot.base + f_idx].as_function() else {
                        break 'hot_frame;
                    };
                    if callee == hot.func {
                        if frames.len().saturating_add(ctx.conts_len) >= ctx.call_depth
                            || frames.len() >= frames.capacity()
                            || proto.vararg
                        {
                            break 'hot_frame;
                        }
                        let slot = hot.base + f_idx;
                        let first = slot + 1;
                        let params = usize::from(proto.params);
                        let registers = proto.registers;
                        let needed = first + usize::from(registers);
                        if needed > stack.capacity() {
                            break 'hot_frame;
                        }
                        let given = (usize::from(args) - 1).min(params);
                        hot_fill_stack(stack, first + given, needed);
                        let prev = frames.last_mut().expect("a running frame");
                        prev.pc = pc + 1;
                        let (lua_chain, env_level, native_c_depth) =
                            (prev.lua_chain + 1, prev.env_level + 1, prev.native_c_depth);
                        frames.push(Frame {
                            function: callee,
                            pc: 0,
                            base: first,
                            slot,
                            want: i32::from(results) - 1,
                            registers,
                            flags: 0,
                            native_c_depth,
                            varargs: (0, 0),
                            metamethod: None,
                            lua_chain,
                            env_level,
                        });
                        hot.base = first;
                        pc = 0;
                        continue 'same_proto;
                    }
                    match heap.functions.get_mode::<FLAT>(callee) {
                        Function::Lua {
                            proto: next_proto,
                            upvalues: next_upvalues,
                            env: next_env,
                        } => {
                            if frames.len().saturating_add(ctx.conts_len) >= ctx.call_depth
                                || frames.len() >= frames.capacity()
                                || next_proto.vararg
                            {
                                break 'hot_frame;
                            }
                            let slot = hot.base + f_idx;
                            let first = slot + 1;
                            let params = usize::from(next_proto.params);
                            let registers = next_proto.registers;
                            let needed = first + usize::from(registers);
                            if needed > stack.capacity() {
                                break 'hot_frame;
                            }
                            let next_proto_id = next_proto.pool_id.load(Ordering::Relaxed);
                            if next_proto_id == u32::MAX {
                                break 'hot_frame;
                            }
                            let next_env = *next_env;
                            fill_uv_inline_mode::<FLAT>(
                                &mut hot.uv_inline,
                                next_upvalues,
                                next_proto,
                                heap,
                            );
                            hot.frame_env = next_env;
                            hot.proto_id = next_proto_id;
                            hot.func = callee;
                            let given = (usize::from(args) - 1).min(params);
                            hot_fill_stack(stack, first + given, needed);
                            let prev = frames.last_mut().expect("a running frame");
                            prev.pc = pc + 1;
                            let (lua_chain, env_level, native_c_depth) =
                                (prev.lua_chain + 1, prev.env_level + 1, prev.native_c_depth);
                            frames.push(Frame {
                                function: callee,
                                pc: 0,
                                base: first,
                                slot,
                                want: i32::from(results) - 1,
                                registers,
                                flags: 0,
                                native_c_depth,
                                varargs: (0, 0),
                                metamethod: None,
                                lua_chain,
                                env_level,
                            });
                            hot.base = first;
                            pc = 0;
                            continue 'hot_frame;
                        }
                        Function::Native {
                            function: NativeFn::Fast(fast, _),
                            ..
                        } if ctx.can_fast_builtin => {
                            let argc = usize::from(args) - 1;
                            let want = usize::from(results) - 1;
                            let regs = &mut stack[hot.base..];
                            let Some(spent) = exec_fast_builtin_call(
                                *fast,
                                heap,
                                regs,
                                f_idx,
                                argc,
                                want,
                                fuel,
                                ctx.math_mode,
                            ) else {
                                break 'hot_frame;
                            };
                            *top = hot.base + f_idx + want;
                            pc += 1;
                            fuel -= spent;
                            continue 'same_proto;
                        }
                        _ => break 'hot_frame,
                    }
                }
                HotBreak::TailCall(op) => {
                    let func = op.a();
                    let args = op.b();
                    if args == 0 {
                        break 'hot_frame;
                    }
                    let f_idx = usize::from(func);
                    let Some(callee) = stack[hot.base + f_idx].as_function() else {
                        break 'hot_frame;
                    };
                    // A host can lower the limit while the frame is active. Protected continuations may
                    // contribute to the depth, so let push_frame compute it when the upper bound is too high.
                    if frames.len().saturating_add(ctx.conts_len) > ctx.call_depth {
                        break 'hot_frame;
                    }
                    let same_func = callee == hot.func;
                    let (params, registers, next_proto_id) = if same_func {
                        if proto.vararg {
                            break 'hot_frame;
                        }
                        (usize::from(proto.params), proto.registers, hot.proto_id)
                    } else {
                        let Function::Lua {
                            proto: next_proto,
                            upvalues: next_upvalues,
                            env: next_env,
                        } = heap.functions.get_mode::<FLAT>(callee)
                        else {
                            break 'hot_frame;
                        };
                        if next_proto.vararg {
                            break 'hot_frame;
                        }
                        let id = next_proto.pool_id.load(Ordering::Relaxed);
                        if id == u32::MAX {
                            break 'hot_frame;
                        }
                        let params = usize::from(next_proto.params);
                        let registers = next_proto.registers;
                        let caller = *frames.last().expect("a running frame");
                        let needed = caller.slot + 1 + usize::from(registers);
                        if needed > stack.capacity() {
                            break 'hot_frame;
                        }
                        let next_env = *next_env;
                        fill_uv_inline_mode::<FLAT>(
                            &mut hot.uv_inline,
                            next_upvalues,
                            next_proto,
                            heap,
                        );
                        hot.frame_env = next_env;
                        (params, registers, id)
                    };
                    let caller = *frames.last().expect("a running frame");
                    let first = caller.slot + 1;
                    let needed = first + usize::from(registers);
                    if needed > stack.capacity() {
                        break 'hot_frame;
                    }
                    let src = hot.base + f_idx;
                    let given = (usize::from(args) - 1).min(params);
                    for i in 0..=given {
                        stack[caller.slot + i] = stack[src + i];
                    }
                    hot_fill_stack(stack, first + given, needed);
                    let frame = frames.last_mut().expect("a running frame");
                    frame.function = callee;
                    frame.pc = 0;
                    frame.base = first;
                    frame.registers = registers;
                    frame.varargs = (0, 0);
                    hot.base = first;
                    pc = 0;
                    if same_func {
                        continue 'same_proto;
                    }
                    hot.proto_id = next_proto_id;
                    hot.func = callee;
                    continue 'hot_frame;
                }
                HotBreak::Return(op) => {
                    let first = op.a();
                    let count = op.b();
                    if count == 0 {
                        break 'hot_frame;
                    }
                    let n = usize::from(count) - 1;
                    if frames.len() < 2 {
                        break 'hot_frame;
                    }
                    let frame = *frames.last().expect("a running frame");
                    if frame.flags != 0 || frame.want < 0 {
                        break 'hot_frame;
                    }
                    let caller = frames[frames.len() - 2];
                    let want = frame.want as usize;
                    let result_top = frame.slot + want;
                    let caller_top = caller.base + usize::from(caller.registers);
                    let target_len = caller_top.max(result_top);
                    if target_len > stack.capacity() {
                        break 'hot_frame;
                    }
                    let same_func = caller.function == hot.func;
                    if !same_func {
                        let Function::Lua {
                            proto: cp,
                            upvalues: cuv,
                            env: cenv,
                        } = heap.functions.get_mode::<FLAT>(caller.function)
                        else {
                            break 'hot_frame;
                        };
                        let pid = cp.pool_id.load(Ordering::Relaxed);
                        if pid == u32::MAX {
                            break 'hot_frame;
                        }
                        fill_uv_inline_mode::<FLAT>(&mut hot.uv_inline, cuv, cp, heap);
                        hot.frame_env = *cenv;
                        hot.proto_id = pid;
                        hot.func = caller.function;
                    }
                    let src = hot.base + usize::from(first);
                    let kept = n.min(want);
                    if kept == 1 {
                        stack[frame.slot] = stack[src];
                    } else if kept > 1 {
                        for i in 0..kept {
                            stack[frame.slot + i] = stack[src + i];
                        }
                    }
                    hot_fill_stack(stack, frame.slot + kept, target_len);
                    frames.pop();
                    *top = result_top;
                    hot.base = caller.base;
                    pc = caller.pc;
                    if same_func {
                        continue 'same_proto;
                    }
                    continue 'hot_frame;
                }
            }
        }
    }
    hot.pc = pc;
    hot.fuel = fuel;
}

impl Vm {
    // --- metamethod-aware operations -------------------------------------------------------------------------

    /// `object[key]`, with `__index`.
    pub(crate) fn index(&mut self, object: SlotVal, key: SlotVal) -> Result<SlotVal, LuaError> {
        let mut object = object;
        let mut watched = None;
        for _ in 0..100 {
            let handler = if let Some(t) = object.as_table() {
                let value = self.heap.raw_get(t, key);
                if !value.is_nil() {
                    return Ok(value);
                }
                if watched.is_none() {
                    watched = self.missing_namespace(t);
                }
                match self.heap.table(t).metatable {
                    Some(mt) => self.raw_get_tm(mt, crate::table::TM_INDEX, self.names.index),
                    None => {
                        self.report_missing(watched, key);
                        return Ok(SlotVal::NIL);
                    }
                }
            } else {
                let handler = self.metamethod(object, self.names.index);
                if handler.is_nil() {
                    return Err(
                        self.error(format!("attempt to index a {} value", object.type_name()))
                    );
                }
                handler
            };
            if handler.is_nil() {
                self.report_missing(watched, key);
                return Ok(SlotVal::NIL);
            } else if handler.is_function() {
                let mut vm = self.oom_root_guard(&[key]);
                let result = vm.call_metamethod(handler, &[object, key], "__index");
                if !matches!(result, Ok(value) if !value.is_nil()) {
                    vm.report_missing(watched, key);
                }
                return result;
            } else {
                object = handler;
            }
            self.charge_fuel(1)?;
        }
        Err(self.error("loop in gettable"))
    }

    /// `object[key] = value`, with `__newindex`.
    pub(crate) fn set_index(
        &mut self,
        object: SlotVal,
        key: SlotVal,
        value: SlotVal,
    ) -> Result<Option<usize>, LuaError> {
        let mut object = object;
        for _ in 0..100 {
            let handler = if let Some(t) = object.as_table() {
                let present = !self.heap.raw_get(t, key).is_nil();
                let handler = match self.heap.table(t).metatable {
                    Some(mt) if !present => {
                        self.raw_get_tm(mt, crate::table::TM_NEWINDEX, self.names.newindex)
                    }
                    _ => SlotVal::NIL,
                };
                if handler.is_nil() {
                    return self.raw_set_checked(t, key, value);
                }
                handler
            } else {
                let handler = self.metamethod(object, self.names.newindex);
                if handler.is_nil() {
                    return Err(
                        self.error(format!("attempt to index a {} value", object.type_name()))
                    );
                }
                handler
            };
            if handler.is_function() {
                self.call_metamethod(handler, &[object, key, value], "__newindex")?;
                return Ok(None);
            }
            object = handler;
            self.charge_fuel(1)?;
        }
        Err(self.error("loop in settable"))
    }

    fn arith_event(&self, op: ArithOp) -> LocalHandle {
        match op {
            ArithOp::Add => self.names.add,
            ArithOp::Sub => self.names.sub,
            ArithOp::Mul => self.names.mul,
            ArithOp::Div => self.names.div,
            ArithOp::Mod => self.names.modulo,
            ArithOp::Pow => self.names.pow,
        }
    }

    fn arith_event_name(op: ArithOp) -> &'static str {
        match op {
            ArithOp::Add => "__add",
            ArithOp::Sub => "__sub",
            ArithOp::Mul => "__mul",
            ArithOp::Div => "__div",
            ArithOp::Mod => "__mod",
            ArithOp::Pow => "__pow",
        }
    }

    #[inline]
    fn arith_numbers(&self, op: ArithOp, a: f64, b: f64) -> f64 {
        match op {
            ArithOp::Add => number::add(a, b),
            ArithOp::Sub => number::sub(a, b),
            ArithOp::Mul => number::mul(a, b),
            ArithOp::Div => number::div(a, b),
            ArithOp::Mod => number::modulo(a, b),
            ArithOp::Pow => number::pow_with(self.limits.math_mode, a, b),
        }
    }

    #[cold]
    #[inline(never)]
    fn arith_slow_cont(
        &mut self,
        proto: &Proto,
        pc: usize,
        op: ArithOp,
        dst: u8,
        operands: (Rk, Rk),
        values: (SlotVal, SlotVal),
    ) -> Result<CallStep, LuaError> {
        let (b, c) = operands;
        let (x, y) = values;
        save_pc!(self, pc);
        let nx = self
            .coerce_number(x)
            .map_err(|e| self.locate(e, Some(pc)))?;
        let ny = self
            .coerce_number(y)
            .map_err(|e| self.locate(e, Some(pc)))?;
        if let (Some(nx), Some(ny)) = (nx, ny) {
            let base = self.frames.last().expect("a running frame").base;
            self.stack[base + usize::from(dst)] =
                SlotVal::canonical_number(self.arith_numbers(op, nx, ny));
            return Ok(CallStep::Done);
        }
        let event = self.arith_event(op);
        let mut handler = self.metamethod(x, event);
        if handler.is_nil() {
            handler = self.metamethod(y, event);
        }
        if handler.is_nil() {
            let (culprit_rk, culprit_val) = if nx.is_some() { (c, y) } else { (b, x) };
            let err = self.error(format!(
                "attempt to perform arithmetic on a {} value",
                culprit_val.type_name()
            ));
            let err = if culprit_rk.0 < Rk::CONSTANT {
                self.name_error(err, proto, pc - 1, culprit_rk.0 as u8)
            } else {
                err
            };
            return Err(self.locate(err, Some(pc)));
        }
        self.invoke_metamethod_cont(
            handler,
            &[x, y],
            Self::arith_event_name(op),
            ContKind::MetaAssign {
                top: self.top,
                dst,
                missing: None,
            },
            1,
        )
        .map_err(|e| self.locate(e, Some(pc)))
    }

    #[cold]
    #[inline(never)]
    fn negate_slow_cont(
        &mut self,
        proto: &Proto,
        pc: usize,
        dst: u8,
        reg: u8,
        val: SlotVal,
    ) -> Result<CallStep, LuaError> {
        save_pc!(self, pc);
        if let Some(x) = self
            .coerce_number(val)
            .map_err(|e| self.locate(e, Some(pc)))?
        {
            let base = self.frames.last().expect("a running frame").base;
            self.stack[base + usize::from(dst)] = SlotVal::number(number::neg(x));
            return Ok(CallStep::Done);
        }
        let handler = self.metamethod(val, self.names.unm);
        if handler.is_nil() {
            let err = self.error(format!(
                "attempt to perform arithmetic on a {} value",
                val.type_name()
            ));
            let err = self.name_error(err, proto, pc - 1, reg);
            return Err(self.locate(err, Some(pc)));
        }
        self.invoke_metamethod_cont(
            handler,
            &[val, val],
            "__unm",
            ContKind::MetaAssign {
                top: self.top,
                dst,
                missing: None,
            },
            1,
        )
        .map_err(|e| self.locate(e, Some(pc)))
    }

    #[cold]
    #[inline(never)]
    fn length_slow_cont(
        &mut self,
        proto: &Proto,
        pc: usize,
        dst: u8,
        reg: u8,
        val: SlotVal,
    ) -> Result<CallStep, LuaError> {
        save_pc!(self, pc);
        let handler = self.metamethod(val, self.names.len);
        if handler.is_nil() {
            let err = self.error(format!(
                "attempt to get length of a {} value",
                val.type_name()
            ));
            let err = self.name_error(err, proto, pc - 1, reg);
            return Err(self.locate(err, Some(pc)));
        }
        self.invoke_metamethod_cont(
            handler,
            &[val, SlotVal::NIL],
            "__len",
            ContKind::MetaAssign {
                top: self.top,
                dst,
                missing: None,
            },
            1,
        )
        .map_err(|e| self.locate(e, Some(pc)))
    }

    pub(crate) fn length(&mut self, a: SlotVal) -> Result<SlotVal, LuaError> {
        if let Some(s) = a.as_string() {
            Ok(SlotVal::number(self.heap.string(s).len() as f64))
        } else if let Some(t) = a.as_table() {
            Ok(SlotVal::number(self.heap.table(t).border() as f64))
        } else {
            let handler = self.metamethod(a, self.names.len);
            if handler.is_nil() {
                return Err(self.error(format!(
                    "attempt to get length of a {} value",
                    a.type_name()
                )));
            }
            self.call_metamethod(handler, &[a, SlotVal::NIL], "__len")
        }
    }

    /// Raw equality (`rawequal`) charging canonical long-string equality fuel for equal-length `> 38`-byte strings.
    #[inline]
    pub(crate) fn raw_equal_metered(&mut self, a: SlotVal, b: SlotVal) -> Result<bool, LuaError> {
        if let (Some(sa), Some(sb)) = (a.as_string(), b.as_string()) {
            let cost = luagee_core::fuel::string_long_eq(
                self.heap.string(sa).len(),
                self.heap.string(sb).len(),
            );
            if cost > 0 {
                self.charge_fuel(cost)?;
            }
        }
        Ok(a == b)
    }

    pub(crate) fn equal(&mut self, a: SlotVal, b: SlotVal) -> Result<bool, LuaError> {
        if let (Some(sa), Some(sb)) = (a.as_string(), b.as_string()) {
            let cost = luagee_core::fuel::string_long_eq(
                self.heap.string(sa).len(),
                self.heap.string(sb).len(),
            );
            if cost > 0 {
                self.charge_fuel(cost)?;
            }
        }
        if a == b {
            return Ok(true);
        }
        if (a.is_table() && b.is_table())
            || (a.as_userdata().is_some() && b.as_userdata().is_some())
        {
            let first = self.eq_handler(a, b);
            if first.is_nil() {
                return Ok(false);
            }
            return Ok(self.call_metamethod(first, &[a, b], "__eq")?.is_truthy());
        }
        Ok(false)
    }

    /// Resolves the `__eq` metamethod for two tables or two userdata following PUC Lua 5.1.5 and LuaJIT:
    /// when both operands share the same metatable, its `__eq` field is used directly without comparing it to itself.
    pub(super) fn eq_handler(&self, a: SlotVal, b: SlotVal) -> SlotVal {
        let (mt1, mt2) = match (a.decode(), b.decode()) {
            (SlotKind::Table(t1), SlotKind::Table(t2)) => (
                self.heap.tables.get(t1).metatable,
                self.heap.tables.get(t2).metatable,
            ),
            (SlotKind::Userdata(u1), SlotKind::Userdata(u2)) => (
                self.heap.userdata.get(u1).metatable,
                self.heap.userdata.get(u2).metatable,
            ),
            _ => return SlotVal::NIL,
        };
        let (Some(m1), Some(m2)) = (mt1, mt2) else {
            return SlotVal::NIL;
        };
        let first = self.raw_get_tm(m1, crate::table::TM_EQ, self.names.eq);
        if first.is_nil() {
            return SlotVal::NIL;
        }
        if m1 == m2 || first == self.raw_get_tm(m2, crate::table::TM_EQ, self.names.eq) {
            first
        } else {
            SlotVal::NIL
        }
    }

    pub(super) fn compare_error(&mut self, a: SlotVal, b: SlotVal) -> LuaError {
        let (x, y) = (a.type_name(), b.type_name());
        if x == y {
            self.error(format!("attempt to compare two {x} values"))
        } else {
            self.error(format!("attempt to compare {x} with {y}"))
        }
    }

    pub(super) fn order_handler(&self, a: SlotVal, b: SlotVal, event: LocalHandle) -> SlotVal {
        let first = self.metamethod(a, event);
        if !first.is_nil() && first == self.metamethod(b, event) && a.same_type(b) {
            first
        } else {
            SlotVal::NIL
        }
    }

    /// Pays for comparing two strings: up to the shorter one's bytes.
    fn charge_compare(&mut self, x: LocalHandle, y: LocalHandle) -> Result<(), LuaError> {
        let length = self.heap.string(x).len().min(self.heap.string(y).len());
        self.charge_fuel(length as u64 / 16)
    }

    pub(crate) fn less_than(&mut self, a: SlotVal, b: SlotVal) -> Result<bool, LuaError> {
        if a.is_number() && b.is_number() {
            return Ok(a.as_f64_unchecked() < b.as_f64_unchecked());
        }
        if let (Some(x), Some(y)) = (a.as_string(), b.as_string()) {
            self.charge_compare(x, y)?;
            return Ok(self.heap.string(x) < self.heap.string(y));
        }
        let handler = self.order_handler(a, b, self.names.lt);
        if handler.is_nil() {
            return Err(self.compare_error(a, b));
        }
        Ok(self.call_metamethod(handler, &[a, b], "__lt")?.is_truthy())
    }

    #[cold]
    #[inline(never)]
    fn eq_slow_cont(
        &mut self,
        pc: usize,
        x: SlotVal,
        y: SlotVal,
    ) -> Result<Option<CallStep>, LuaError> {
        let first = self.eq_handler(x, y);
        if first.is_nil() {
            return Ok(None);
        }
        save_pc!(self, pc);
        self.invoke_metamethod_cont(
            first,
            &[x, y],
            "__eq",
            ContKind::MetaCompare {
                top: self.top,
                invert: false,
            },
            1,
        )
        .map(Some)
        .map_err(|e| self.locate(e, Some(pc)))
    }

    #[cold]
    #[inline(never)]
    fn lt_slow_cont(
        &mut self,
        pc: usize,
        x: SlotVal,
        y: SlotVal,
    ) -> Result<Result<bool, CallStep>, LuaError> {
        if let (Some(sx), Some(sy)) = (x.as_string(), y.as_string()) {
            self.charge_compare(sx, sy)
                .map_err(|e| self.locate(e, Some(pc)))?;
            return Ok(Ok(self.heap.string(sx) < self.heap.string(sy)));
        }
        save_pc!(self, pc);
        let handler = self.order_handler(x, y, self.names.lt);
        if handler.is_nil() {
            let err = self.compare_error(x, y);
            return Err(self.locate(err, Some(pc)));
        }
        self.invoke_metamethod_cont(
            handler,
            &[x, y],
            "__lt",
            ContKind::MetaCompare {
                top: self.top,
                invert: false,
            },
            1,
        )
        .map(Err)
        .map_err(|e| self.locate(e, Some(pc)))
    }

    #[cold]
    #[inline(never)]
    fn le_slow_cont(
        &mut self,
        pc: usize,
        x: SlotVal,
        y: SlotVal,
    ) -> Result<Result<bool, CallStep>, LuaError> {
        if let (Some(sx), Some(sy)) = (x.as_string(), y.as_string()) {
            self.charge_compare(sx, sy)
                .map_err(|e| self.locate(e, Some(pc)))?;
            return Ok(Ok(self.heap.string(sx) <= self.heap.string(sy)));
        }
        save_pc!(self, pc);
        let handler = self.order_handler(x, y, self.names.le);
        if !handler.is_nil() {
            return self
                .invoke_metamethod_cont(
                    handler,
                    &[x, y],
                    "__le",
                    ContKind::MetaCompare {
                        top: self.top,
                        invert: false,
                    },
                    1,
                )
                .map(Err)
                .map_err(|e| self.locate(e, Some(pc)));
        }
        let handler = self.order_handler(y, x, self.names.lt);
        if !handler.is_nil() {
            return self
                .invoke_metamethod_cont(
                    handler,
                    &[y, x],
                    "__lt",
                    ContKind::MetaCompare {
                        top: self.top,
                        invert: true,
                    },
                    1,
                )
                .map(Err)
                .map_err(|e| self.locate(e, Some(pc)));
        }
        let err = self.compare_error(x, y);
        Err(self.locate(err, Some(pc)))
    }

    /// Concatenates the stack's `first..=last`, right to left as Lua does. When an operand cannot be concatenated,
    /// `culprit` gets its slot, for the message to name it.
    pub(crate) fn concat(
        &mut self,
        first: usize,
        last: usize,
        culprit: &mut Option<usize>,
    ) -> Result<SlotVal, LuaError> {
        let mut accumulated = self.stack[last];
        let mut i = last;
        while i > first {
            let left = self.stack[i - 1];
            let stringy = |v: SlotVal| v.is_string() || v.is_number();
            if stringy(left) && stringy(accumulated) {
                let mut start = i - 1;
                while start > first && stringy(self.stack[start - 1]) {
                    start -= 1;
                }
                self.charge_fuel(luagee_core::fuel::STRING_COST)?;
                accumulated = {
                    let mut vm = self.oom_root_guard(&[accumulated]);
                    let mut hint = match accumulated.decode() {
                        SlotKind::String(s) => vm.heap.string(s).len(),
                        SlotKind::Number(_) => 24,
                        _ => 0,
                    };
                    for j in start..i {
                        hint = hint.saturating_add(match vm.stack[j].decode() {
                            SlotKind::String(s) => vm.heap.string(s).len(),
                            SlotKind::Number(_) => 24,
                            _ => 0,
                        });
                    }
                    vm.with_buf(|vm, buf| {
                        if hint <= vm.limits.string_length {
                            buf.reserve_exact(vm, hint)?;
                        }
                        for j in start..i {
                            buf.extend_value(vm, vm.stack[j])?;
                        }
                        buf.extend_value(vm, accumulated)?;
                        vm.intern_string_value(buf.as_slice())
                    })?
                };
                i = start;
            } else {
                let mut handler = self.metamethod(left, self.names.concat);
                if handler.is_nil() {
                    handler = self.metamethod(accumulated, self.names.concat);
                }
                if handler.is_nil() {
                    let (slot, value) = if stringy(left) {
                        (i, accumulated)
                    } else {
                        (i - 1, left)
                    };
                    *culprit = Some(slot);
                    return Err(self.error(format!(
                        "attempt to concatenate a {} value",
                        value.type_name()
                    )));
                }
                accumulated = self.call_metamethod(handler, &[left, accumulated], "__concat")?;
                i -= 1;
            }
        }
        Ok(accumulated)
    }

    /// Polymorphic cached string-field read fast path on a known table handle.
    #[inline(always)]
    fn try_get_field_fast(
        &self,
        proto: &Proto,
        t: LocalHandle,
        site_idx: usize,
    ) -> Option<SlotVal> {
        let site = &proto.sites[site_idx];
        let packed = site.pic.load(Ordering::Relaxed);
        pic_get_entry(self.heap.tables.get(t), site.key, packed)
    }

    #[cold]
    #[inline(never)]
    fn get_table_miss_cont(
        &mut self,
        t: LocalHandle,
        key: SlotVal,
        pc: usize,
        dst: u8,
        self_receiver: Option<SlotVal>,
    ) -> Result<CallStep, LuaError> {
        if self.heap.table(t).metatable.is_some() {
            save_pc!(self, pc);
            return self
                .index_cont_inner(SlotVal::table(t), key, dst, self_receiver)
                .map_err(|e| self.locate(e, Some(pc)));
        }
        self.report_missing(self.missing_namespace(t), key);
        let base = self.frames.last().expect("a running frame").base;
        if let Some(receiver) = self_receiver {
            self.stack[base + usize::from(dst) + 1] = receiver;
        }
        self.stack[base + usize::from(dst)] = SlotVal::NIL;
        Ok(CallStep::Done)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn get_field_miss_cont(
        &mut self,
        proto: &Proto,
        pc: usize,
        t: LocalHandle,
        site_idx: usize,
        dst: u8,
        self_receiver: Option<SlotVal>,
    ) -> Result<CallStep, LuaError> {
        let site = &proto.sites[site_idx];
        let s = site.key;
        let key = SlotVal::string(s);
        let hash = self.heap.strings.get(s).hash;
        let (value, found) = self.heap.tables.get(t).get_string_with_slot(key, hash);
        if let Some(slot) = found {
            pic_record(&site.pic, slot);
        }
        if !value.is_nil() {
            let base = self.frames.last().expect("a running frame").base;
            if let Some(receiver) = self_receiver {
                self.stack[base + usize::from(dst) + 1] = receiver;
            }
            self.stack[base + usize::from(dst)] = value;
            return Ok(CallStep::Done);
        }
        if let Some(mt) = self.heap.table(t).metatable {
            if let Some(methods) = self
                .heap
                .tables
                .get(mt)
                .get_index_table(self.names.index, || {
                    self.heap.strings.get(self.names.index).hash
                })
            {
                let (mval, mslot) = self
                    .heap
                    .tables
                    .get(methods)
                    .get_string_with_slot(key, hash);
                if !mval.is_nil() {
                    self.charge_fuel(1)
                        .map_err(|error| self.locate(error, Some(pc)))?;
                    if let Some(slot) = mslot {
                        pic_record(&site.pic, slot);
                    }
                    let base = self.frames.last().expect("a running frame").base;
                    if let Some(receiver) = self_receiver {
                        self.stack[base + usize::from(dst) + 1] = receiver;
                    }
                    self.stack[base + usize::from(dst)] = mval;
                    return Ok(CallStep::Done);
                }
                if let Some(mt2) = self.heap.table(methods).metatable {
                    if let Some(base_methods) = self
                        .heap
                        .tables
                        .get(mt2)
                        .get_index_table(self.names.index, || {
                            self.heap.strings.get(self.names.index).hash
                        })
                    {
                        let (bval, bslot) = self
                            .heap
                            .tables
                            .get(base_methods)
                            .get_string_with_slot(key, hash);
                        if !bval.is_nil() {
                            self.charge_fuel(2)
                                .map_err(|error| self.locate(error, Some(pc)))?;
                            if let Some(slot) = bslot {
                                pic_record(&site.pic, slot);
                            }
                            let base = self.frames.last().expect("a running frame").base;
                            if let Some(receiver) = self_receiver {
                                self.stack[base + usize::from(dst) + 1] = receiver;
                            }
                            self.stack[base + usize::from(dst)] = bval;
                            return Ok(CallStep::Done);
                        }
                    }
                }
            }
        }
        self.get_table_miss_cont(t, key, pc, dst, self_receiver)
    }

    #[inline(always)]
    fn try_get_userdata_field_fast(
        &self,
        proto: &Proto,
        u: LocalHandle,
        site_idx: usize,
    ) -> Option<SlotVal> {
        let mt = self.heap.userdata.get(u).metatable?;
        let methods = self
            .heap
            .tables
            .get(mt)
            .get_index_table(self.names.index, || {
                self.heap.strings.get(self.names.index).hash
            })?;
        let site = &proto.sites[site_idx];
        let ks = site.key;
        let packed = site.pic.load(Ordering::Relaxed);
        let tbl = self.heap.tables.get(methods);
        if let Some(val) = pic_get_entry(tbl, ks, packed) {
            return Some(val);
        }
        let hash = self.heap.strings.get(ks).hash;
        let (val, slot) = tbl.get_string_with_slot(SlotVal::string(ks), hash);
        if !val.is_nil() {
            if let Some(slot) = slot {
                pic_record(&site.pic, slot);
            }
            return Some(val);
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn index_upvalue_cont(
        &mut self,
        proto: &Proto,
        pc: usize,
        object: SlotVal,
        key: SlotVal,
        upvalue: u8,
        dst: u8,
    ) -> Result<CallStep, LuaError> {
        save_pc!(self, pc);
        match self.index_cont_inner(object, key, dst, None) {
            Ok(step) => Ok(step),
            Err(error) => {
                let error = if let Some(name) = proto.upvalue_names.get(usize::from(upvalue)) {
                    self.name_error_with(error, "upvalue", name)
                } else {
                    error
                };
                Err(self.locate(error, Some(pc)))
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn index_named_cont(
        &mut self,
        proto: &Proto,
        pc: usize,
        object: SlotVal,
        key: SlotVal,
        reg: u8,
        dst: u8,
        self_receiver: Option<SlotVal>,
    ) -> Result<CallStep, LuaError> {
        save_pc!(self, pc);
        match self.index_cont_inner(object, key, dst, self_receiver) {
            Ok(step) => Ok(step),
            Err(error) => {
                let error = self.name_error(error, proto, pc - 1, reg);
                Err(self.locate(error, Some(pc)))
            }
        }
    }

    fn index_cont_inner(
        &mut self,
        object: SlotVal,
        key: SlotVal,
        dst: u8,
        self_receiver: Option<SlotVal>,
    ) -> Result<CallStep, LuaError> {
        match self.resolve_index_step(object, key)? {
            IndexStep::Value(value, watched) => {
                if watched.is_some() {
                    self.report_missing(watched, key);
                }
                let base = self.frames.last().expect("a running frame").base;
                if let Some(receiver) = self_receiver {
                    self.stack[base + usize::from(dst) + 1] = receiver;
                }
                self.stack[base + usize::from(dst)] = value;
                Ok(CallStep::Done)
            }
            IndexStep::Call {
                handler,
                object,
                missing,
            } => {
                let kind = match self_receiver {
                    Some(receiver) => ContKind::MetaSelf {
                        top: self.top,
                        dst,
                        receiver,
                        missing,
                    },
                    None => ContKind::MetaAssign {
                        top: self.top,
                        dst,
                        missing,
                    },
                };
                self.invoke_metamethod_cont(handler, &[object, key], "__index", kind, 1)
            }
        }
    }

    /// Polymorphic cached string-field write fast path on a known table handle.
    #[inline(always)]
    fn try_set_field_fast(
        &mut self,
        proto: &Proto,
        t: LocalHandle,
        value: SlotVal,
        site_idx: usize,
        has_fuel: bool,
    ) -> bool {
        let site = &proto.sites[site_idx];
        let ks = site.key;
        if has_fuel && ks != self.names.mode {
            let packed = site.pic.load(Ordering::Relaxed);
            if pic_set_entry(self.heap.tables.get_mut(t), ks, packed, value, false) {
                self.heap.barrier(value);
                if self.heap.phase == crate::heap::Phase::Marking
                    && self.heap.weak_mode(t) != crate::table::WeakMode::Strong
                {
                    self.heap.weak_dirty = true;
                }
                return true;
            }
        }
        false
    }

    #[cold]
    #[inline(never)]
    fn set_table_slow_cont(
        &mut self,
        t: LocalHandle,
        key: SlotVal,
        value: SlotVal,
        pc: usize,
        site: Option<(&Proto, usize)>,
    ) -> Result<CallStep, LuaError> {
        let no_newindex = self
            .heap
            .table(t)
            .metatable
            .is_none_or(|mt| self.heap.table(mt).lacks_tm(crate::table::TM_NEWINDEX));
        if no_newindex {
            let written = self
                .raw_set_checked(t, key, value)
                .map_err(|e| self.locate(e, Some(pc)))?;
            if let (Some(slot), Some((proto, site_idx))) = (written, site) {
                pic_record(&proto.sites[site_idx].pic, slot);
            }
            return Ok(CallStep::Done);
        }
        save_pc!(self, pc);
        match self
            .resolve_set_index_step(SlotVal::table(t), key, value)
            .map_err(|e| self.locate(e, Some(pc)))?
        {
            SetIndexStep::Written(written) => {
                if let (Some(slot), Some((proto, site_idx))) = (written, site) {
                    pic_record(&proto.sites[site_idx].pic, slot);
                }
                Ok(CallStep::Done)
            }
            SetIndexStep::Call { handler, object } => self
                .invoke_metamethod_cont(
                    handler,
                    &[object, key, value],
                    "__newindex",
                    ContKind::MetaDiscard { top: self.top },
                    0,
                )
                .map_err(|e| self.locate(e, Some(pc))),
        }
    }

    #[cold]
    #[inline(never)]
    fn set_index_named_cont(
        &mut self,
        proto: &Proto,
        pc: usize,
        object: SlotVal,
        key: SlotVal,
        value: SlotVal,
        reg: u8,
    ) -> Result<CallStep, LuaError> {
        save_pc!(self, pc);
        let step = match self.resolve_set_index_step(object, key, value) {
            Ok(step) => step,
            Err(error) => {
                let error = self.name_error(error, proto, pc - 1, reg);
                return Err(self.locate(error, Some(pc)));
            }
        };
        match step {
            SetIndexStep::Written(_) => Ok(CallStep::Done),
            SetIndexStep::Call { handler, object } => match self.invoke_metamethod_cont(
                handler,
                &[object, key, value],
                "__newindex",
                ContKind::MetaDiscard { top: self.top },
                0,
            ) {
                Ok(step) => Ok(step),
                Err(error) => {
                    let error = self.name_error(error, proto, pc - 1, reg);
                    Err(self.locate(error, Some(pc)))
                }
            },
        }
    }

    #[cold]
    #[inline(never)]
    fn suspend_yield(&mut self, slot: usize, want: i32, fuel: u64) -> Exec {
        self.yielding = false;
        self.heap.threads.get_mut(self.current).pending = Some(Pending {
            values: slot,
            slot,
            want,
        });
        self.heap.fuel.left = fuel;
        Exec::Yielded
    }

    #[cold]
    #[inline(never)]
    fn out_of_fuel_at(&mut self, pc: usize) -> LuaError {
        self.heap.fuel.left = 0;
        self.frames.last_mut().expect("a running frame").pc = pc;
        LuaError::Limit(self.heap.fuel.limit)
    }

    #[cold]
    #[inline(never)]
    fn check_gc_point(&mut self, code: &[Op], pc: usize) -> Result<bool, LuaError> {
        let defer = !self.gc_requested
            && self.gc_stress == super::GcStress::Off
            && self.heap.total_memory() <= self.heap.cap
            && code[pc].clears_condition_temp();
        if defer {
            return Ok(true);
        }
        self.frames.last_mut().expect("a running frame").pc = pc;
        self.gc_point().map_err(|e| self.locate(e, Some(pc)))?;
        Ok(self.heap.gc_alloc >= self.gc_threshold)
    }

    #[inline(never)]
    fn exec_new_cell(&mut self, base: usize, pc: usize, a: u8) -> Result<(), LuaError> {
        let value = self.stack[base + usize::from(a)];
        let cell = self
            .retry_oom_rooted(value, |vm| vm.heap.new_cell(value))
            .map_err(|e| self.locate(e, Some(pc)))?;
        self.stack[base + usize::from(a)] = SlotVal::cell(cell);
        Ok(())
    }

    #[inline(never)]
    fn exec_new_table(
        &mut self,
        base: usize,
        pc: usize,
        a: u8,
        array: u16,
        hash: u16,
    ) -> Result<(), LuaError> {
        let (array, hash) = (usize::from(array), usize::from(hash));
        let t = self
            .retry_oom(|vm| vm.heap.new_table(array, hash))
            .map_err(|e| self.locate(e, Some(pc)))?;
        self.stack[base + usize::from(a)] = SlotVal::table(t);
        Ok(())
    }

    #[inline(never)]
    fn exec_dup_table(
        &mut self,
        proto: &Proto,
        base: usize,
        pc: usize,
        a: u8,
        template: u32,
    ) -> Result<(), LuaError> {
        let keys = &proto.templates[template as usize].keys;
        let k = keys.len();
        let a = base + usize::from(a);
        let index_name = self.names.index;
        let t = self
            .retry_oom(|vm| {
                let values = &vm.stack[a + 1..=a + k];
                vm.heap.new_record_table(keys, values, index_name)
            })
            .map_err(|e| self.locate(e, Some(pc)))?;
        self.stack[a] = SlotVal::table(t);
        self.stack[a + 1..=a + k].fill(SlotVal::NIL);
        Ok(())
    }

    #[inline(never)]
    fn exec_closure(
        &mut self,
        proto: &Proto,
        base: usize,
        pc: usize,
        a: u8,
        index: u32,
    ) -> Result<(), LuaError> {
        let f = self
            .create_closure(base, &proto.protos[index as usize])
            .map_err(|e| self.locate(e, Some(pc)))?;
        self.stack[base + usize::from(a)] = SlotVal::function(f);
        Ok(())
    }

    #[inline(never)]
    fn exec_set_list(
        &mut self,
        base: usize,
        pc: usize,
        table: u8,
        raw_count: u8,
        start: u32,
    ) -> Result<(), LuaError> {
        let t = base + usize::from(table);
        let count = if raw_count == 0 {
            self.top - t - 1
        } else {
            usize::from(raw_count) - 1
        };
        let Some(id) = self.stack[t].as_table() else {
            unreachable!("a table constructor's table")
        };
        if raw_count == 0 {
            self.charge_fuel(luagee_core::fuel::open_table_extend(count))
                .map_err(|e| self.locate(e, Some(pc)))?;
        }
        let mut done = 0usize;
        if start >= 1 && count > 0 {
            let idx0 = (start - 1) as usize;
            let marking = self.heap.phase == crate::heap::Phase::Marking;
            let (written, _fuel_cost) = self
                .heap
                .tables
                .get_mut(id)
                .fast_set_dense_array(idx0, &self.stack[t + 1..t + 1 + count]);
            done = written;
            if done > 0 && marking {
                for i in 0..done {
                    self.heap.barrier(self.stack[t + 1 + i]);
                }
            }
        }
        for i in done..count {
            let key = SlotVal::number((start as usize + i) as f64);
            let value = self.stack[t + 1 + i];
            self.retry_oom_roots(&[SlotVal::table(id), value], |vm| {
                vm.heap.raw_set_budgeted(id, key, value)
            })
            .map_err(|e| self.locate(e, Some(pc)))?;
        }
        self.restore_frame_top()
            .map_err(|e| self.locate(e, Some(pc)))
    }

    #[inline(never)]
    fn exec_vararg(&mut self, base: usize, pc: usize, a: u8, count: u8) -> Result<(), LuaError> {
        let (start, available) = self.frames.last().expect("a running frame").varargs;
        let a = base + usize::from(a);
        let wanted = if count == 0 {
            available
        } else {
            usize::from(count) - 1
        };
        self.charge_fuel((wanted / VALUES_PER_FUEL) as u64)
            .map_err(|e| self.locate(e, Some(pc)))?;
        if a + wanted > self.stack.len() {
            self.set_stack(a + wanted)
                .map_err(|e| self.locate(e, Some(pc)))?;
        }
        for i in 0..wanted {
            self.stack[a + i] = if i < available {
                self.stack[start + i]
            } else {
                SlotVal::NIL
            };
        }
        if count == 0 {
            self.top = a + wanted;
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn exec_for_prep_slow(&mut self, pc: usize, a: usize) -> Result<(f64, f64, f64), LuaError> {
        let (v0, v1, v2) = (self.stack[a], self.stack[a + 1], self.stack[a + 2]);
        let start = self
            .coerce_number(v0)
            .map_err(|e| self.locate(e, Some(pc)))?;
        let limit = self
            .coerce_number(v1)
            .map_err(|e| self.locate(e, Some(pc)))?;
        let step = self
            .coerce_number(v2)
            .map_err(|e| self.locate(e, Some(pc)))?;
        let (Some(start), Some(limit), Some(step)) = (start, limit, step) else {
            let message = if start.is_none() {
                "'for' initial value must be a number"
            } else if limit.is_none() {
                "'for' limit must be a number"
            } else {
                "'for' step must be a number"
            };
            let error = self.error(message);
            return Err(self.locate(error, Some(pc)));
        };
        Ok((start, limit, step))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn exec_set_table_slow(
        &mut self,
        proto: &Proto,
        pc: usize,
        object: SlotVal,
        key: SlotVal,
        value: SlotVal,
        table: u8,
    ) -> Result<CallStep, LuaError> {
        if let Some(t) = object.as_table()
            && self.heap.table(t).metatable.is_none()
        {
            if key.is_nil() {
                let err = self.error("table index is nil");
                return Err(self.locate(err, Some(pc)));
            }
            if key.is_nan() {
                let err = self.error("table index is NaN");
                return Err(self.locate(err, Some(pc)));
            }
            let had_gc = self.heap.has_any_gc;
            let had_weak_v = self.heap.has_any_weak_values;
            self.retry_oom_roots(&[SlotVal::table(t), key, value], |vm| {
                vm.heap.raw_set_budgeted(t, key, value)
            })
            .map_err(|e| self.locate(e, Some(pc)))?;
            if (!had_gc && self.heap.has_any_gc) || (!had_weak_v && self.heap.has_any_weak_values) {
                self.on_first_gc_or_weak_value();
            }
            Ok(CallStep::Done)
        } else {
            self.set_index_named_cont(proto, pc, object, key, value, table)
        }
    }

    #[cold]
    #[inline(never)]
    fn resolve_non_function_call(
        &mut self,
        proto: &Proto,
        pc: usize,
        slot: usize,
        count: usize,
        reg: u8,
    ) -> Result<(LocalHandle, usize), LuaError> {
        self.stack.truncate(slot + 1 + count);
        match self.callable(slot, count) {
            Ok(res) => Ok(res),
            Err(error) => {
                let error = self.name_error(error, proto, pc - 1, reg);
                Err(self.locate(error, Some(pc)))
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn exec_foreach_call_slow(
        &mut self,
        proto: &Proto,
        pc: usize,
        base: usize,
        a: u8,
        results: u8,
        host_cache: Option<&mut HostCache>,
    ) -> Result<CallStep, LuaError> {
        let slot = base + usize::from(a);
        let call_slot = slot + 3;
        self.stack[call_slot] = self.stack[slot];
        self.stack[call_slot + 1] = self.stack[slot + 1];
        self.stack[call_slot + 2] = self.stack[slot + 2];
        save_pc!(self, pc);
        let (function, count) = match self.stack[call_slot].as_function() {
            Some(f) => (f, 2),
            None => self.resolve_non_function_call(proto, pc, call_slot, 2, a)?,
        };
        let want = i32::from(results);
        let site = CallSite::Call { register: a };
        match self.heap.functions.get(function) {
            Function::Lua { .. } => {
                self.push_frame(function, call_slot, count, want, 0, None)
                    .map_err(|e| self.locate(e, Some(pc)))?;
                Ok(CallStep::Frame)
            }
            Function::Native {
                function: NativeFn::Resumable(builtin),
                ..
            } => {
                let builtin = *builtin;
                self.start_resumable_builtin(builtin, call_slot, count, want, site)
                    .map_err(|e| self.locate(e, Some(pc)))
            }
            Function::Native {
                function: NativeFn::Builtin(f) | NativeFn::Fast(_, f),
                ..
            } => {
                let f = *f;
                let yielded = self
                    .call_builtin_op(f, call_slot, count, want, site)
                    .map_err(|e| self.locate(e, Some(pc)))?;
                if yielded {
                    let fuel = self.heap.fuel.left;
                    let _ = self.suspend_yield(call_slot, want, fuel);
                    Ok(CallStep::Yielded)
                } else {
                    Ok(CallStep::Done)
                }
            }
            Function::Native { .. } => {
                let yielded = self
                    .call_host_op(function, call_slot, count, want, site, host_cache)
                    .map_err(|e| self.locate(e, Some(pc)))?;
                if yielded {
                    let fuel = self.heap.fuel.left;
                    let _ = self.suspend_yield(call_slot, want, fuel);
                    Ok(CallStep::Yielded)
                } else {
                    Ok(CallStep::Done)
                }
            }
        }
    }

    #[inline(never)]
    fn exec_tail_call(
        &mut self,
        proto: &Proto,
        pc: usize,
        base: usize,
        func: u8,
        args: u8,
        host_cache: Option<&mut HostCache>,
    ) -> Result<ReturnStep, LuaError> {
        let slot = base + usize::from(func);
        let count = if args == 0 {
            self.top - slot - 1
        } else {
            usize::from(args) - 1
        };
        save_pc!(self, pc);
        let (function, count) = match self.stack[slot].as_function() {
            Some(f) => (f, count),
            None => self.resolve_non_function_call(proto, pc, slot, count, func)?,
        };
        match self.heap.functions.get(function) {
            Function::Lua { .. } => {
                let frame_slot = self.frames.last().expect("a running frame").slot;
                self.stack.copy_within(slot..slot + 1 + count, frame_slot);
                self.stack.truncate(frame_slot + 1 + count);
                let caller = self.frames.pop().expect("a running frame");
                let push_res = {
                    let mut vm = self.oom_root_guard(&[SlotVal::function(caller.function)]);
                    vm.push_frame(
                        function,
                        frame_slot,
                        count,
                        caller.want,
                        caller.flags,
                        caller.metamethod,
                    )
                };
                if let Err(error) = push_res {
                    self.frames.push(caller);
                    return Err(self.locate(error, Some(pc)));
                }
                Ok(ReturnStep::Continue)
            }
            Function::Native {
                function: NativeFn::Resumable(builtin),
                ..
            } => {
                let builtin = *builtin;
                self.tail_call_resumable(builtin, slot, count, pc)
            }
            Function::Native { .. } => {
                self.stack.truncate(slot + 1 + count);
                let produced = match self.call_native_cached(
                    function,
                    slot,
                    count,
                    CallSite::Tail,
                    host_cache,
                ) {
                    Ok(produced) => produced,
                    Err(error) => return Err(self.locate_tail(error)),
                };
                if self.yielding {
                    let fuel = self.heap.fuel.left;
                    let _ = self.suspend_yield(slot, -1, fuel);
                    return Ok(ReturnStep::Yielded);
                }
                self.return_from_frame(slot, produced)
            }
        }
    }

    // --- dispatch loop ---------------------------------------------------------------------------------------

    /// The loop itself.
    pub(super) fn run(&mut self, cache: Option<&mut RunCache>) -> Result<Exec, LuaError> {
        let (mut proto_cache, mut host_cache) = match cache {
            Some(c) => (Some(&mut c.protos), Some(&mut c.hosts)),
            None => (None, None),
        };
        let mut fallback_proto: Option<Arc<Proto>> = None;
        let mut cur_func: Option<LocalHandle> = None;
        let mut frame_cache_epoch = self.frame_cache_epoch;
        let mut hot = HotFrame {
            func: self.globals,
            base: 0,
            pc: 0,
            fuel: 0,
            proto_slot: 0,
            proto_id: u32::MAX,
            frame_env: self.globals,
            uv_inline: [SlotVal::NIL; 4],
        };
        let mut fuel = self.heap.fuel.left;
        let mut need_gc = self.heap.gc_alloc >= self.gc_threshold;
        macro_rules! synced {
            ($expr:expr) => {{
                self.heap.fuel.left = fuel;
                let _r = $expr;
                fuel = self.heap.fuel.left;
                need_gc = self.heap.gc_alloc >= self.gc_threshold;
                _r
            }};
        }
        macro_rules! loc {
            ($expr:expr, $pc:expr) => {{
                self.heap.fuel.left = fuel;
                match $expr {
                    Ok(value) => {
                        fuel = self.heap.fuel.left;
                        need_gc = self.heap.gc_alloc >= self.gc_threshold;
                        value
                    }
                    Err(error) => return Err(self.locate(error, Some($pc))),
                }
            }};
        }
        'frame: loop {
            let (mut frame_func, mut base, mut pc) = {
                let frame = self.frames.last().expect("a running frame");
                (frame.function, frame.base, frame.pc)
            };
            if cur_func != Some(frame_func) || frame_cache_epoch != self.frame_cache_epoch {
                cur_func = Some(frame_func);
                frame_cache_epoch = self.frame_cache_epoch;
                let (pid, env_h) = {
                    let Function::Lua {
                        proto: next_proto,
                        upvalues: next_upvalues,
                        env,
                    } = self.heap.functions.get(frame_func)
                    else {
                        unreachable!("a Lua frame")
                    };
                    fill_uv_inline(&mut hot.uv_inline, next_upvalues, next_proto, &self.heap);
                    if let Some(cache) = proto_cache.as_deref_mut() {
                        let slot = proto_cache_slot(next_proto);
                        if !matches!(&cache[slot], Some(cached) if Arc::ptr_eq(cached, next_proto))
                        {
                            RunCache::store_proto(&mut cache[slot], next_proto);
                        }
                        hot.proto_slot = slot;
                    } else if !matches!(&fallback_proto, Some(cached) if Arc::ptr_eq(cached, next_proto))
                    {
                        RunCache::store_proto(&mut fallback_proto, next_proto);
                    }
                    (next_proto.pool_id.load(Ordering::Relaxed), *env)
                };
                hot.frame_env = env_h;
                hot.proto_id = if pid == u32::MAX {
                    self.register_function_protos(frame_func)
                } else {
                    pid
                };
            }
            hot.func = frame_func;
            hot.base = base;
            let mut proto: &Proto = if let Some(cache) = proto_cache.as_deref() {
                cache[hot.proto_slot].as_deref().expect("cached proto")
            } else {
                fallback_proto.as_deref().expect("fallback proto")
            };
            let mut code = &proto.code[..];
            macro_rules! meta_step {
                ($expr:expr) => {{
                    match synced!($expr)? {
                        CallStep::Done => {}
                        CallStep::Frame => continue 'frame,
                        CallStep::Yielded => {
                            self.heap.fuel.left = fuel;
                            return Ok(Exec::Yielded);
                        }
                    }
                }};
            }
            loop {
                if frame_cache_epoch != self.frame_cache_epoch {
                    save_pc!(self, pc);
                    continue 'frame;
                }
                let hot_mode = self.heap.hot_arena_mode();
                let can_hot = !need_gc
                    && !self.gc_requested
                    && self.gc_stress == super::GcStress::Off
                    && self.heap.phase == crate::heap::Phase::Idle
                    && hot_mode != crate::heap::HotArenaMode::HasTail
                    && code[pc].op() < OP_HOT_END;
                if can_hot {
                    hot.pc = pc;
                    hot.fuel = fuel;
                    let ctx = HotCtx {
                        index_name: self.names.index,
                        quiet: self.table_reads.is_none(),
                        mode_name: self.names.mode,
                        ipairs_fn: self.ipairs_fn,
                        next_fn: self.next_fn,
                        call_depth: (self.limits.call_depth as usize)
                            .saturating_sub(self.resumed_depth),
                        conts_len: self.conts.len(),
                        math_mode: self.limits.math_mode,
                        can_fast_builtin: self.native_depth < super::MAX_NATIVE_DEPTH,
                    };
                    if hot_mode == crate::heap::HotArenaMode::AllFlat {
                        run_hot_loop::<true>(
                            &self.proto_pool,
                            &mut self.heap,
                            &mut self.stack,
                            &mut self.frames,
                            &mut self.top,
                            ctx,
                            &mut hot,
                        );
                    } else {
                        run_hot_loop::<false>(
                            &self.proto_pool,
                            &mut self.heap,
                            &mut self.stack,
                            &mut self.frames,
                            &mut self.top,
                            ctx,
                            &mut hot,
                        );
                    }
                    pc = hot.pc;
                    fuel = hot.fuel;
                    if hot.base != base || hot.func != frame_func {
                        base = hot.base;
                        if hot.func != frame_func {
                            cur_func = Some(hot.func);
                            frame_func = hot.func;
                            let next_proto = self.proto_pool[hot.proto_id as usize]
                                .as_ref()
                                .expect("registered proto");
                            if let Some(cache) = proto_cache.as_deref_mut() {
                                let slot = proto_cache_slot(next_proto);
                                if !matches!(&cache[slot], Some(cached) if Arc::ptr_eq(cached, next_proto))
                                {
                                    RunCache::store_proto(&mut cache[slot], next_proto);
                                }
                                hot.proto_slot = slot;
                            } else if !matches!(&fallback_proto, Some(cached) if Arc::ptr_eq(cached, next_proto))
                            {
                                RunCache::store_proto(&mut fallback_proto, next_proto);
                            }
                        }
                    }
                    proto = if let Some(cache) = proto_cache.as_deref() {
                        cache[hot.proto_slot].as_deref().expect("cached proto")
                    } else {
                        fallback_proto.as_deref().expect("fallback proto")
                    };
                    code = &proto.code[..];
                }
                if need_gc {
                    self.heap.fuel.left = fuel;
                    need_gc = self.check_gc_point(code, pc)?;
                    fuel = self.heap.fuel.left;
                    if frame_cache_epoch != self.frame_cache_epoch {
                        let Function::Lua {
                            env,
                            upvalues,
                            proto,
                        } = self.heap.functions.get(frame_func)
                        else {
                            unreachable!("a Lua frame");
                        };
                        hot.frame_env = *env;
                        fill_uv_inline(&mut hot.uv_inline, upvalues, proto, &self.heap);
                        frame_cache_epoch = self.frame_cache_epoch;
                    }
                }
                let op = code[pc];
                pc += 1;
                match op.op() {
                    OP_FUEL => {
                        let cost = u64::from(op.u24());
                        if fuel < cost {
                            return Err(self.out_of_fuel_at(pc - 1));
                        }
                        fuel -= cost;
                    }
                    OP_FUEL_LONG => {
                        let cost = u64::from(code[pc].raw());
                        pc += 1;
                        if fuel < cost {
                            return Err(self.out_of_fuel_at(pc - 2));
                        }
                        fuel -= cost;
                    }
                    OP_MOVE => {
                        self.stack[base + usize::from(op.a())] =
                            self.stack[base + usize::from(op.b())]
                    }
                    OP_LOADK => {
                        self.stack[base + usize::from(op.a())] =
                            proto.constants[usize::from(op.d())]
                    }
                    OP_LOADK_LONG => {
                        let k = code[pc].raw();
                        pc += 1;
                        self.stack[base + usize::from(op.a())] = proto.constants[k as usize];
                    }
                    OP_LOADBOOL => {
                        self.stack[base + usize::from(op.a())] = SlotVal::boolean(op.b() != 0);
                        if op.c() != 0 {
                            pc += 1;
                        }
                    }
                    OP_LOADNIL => {
                        let a = base + usize::from(op.a());
                        self.stack[a..=a + usize::from(op.b())].fill(SlotVal::NIL);
                    }
                    OP_NEWCELL => synced!(self.exec_new_cell(base, pc, op.a()))?,
                    OP_GETCELL => {
                        let Some(cell) = self.stack[base + usize::from(op.b())].as_cell() else {
                            unreachable!("a cell register")
                        };
                        self.stack[base + usize::from(op.a())] = *self.heap.cells.get(cell);
                    }
                    OP_SETCELL => {
                        let Some(cell) = self.stack[base + usize::from(op.a())].as_cell() else {
                            unreachable!("a cell register")
                        };
                        self.heap
                            .set_cell(cell, self.stack[base + usize::from(op.b())]);
                    }
                    OP_GETUPVAL => {
                        let idx = usize::from(op.b());
                        let uv = if idx < 4 {
                            hot.uv_inline[idx]
                        } else {
                            self.frame_upvalues(frame_func)[idx]
                        };
                        let Some(cell) = uv.as_cell() else {
                            unreachable!("a cell upvalue")
                        };
                        self.stack[base + usize::from(op.a())] = *self.heap.cells.get(cell);
                    }
                    OP_GETUPVAL_VAL => {
                        let idx = usize::from(op.b());
                        let val = if idx < 4 {
                            hot.uv_inline[idx]
                        } else {
                            captured_value(&self.heap, self.frame_upvalues(frame_func)[idx])
                        };
                        self.stack[base + usize::from(op.a())] = val;
                    }
                    OP_SETUPVAL => {
                        let idx = usize::from(op.a());
                        let uv = if idx < 4 {
                            hot.uv_inline[idx]
                        } else {
                            self.frame_upvalues(frame_func)[idx]
                        };
                        let Some(cell) = uv.as_cell() else {
                            unreachable!("a cell upvalue")
                        };
                        self.heap
                            .set_cell(cell, self.stack[base + usize::from(op.b())]);
                    }
                    OP_GETGLOBAL => {
                        let a = op.a();
                        let site_idx = usize::from(op.d());
                        if let Some(value) = self.try_get_field_fast(proto, hot.frame_env, site_idx)
                        {
                            self.stack[base + usize::from(a)] = value;
                        } else {
                            meta_step!(self.get_field_miss_cont(
                                proto,
                                pc,
                                hot.frame_env,
                                site_idx,
                                a,
                                None,
                            ));
                        }
                    }
                    OP_GETGLOBAL_LONG => {
                        let a = op.a();
                        let k = code[pc].raw();
                        pc += 1;
                        let key = proto.constants[k as usize];
                        let value = self.heap.raw_get(hot.frame_env, key);
                        if !value.is_nil() {
                            self.stack[base + usize::from(a)] = value;
                        } else {
                            meta_step!(self.get_table_miss_cont(hot.frame_env, key, pc, a, None));
                        }
                    }
                    OP_SETGLOBAL => {
                        let site_idx = usize::from(op.d());
                        let key = SlotVal::string(proto.sites[site_idx].key);
                        let value = self.stack[base + usize::from(op.a())];
                        if !self.try_set_field_fast(proto, hot.frame_env, value, site_idx, true) {
                            meta_step!(self.set_table_slow_cont(
                                hot.frame_env,
                                key,
                                value,
                                pc,
                                Some((proto, site_idx)),
                            ));
                        }
                    }
                    OP_SETGLOBAL_LONG => {
                        let k = code[pc].raw();
                        pc += 1;
                        let key = proto.constants[k as usize];
                        let value = self.stack[base + usize::from(op.a())];
                        meta_step!(self.set_table_slow_cont(hot.frame_env, key, value, pc, None));
                    }
                    OP_GETUPVAL_FIELD | OP_GETUPVAL_FIELD_LONG => {
                        let a = op.a();
                        let upvalue = op.b();
                        let site_idx = if op.op() == OP_GETUPVAL_FIELD {
                            usize::from(op.c())
                        } else {
                            let s = code[pc].raw() as usize;
                            pc += 1;
                            s
                        };
                        let idx = usize::from(upvalue);
                        let object = if idx < 4 {
                            hot.uv_inline[idx]
                        } else {
                            captured_value(&self.heap, self.frame_upvalues(frame_func)[idx])
                        };
                        let key = SlotVal::string(proto.sites[site_idx].key);
                        if let Some(t) = object.as_table() {
                            if let Some(value) = self.try_get_field_fast(proto, t, site_idx) {
                                self.stack[base + usize::from(a)] = value;
                            } else {
                                meta_step!(
                                    self.get_field_miss_cont(proto, pc, t, site_idx, a, None,)
                                );
                            }
                        } else {
                            meta_step!(
                                self.index_upvalue_cont(proto, pc, object, key, upvalue, a,)
                            );
                        }
                    }
                    OP_GETFIELD | OP_GETFIELD_LONG => {
                        let a = op.a();
                        let table = op.b();
                        let site_idx = if op.op() == OP_GETFIELD {
                            usize::from(op.c())
                        } else {
                            let s = code[pc].raw() as usize;
                            pc += 1;
                            s
                        };
                        let object = self.stack[base + usize::from(table)];
                        let key = SlotVal::string(proto.sites[site_idx].key);
                        if let Some(t) = object.as_table() {
                            if let Some(value) = self.try_get_field_fast(proto, t, site_idx) {
                                self.stack[base + usize::from(a)] = value;
                            } else {
                                meta_step!(
                                    self.get_field_miss_cont(proto, pc, t, site_idx, a, None,)
                                );
                            }
                        } else if let Some(u) = object.as_userdata() {
                            if let Some(value) =
                                self.try_get_userdata_field_fast(proto, u, site_idx)
                            {
                                loc!(self.charge_fuel(1), pc);
                                self.stack[base + usize::from(a)] = value;
                            } else {
                                meta_step!(
                                    self.index_named_cont(proto, pc, object, key, table, a, None,)
                                );
                            }
                        } else {
                            meta_step!(
                                self.index_named_cont(proto, pc, object, key, table, a, None,)
                            );
                        }
                    }
                    OP_SETFIELD | OP_SETFIELD_LONG => {
                        let table = op.a();
                        let val_reg = op.b();
                        let site_idx = if op.op() == OP_SETFIELD {
                            usize::from(op.c())
                        } else {
                            let s = code[pc].raw() as usize;
                            pc += 1;
                            s
                        };
                        let object = self.stack[base + usize::from(table)];
                        let key = SlotVal::string(proto.sites[site_idx].key);
                        let value = self.stack[base + usize::from(val_reg)];
                        if let Some(t) = object.as_table() {
                            if !self.try_set_field_fast(proto, t, value, site_idx, true) {
                                meta_step!(self.set_table_slow_cont(
                                    t,
                                    key,
                                    value,
                                    pc,
                                    Some((proto, site_idx)),
                                ));
                            }
                        } else {
                            meta_step!(
                                self.set_index_named_cont(proto, pc, object, key, value, table,)
                            );
                        }
                    }
                    OP_SELFFIELD | OP_SELFFIELD_LONG => {
                        let a = op.a();
                        let object = op.b();
                        let site_idx = if op.op() == OP_SELFFIELD {
                            usize::from(op.c())
                        } else {
                            let s = code[pc].raw() as usize;
                            pc += 1;
                            s
                        };
                        let receiver = self.stack[base + usize::from(object)];
                        let key = SlotVal::string(proto.sites[site_idx].key);
                        if let Some(t) = receiver.as_table() {
                            if let Some(method) = self.try_get_field_fast(proto, t, site_idx) {
                                self.stack[base + usize::from(a) + 1] = receiver;
                                self.stack[base + usize::from(a)] = method;
                            } else {
                                meta_step!(self.get_field_miss_cont(
                                    proto,
                                    pc,
                                    t,
                                    site_idx,
                                    a,
                                    Some(receiver),
                                ));
                            }
                        } else if let Some(u) = receiver.as_userdata() {
                            if let Some(method) =
                                self.try_get_userdata_field_fast(proto, u, site_idx)
                            {
                                loc!(self.charge_fuel(1), pc);
                                self.stack[base + usize::from(a) + 1] = receiver;
                                self.stack[base + usize::from(a)] = method;
                            } else {
                                meta_step!(self.index_named_cont(
                                    proto,
                                    pc,
                                    receiver,
                                    key,
                                    object,
                                    a,
                                    Some(receiver),
                                ));
                            }
                        } else {
                            meta_step!(self.index_named_cont(
                                proto,
                                pc,
                                receiver,
                                key,
                                object,
                                a,
                                Some(receiver),
                            ));
                        }
                    }
                    OP_GETTABLE_R | OP_GETTABLE_K | OP_GETTABLE_AUX => {
                        let a = op.a();
                        let table = op.b();
                        let key = match op.op() {
                            OP_GETTABLE_R => self.stack[base + usize::from(op.c())],
                            OP_GETTABLE_K => proto.constants[usize::from(op.c())],
                            _ => {
                                let k = Rk(code[pc].raw() as u16);
                                pc += 1;
                                self.rk(proto, base, k)
                            }
                        };
                        let object = self.stack[base + usize::from(table)];
                        if let Some(t) = object.as_table() {
                            if let Some(n) = key.as_number() {
                                if let Some(idx) = number::to_array_index(n) {
                                    if let Some(&val) = self.heap.tables.get(t).array().get(idx) {
                                        if !val.is_nil() {
                                            self.stack[base + usize::from(a)] = val;
                                            continue;
                                        }
                                    }
                                }
                            }
                            let value = self.heap.raw_get(t, key);
                            if !value.is_nil() {
                                self.stack[base + usize::from(a)] = value;
                            } else {
                                meta_step!(self.get_table_miss_cont(t, key, pc, a, None));
                            }
                        } else {
                            meta_step!(
                                self.index_named_cont(proto, pc, object, key, table, a, None,)
                            );
                        }
                    }
                    OP_SETTABLE_RR | OP_SETTABLE_RK | OP_SETTABLE_KR | OP_SETTABLE_AUX => {
                        let table = op.a();
                        let (key, value) = match op.op() {
                            OP_SETTABLE_RR => (
                                self.stack[base + usize::from(op.b())],
                                self.stack[base + usize::from(op.c())],
                            ),
                            OP_SETTABLE_RK => (
                                self.stack[base + usize::from(op.b())],
                                proto.constants[usize::from(op.c())],
                            ),
                            OP_SETTABLE_KR => (
                                proto.constants[usize::from(op.b())],
                                self.stack[base + usize::from(op.c())],
                            ),
                            _ => {
                                let aux = code[pc].raw();
                                pc += 1;
                                (
                                    self.rk(proto, base, Rk((aux & 0xffff) as u16)),
                                    self.rk(proto, base, Rk((aux >> 16) as u16)),
                                )
                            }
                        };
                        let object = self.stack[base + usize::from(table)];
                        if let (Some(t), Some(n)) = (object.as_table(), key.as_number()) {
                            if let Some(idx) = number::to_array_index(n) {
                                let tbl = self.heap.tables.get_mut(t);
                                let has_meta = tbl.metatable.is_some();
                                if let Some(slot) = tbl.array_mut().get_mut(idx) {
                                    if !has_meta || !slot.is_nil() {
                                        *slot = value;
                                        self.heap.barrier(value);
                                        if self.heap.phase == crate::heap::Phase::Marking
                                            && has_meta
                                            && self.heap.weak_mode(t)
                                                != crate::table::WeakMode::Strong
                                        {
                                            self.heap.weak_dirty = true;
                                        }
                                        continue;
                                    }
                                } else if !has_meta
                                    && !value.is_nil()
                                    && tbl.try_append_fast(idx, value)
                                {
                                    self.heap.barrier(value);
                                    continue;
                                }
                            }
                        }
                        meta_step!(self.exec_set_table_slow(proto, pc, object, key, value, table));
                    }
                    OP_NEWTABLE | OP_NEWTABLE_LONG => {
                        let (array, hash) = if op.op() == OP_NEWTABLE {
                            (u16::from(op.b()), u16::from(op.c()))
                        } else {
                            let aux = code[pc].raw();
                            pc += 1;
                            ((aux & 0xffff) as u16, (aux >> 16) as u16)
                        };
                        synced!(self.exec_new_table(base, pc, op.a(), array, hash))?;
                    }
                    OP_DUPTABLE | OP_DUPTABLE_LONG => {
                        let template = if op.op() == OP_DUPTABLE {
                            u32::from(op.d())
                        } else {
                            let t = code[pc].raw();
                            pc += 1;
                            t
                        };
                        synced!(self.exec_dup_table(proto, base, pc, op.a(), template))?;
                    }
                    OP_SELFMETHOD_AUX => {
                        let aux = code[pc].raw();
                        pc += 1;
                        let a = op.a();
                        let object = op.b();
                        let receiver = self.stack[base + usize::from(object)];
                        let key = self.rk(proto, base, Rk(aux as u16));
                        meta_step!(self.index_named_cont(
                            proto,
                            pc,
                            receiver,
                            key,
                            object,
                            a,
                            Some(receiver),
                        ));
                    }
                    OP_ADD_RR | OP_ADD_RK | OP_ADD_KR | OP_SUB_RR | OP_SUB_RK | OP_SUB_KR
                    | OP_MUL_RR | OP_MUL_RK | OP_MUL_KR | OP_DIV_RR | OP_DIV_RK | OP_DIV_KR
                    | OP_MOD_RR | OP_MOD_RK | OP_ARITH_AUX => {
                        let a = op.a();
                        let (arith_op, b, c) = match op.op() {
                            OP_ADD_RR => {
                                (ArithOp::Add, Rk(u16::from(op.b())), Rk(u16::from(op.c())))
                            }
                            OP_ADD_RK => (
                                ArithOp::Add,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            OP_ADD_KR => (
                                ArithOp::Add,
                                Rk(Rk::CONSTANT + u16::from(op.b())),
                                Rk(u16::from(op.c())),
                            ),
                            OP_SUB_RR => {
                                (ArithOp::Sub, Rk(u16::from(op.b())), Rk(u16::from(op.c())))
                            }
                            OP_SUB_RK => (
                                ArithOp::Sub,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            OP_SUB_KR => (
                                ArithOp::Sub,
                                Rk(Rk::CONSTANT + u16::from(op.b())),
                                Rk(u16::from(op.c())),
                            ),
                            OP_MUL_RR => {
                                (ArithOp::Mul, Rk(u16::from(op.b())), Rk(u16::from(op.c())))
                            }
                            OP_MUL_RK => (
                                ArithOp::Mul,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            OP_MUL_KR => (
                                ArithOp::Mul,
                                Rk(Rk::CONSTANT + u16::from(op.b())),
                                Rk(u16::from(op.c())),
                            ),
                            OP_DIV_RR => {
                                (ArithOp::Div, Rk(u16::from(op.b())), Rk(u16::from(op.c())))
                            }
                            OP_DIV_RK => (
                                ArithOp::Div,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            OP_DIV_KR => (
                                ArithOp::Div,
                                Rk(Rk::CONSTANT + u16::from(op.b())),
                                Rk(u16::from(op.c())),
                            ),
                            OP_MOD_RR => {
                                (ArithOp::Mod, Rk(u16::from(op.b())), Rk(u16::from(op.c())))
                            }
                            OP_MOD_RK => (
                                ArithOp::Mod,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            _ => {
                                let aux = code[pc].raw();
                                pc += 1;
                                (
                                    ArithOp::from_u8(op.b()),
                                    Rk((aux & 0xffff) as u16),
                                    Rk((aux >> 16) as u16),
                                )
                            }
                        };
                        let x = self.rk(proto, base, b);
                        let y = self.rk(proto, base, c);
                        if x.is_number() && y.is_number() {
                            self.stack[base + usize::from(a)] =
                                SlotVal::canonical_number(self.arith_numbers(
                                    arith_op,
                                    x.as_f64_unchecked(),
                                    y.as_f64_unchecked(),
                                ));
                        } else {
                            meta_step!(self.arith_slow_cont(
                                proto,
                                pc,
                                arith_op,
                                a,
                                (b, c),
                                (x, y),
                            ));
                        }
                    }
                    OP_NEG => {
                        let a = op.a();
                        let b = op.b();
                        let val = self.stack[base + usize::from(b)];
                        if let Some(x) = val.as_number() {
                            self.stack[base + usize::from(a)] = SlotVal::number(number::neg(x));
                        } else {
                            meta_step!(self.negate_slow_cont(proto, pc, a, b, val));
                        }
                    }
                    OP_NOT => {
                        self.stack[base + usize::from(op.a())] =
                            SlotVal::boolean(!self.stack[base + usize::from(op.b())].is_truthy());
                    }
                    OP_LEN => {
                        let a = op.a();
                        let b = op.b();
                        let val = self.stack[base + usize::from(b)];
                        if let Some(t) = val.as_table() {
                            self.stack[base + usize::from(a)] =
                                SlotVal::number(self.heap.table(t).border() as f64);
                        } else if let Some(s) = val.as_string() {
                            self.stack[base + usize::from(a)] =
                                SlotVal::number(self.heap.string(s).len() as f64);
                        } else {
                            meta_step!(self.length_slow_cont(proto, pc, a, b, val));
                        }
                    }
                    OP_CONCAT => {
                        save_pc!(self, pc);
                        let last = op.c();
                        let accumulated = self.stack[base + usize::from(last)];
                        meta_step!(self.concat_step_cont(op.a(), op.b(), last, accumulated));
                    }
                    OP_JUMP => pc = pc.wrapping_add_signed(op.sbx24() as isize),
                    OP_EQ_RR | OP_EQ_RK | OP_LT_RR | OP_LT_RK | OP_LT_KR | OP_LE_RR | OP_LE_RK
                    | OP_LE_KR | OP_CMP_AUX => {
                        let flags = op.a();
                        let (kind, b, c) = match op.op() {
                            OP_EQ_RR => (CMP_EQ, Rk(u16::from(op.b())), Rk(u16::from(op.c()))),
                            OP_EQ_RK => (
                                CMP_EQ,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            OP_LT_RR => (CMP_LT, Rk(u16::from(op.b())), Rk(u16::from(op.c()))),
                            OP_LT_RK => (
                                CMP_LT,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            OP_LT_KR => (
                                CMP_LT,
                                Rk(Rk::CONSTANT + u16::from(op.b())),
                                Rk(u16::from(op.c())),
                            ),
                            OP_LE_RR => (2u8, Rk(u16::from(op.b())), Rk(u16::from(op.c()))),
                            OP_LE_RK => (
                                2u8,
                                Rk(u16::from(op.b())),
                                Rk(Rk::CONSTANT + u16::from(op.c())),
                            ),
                            OP_LE_KR => (
                                2u8,
                                Rk(Rk::CONSTANT + u16::from(op.b())),
                                Rk(u16::from(op.c())),
                            ),
                            _ => {
                                let aux = code[pc].raw();
                                pc += 1;
                                (op.b(), Rk((aux & 0xffff) as u16), Rk((aux >> 16) as u16))
                            }
                        };
                        let x = self.rk(proto, base, b);
                        let y = self.rk(proto, base, c);
                        let result = match kind {
                            CMP_EQ => {
                                if let (Some(sa), Some(sb)) = (x.as_string(), y.as_string()) {
                                    let cost = luagee_core::fuel::string_long_eq(
                                        self.heap.string(sa).len(),
                                        self.heap.string(sb).len(),
                                    );
                                    if cost > 0 {
                                        if fuel < cost {
                                            return Err(self.out_of_fuel_at(pc - 1));
                                        }
                                        fuel -= cost;
                                    }
                                }
                                if x == y {
                                    true
                                } else if (x.is_table() && y.is_table())
                                    || (x.as_userdata().is_some() && y.as_userdata().is_some())
                                {
                                    match synced!(self.eq_slow_cont(pc, x, y))? {
                                        None => false,
                                        Some(CallStep::Done) => {
                                            pc = self.frames.last().expect("a running frame").pc;
                                            continue;
                                        }
                                        Some(CallStep::Frame) => continue 'frame,
                                        Some(CallStep::Yielded) => {
                                            self.heap.fuel.left = fuel;
                                            return Ok(Exec::Yielded);
                                        }
                                    }
                                } else {
                                    false
                                }
                            }
                            CMP_LT => {
                                if x.is_number() && y.is_number() {
                                    x.as_f64_unchecked() < y.as_f64_unchecked()
                                } else {
                                    match synced!(self.lt_slow_cont(pc, x, y))? {
                                        Ok(v) => v,
                                        Err(CallStep::Done) => {
                                            pc = self.frames.last().expect("a running frame").pc;
                                            continue;
                                        }
                                        Err(CallStep::Frame) => continue 'frame,
                                        Err(CallStep::Yielded) => {
                                            self.heap.fuel.left = fuel;
                                            return Ok(Exec::Yielded);
                                        }
                                    }
                                }
                            }
                            _ => {
                                if x.is_number() && y.is_number() {
                                    x.as_f64_unchecked() <= y.as_f64_unchecked()
                                } else {
                                    match synced!(self.le_slow_cont(pc, x, y))? {
                                        Ok(v) => v,
                                        Err(CallStep::Done) => {
                                            pc = self.frames.last().expect("a running frame").pc;
                                            continue;
                                        }
                                        Err(CallStep::Frame) => continue 'frame,
                                        Err(CallStep::Yielded) => {
                                            self.heap.fuel.left = fuel;
                                            return Ok(Exec::Yielded);
                                        }
                                    }
                                }
                            }
                        };
                        if flags & 2 != 0 {
                            self.stack[base + usize::from(b.0)] = SlotVal::NIL;
                        }
                        if flags & 4 != 0 {
                            self.stack[base + usize::from(c.0)] = SlotVal::NIL;
                        }
                        pc = Self::follow_jump(code, pc, result == ((flags & 1) != 0));
                    }
                    OP_TEST => {
                        let flags = op.b();
                        let slot = &mut self.stack[base + usize::from(op.a())];
                        let truthy = slot.is_truthy();
                        if flags & 2 != 0 {
                            *slot = SlotVal::NIL;
                        }
                        pc = Self::follow_jump(code, pc, truthy == ((flags & 1) != 0));
                    }
                    OP_CALL => {
                        let func = op.a();
                        let args = op.b();
                        let results = op.c();
                        let slot = base + usize::from(func);
                        let count = if args == 0 {
                            self.top - slot - 1
                        } else {
                            usize::from(args) - 1
                        };
                        save_pc!(self, pc);
                        let (function, count) = match self.stack[slot].as_function() {
                            Some(f) => (f, count),
                            None => {
                                self.heap.fuel.left = fuel;
                                let resolved =
                                    self.resolve_non_function_call(proto, pc, slot, count, func)?;
                                fuel = self.heap.fuel.left;
                                resolved
                            }
                        };
                        let want = i32::from(results) - 1;
                        match self.heap.functions.get(function) {
                            Function::Lua { .. } => {
                                loc!(self.push_frame(function, slot, count, want, 0, None), pc);
                                continue 'frame;
                            }
                            Function::Native {
                                function: NativeFn::Builtin(f) | NativeFn::Fast(_, f),
                                ..
                            } => {
                                let f = *f;
                                let site = CallSite::Call { register: func };
                                if loc!(self.call_builtin_op(f, slot, count, want, site), pc) {
                                    return Ok(self.suspend_yield(slot, want, fuel));
                                }
                            }
                            Function::Native {
                                function: NativeFn::Resumable(builtin),
                                ..
                            } => {
                                let builtin = *builtin;
                                let site = CallSite::Call { register: func };
                                match loc!(
                                    self.start_resumable_builtin(builtin, slot, count, want, site),
                                    pc
                                ) {
                                    CallStep::Frame => continue 'frame,
                                    CallStep::Yielded => {
                                        self.heap.fuel.left = fuel;
                                        return Ok(Exec::Yielded);
                                    }
                                    CallStep::Done => continue,
                                }
                            }
                            Function::Native { .. } => {
                                let site = CallSite::Call { register: func };
                                if loc!(
                                    self.call_host_op(
                                        function,
                                        slot,
                                        count,
                                        want,
                                        site,
                                        host_cache.as_deref_mut(),
                                    ),
                                    pc
                                ) {
                                    return Ok(self.suspend_yield(slot, want, fuel));
                                }
                            }
                        }
                    }
                    OP_TAILCALL => {
                        match synced!(self.exec_tail_call(
                            proto,
                            pc,
                            base,
                            op.a(),
                            op.b(),
                            host_cache.as_deref_mut(),
                        ))? {
                            ReturnStep::Continue => continue 'frame,
                            ReturnStep::Returned => {
                                self.heap.fuel.left = fuel;
                                return Ok(Exec::Returned);
                            }
                            ReturnStep::Yielded => {
                                self.heap.fuel.left = fuel;
                                return Ok(Exec::Yielded);
                            }
                        }
                    }
                    OP_RETURN => {
                        let first = base + usize::from(op.a());
                        let count = op.b();
                        let count = if count == 0 {
                            self.top - first
                        } else {
                            usize::from(count) - 1
                        };
                        let frame = *self.frames.last().expect("a running frame");
                        if count == 1 && frame.want == 1 && frame.flags == 0 {
                            self.frames.pop();
                            let value = self.stack[first];
                            self.stack[frame.slot] = value;
                            let caller = *self.frames.last().expect("a caller");
                            let caller_top = caller.base + usize::from(caller.registers);
                            if frame.slot + 1 < caller_top {
                                if self.stack.len() >= caller_top {
                                    self.stack[frame.slot + 1..caller_top].fill(SlotVal::NIL);
                                    self.stack.truncate(caller_top);
                                } else {
                                    self.stack.truncate(frame.slot + 1);
                                    loc!(self.set_stack(caller_top), pc);
                                }
                            } else {
                                self.stack.truncate(caller_top);
                            }
                            self.top = frame.slot + 1;
                            continue 'frame;
                        }
                        match synced!(self.return_from_frame(first, count))? {
                            ReturnStep::Continue => continue 'frame,
                            ReturnStep::Returned => {
                                self.heap.fuel.left = fuel;
                                return Ok(Exec::Returned);
                            }
                            ReturnStep::Yielded => {
                                self.heap.fuel.left = fuel;
                                return Ok(Exec::Yielded);
                            }
                        }
                    }
                    OP_FORPREP => {
                        let offset = code[pc].raw() as i32;
                        pc += 1;
                        let a = base + usize::from(op.a());
                        let (start, limit, step) = if self.stack[a].is_number()
                            && self.stack[a + 1].is_number()
                            && self.stack[a + 2].is_number()
                        {
                            (
                                self.stack[a].as_f64_unchecked(),
                                self.stack[a + 1].as_f64_unchecked(),
                                self.stack[a + 2].as_f64_unchecked(),
                            )
                        } else {
                            synced!(self.exec_for_prep_slow(pc, a))?
                        };
                        let s = &mut self.stack[a..a + 4];
                        s[0] = SlotVal::canonical_number(start);
                        s[1] = SlotVal::canonical_number(limit);
                        s[2] = SlotVal::canonical_number(step);
                        if number::for_in_range(start, limit, step) {
                            s[3] = SlotVal::canonical_number(start);
                        } else {
                            pc = pc.wrapping_add_signed(offset as isize);
                        }
                    }
                    OP_FORLOOP => {
                        let a = base + usize::from(op.a());
                        let s = &mut self.stack[a..a + 4];
                        debug_assert!(s[0].is_number() && s[1].is_number() && s[2].is_number());
                        let index = number::add(s[0].as_f64_unchecked(), s[2].as_f64_unchecked());
                        let limit = s[1].as_f64_unchecked();
                        let step = s[2].as_f64_unchecked();
                        s[0] = SlotVal::number(index);
                        if number::for_in_range(index, limit, step) {
                            s[3] = SlotVal::number(index);
                            pc -= usize::from(op.d());
                        }
                    }
                    OP_FORLOOP_LONG => {
                        let offset = code[pc].raw() as i32;
                        pc += 1;
                        let a = base + usize::from(op.a());
                        let s = &mut self.stack[a..a + 4];
                        debug_assert!(s[0].is_number() && s[1].is_number() && s[2].is_number());
                        let index = number::add(s[0].as_f64_unchecked(), s[2].as_f64_unchecked());
                        let limit = s[1].as_f64_unchecked();
                        let step = s[2].as_f64_unchecked();
                        s[0] = SlotVal::number(index);
                        if number::for_in_range(index, limit, step) {
                            s[3] = SlotVal::number(index);
                            pc = pc.wrapping_add_signed(offset as isize);
                        }
                    }
                    OP_FORLOOP1 => {
                        let a = base + usize::from(op.a());
                        let s = &mut self.stack[a..a + 4];
                        debug_assert!(s[0].is_number() && s[1].is_number());
                        let index = number::add(s[0].as_f64_unchecked(), 1.0);
                        let limit = s[1].as_f64_unchecked();
                        s[0] = SlotVal::number(index);
                        if index <= limit {
                            s[3] = SlotVal::number(index);
                            pc -= usize::from(op.d());
                        }
                    }
                    OP_FORLOOP1_LONG => {
                        let offset = code[pc].raw() as i32;
                        pc += 1;
                        let a = base + usize::from(op.a());
                        let s = &mut self.stack[a..a + 4];
                        debug_assert!(s[0].is_number() && s[1].is_number());
                        let index = number::add(s[0].as_f64_unchecked(), 1.0);
                        let limit = s[1].as_f64_unchecked();
                        s[0] = SlotVal::number(index);
                        if index <= limit {
                            s[3] = SlotVal::number(index);
                            pc = pc.wrapping_add_signed(offset as isize);
                        }
                    }
                    OP_FOREACH_CALL => {
                        meta_step!(self.exec_foreach_call_slow(
                            proto,
                            pc,
                            base,
                            op.a(),
                            op.b(),
                            host_cache.as_deref_mut(),
                        ));
                    }
                    OP_FOREACH_LOOP => {
                        let a = base + usize::from(op.a());
                        let control = self.stack[a + 3];
                        if !control.is_nil() {
                            self.stack[a + 2] = control;
                            pc -= usize::from(op.d());
                        }
                    }
                    OP_FOREACH_LOOP_LONG => {
                        let offset = code[pc].raw() as i32;
                        pc += 1;
                        let a = base + usize::from(op.a());
                        let control = self.stack[a + 3];
                        if !control.is_nil() {
                            self.stack[a + 2] = control;
                            pc = pc.wrapping_add_signed(offset as isize);
                        }
                    }
                    OP_SETLIST => {
                        synced!(self.exec_set_list(base, pc, op.a(), op.b(), u32::from(op.c()),))?;
                    }
                    OP_SETLIST_LONG => {
                        let start = code[pc].raw();
                        pc += 1;
                        synced!(self.exec_set_list(base, pc, op.a(), op.b(), start))?;
                    }
                    OP_CLOSURE => {
                        synced!(self.exec_closure(proto, base, pc, op.a(), u32::from(op.d())))?;
                    }
                    OP_CLOSURE_LONG => {
                        let index = code[pc].raw();
                        pc += 1;
                        synced!(self.exec_closure(proto, base, pc, op.a(), index))?;
                    }
                    OP_VARARG => {
                        synced!(self.exec_vararg(base, pc, op.a(), op.b()))?;
                    }
                    _ => unreachable!("unknown opcode {}", op.op()),
                }
            }
        }
    }

    // Closure construction does not reenter execution; its only caller `exec_closure` is `#[inline(never)]`.
    #[inline]
    fn create_closure(&mut self, base: usize, child: &Arc<Proto>) -> Result<LocalHandle, LuaError> {
        let captures = child.captures.len();
        let cap_fuel = luagee_core::fuel::closure_captures(captures);
        if cap_fuel > 0 {
            self.charge_fuel(cap_fuel)?;
        }
        let env = self.running_env();
        let function = self.frames.last().expect("a running frame").function;
        self.retry_oom_rooted(SlotVal::table(env), |vm| {
            let stack = &vm.stack;
            vm.heap.new_lua_function(captures, |functions| {
                crate::work::visit(crate::work::Work::Cells, captures);
                let resolve = |capture: Capture| match capture {
                    Capture::CellReg(r) | Capture::ValueReg(r) => {
                        let v = stack[base + usize::from(r)];
                        if v.as_cell().is_some() {
                            v
                        } else {
                            unreachable!("a captured local lives in a cell, found {v:?}")
                        }
                    }
                    Capture::CellUpval(u) | Capture::ValueUpval(u) => {
                        match functions.get(function) {
                            Function::Lua { upvalues, .. } => upvalues.as_slice()[usize::from(u)],
                            Function::Native { .. } => unreachable!("a Lua frame"),
                        }
                    }
                };
                let upvalues = match &*child.captures {
                    [] => LuaUpvalues::Empty,
                    [c0] => LuaUpvalues::One(resolve(*c0)),
                    [c0, c1] => LuaUpvalues::Two([resolve(*c0), resolve(*c1)]),
                    [c0, c1, c2] => LuaUpvalues::Three([resolve(*c0), resolve(*c1), resolve(*c2)]),
                    cs => LuaUpvalues::Heap(cs.iter().map(|&c| resolve(c)).collect()),
                };
                Function::Lua {
                    proto: Arc::clone(child),
                    upvalues,
                    env,
                }
            })
        })
    }

    /// The running function's environment, read from the function itself (never a copy that `setfenv` could leave
    /// stale).
    #[inline(always)]
    fn running_env(&self) -> LocalHandle {
        let function = self.frames.last().expect("a running frame").function;
        match self.heap.functions.get(function) {
            Function::Lua { env, .. } => *env,
            Function::Native { .. } => unreachable!("a frame runs a Lua function"),
        }
    }

    /// The operand value of an `Rk`.
    #[inline(always)]
    fn rk(&self, proto: &Proto, base: usize, rk: Rk) -> SlotVal {
        if rk.0 >= Rk::CONSTANT {
            proto.constants[usize::from(rk.0 - Rk::CONSTANT)]
        } else {
            self.stack[base + usize::from(rk.0)]
        }
    }

    /// After a compare or test at `pc - 1`: the next instruction is a jump, taken when `jump`.
    #[inline(always)]
    pub(super) fn follow_jump(code: &[Op], pc: usize, jump: bool) -> usize {
        if jump {
            let op = code[pc];
            debug_assert_eq!(op.op(), OP_JUMP, "a test is followed by a jump");
            (pc + 1).wrapping_add_signed(op.sbx24() as isize)
        } else {
            pc + 1
        }
    }

    /// What a register held at an instruction, as Lua's messages name it (`("local", "a")`, `("global", "x")`, ...).
    pub(crate) fn describe_register(
        &mut self,
        proto: &Proto,
        pc: usize,
        register: u8,
    ) -> Result<Option<(&'static str, Vec<u8>)>, LuaError> {
        const MAX_SCAN_STEPS: usize = 4096;
        let steps = std::cell::Cell::new(0usize);
        let afford_step = |more: usize| {
            steps.set(steps.get().saturating_add(more));
            steps.get() <= MAX_SCAN_STEPS
        };
        let byte_limit = self.heap.fuel.affordable(luagee_core::fuel::BYTES_PER_FUEL);
        let name_too_costly = std::cell::Cell::new(false);
        let afford_name = |len: usize| {
            if len > byte_limit {
                name_too_costly.set(true);
                false
            } else {
                true
            }
        };
        let found = self.scan_register(proto, pc, register, &afford_step, &afford_name);
        if name_too_costly.get() {
            return Err(LuaError::Limit(self.heap.fuel.exhaust()));
        }
        Ok(found)
    }

    /// `describe_register`'s scan; `afford_step` bounds instruction/local inspection and `afford_name` ensures
    /// long field/local names are only copied when `name_error_with`/`arg_error` can pay `error_name(len)`.
    fn scan_register(
        &self,
        proto: &Proto,
        pc: usize,
        register: u8,
        afford: &dyn Fn(usize) -> bool,
        afford_name: &dyn Fn(usize) -> bool,
    ) -> Option<(&'static str, Vec<u8>)> {
        let local_name = |register: u8| {
            if !afford(proto.locals.len()) {
                return None;
            }
            proto
                .locals
                .iter()
                .rev()
                .find(|l| l.register == register && l.start <= pc && pc < l.end)
                .filter(|l| afford_name(l.name.len()))
                .map(|l| l.name.clone())
        };
        let string_name = |s: LocalHandle| {
            let bytes = self.heap.string(s);
            afford_name(bytes.len()).then(|| bytes.to_vec())
        };
        let constant = |k: usize| proto.constants[k].as_string().and_then(string_name);
        let mut register = register;
        let mut i = pc.min(proto.code.len());
        if proto.is_aux(i) {
            i -= 1;
        }
        'register: loop {
            if let Some(name) = local_name(register) {
                return Some(("local", name.into_vec()));
            }
            while i > 0 {
                i -= 1;
                if proto.is_aux(i) {
                    continue;
                }
                if !afford(1) {
                    return None;
                }
                let r = usize::from(register);
                let within = |first: u8, count: usize| {
                    usize::from(first) <= r && r < usize::from(first) + count
                };
                let op = proto.code[i];
                let a = op.a();
                match op.op() {
                    OP_GETGLOBAL if a == register => {
                        return string_name(proto.sites[usize::from(op.d())].key)
                            .map(|n| ("global", n));
                    }
                    OP_GETGLOBAL_LONG if a == register => {
                        return constant(proto.code[i + 1].raw() as usize).map(|n| ("global", n));
                    }
                    OP_GETFIELD | OP_GETUPVAL_FIELD if a == register => {
                        return string_name(proto.sites[usize::from(op.c())].key)
                            .map(|n| ("field", n));
                    }
                    OP_GETFIELD_LONG | OP_GETUPVAL_FIELD_LONG if a == register => {
                        return string_name(proto.sites[proto.code[i + 1].raw() as usize].key)
                            .map(|n| ("field", n));
                    }
                    OP_GETTABLE_R if a == register => return None,
                    OP_GETTABLE_K if a == register => {
                        return constant(usize::from(op.c())).map(|n| ("field", n));
                    }
                    OP_GETTABLE_AUX if a == register => {
                        let key = Rk(proto.code[i + 1].raw() as u16);
                        return (key.0 >= Rk::CONSTANT)
                            .then(|| {
                                constant(usize::from(key.0 - Rk::CONSTANT)).map(|n| ("field", n))
                            })
                            .flatten();
                    }
                    OP_SELFFIELD if a == register => {
                        return string_name(proto.sites[usize::from(op.c())].key)
                            .map(|n| ("method", n));
                    }
                    OP_SELFFIELD_LONG if a == register => {
                        return string_name(proto.sites[proto.code[i + 1].raw() as usize].key)
                            .map(|n| ("method", n));
                    }
                    OP_SELFMETHOD_AUX if a == register => {
                        let key = Rk(proto.code[i + 1].raw() as u16);
                        return (key.0 >= Rk::CONSTANT)
                            .then(|| {
                                constant(usize::from(key.0 - Rk::CONSTANT)).map(|n| ("method", n))
                            })
                            .flatten();
                    }
                    OP_GETUPVAL | OP_GETUPVAL_VAL if a == register => {
                        return proto
                            .upvalue_names
                            .get(usize::from(op.b()))
                            .filter(|n| afford_name(n.len()))
                            .map(|n| ("upvalue", n.to_vec()));
                    }
                    OP_GETCELL if a == register => {
                        return local_name(op.b()).map(|n| ("local", n.into_vec()));
                    }
                    OP_MOVE if a == register => {
                        register = op.b();
                        continue 'register;
                    }
                    OP_LOADK | OP_LOADK_LONG | OP_LOADBOOL | OP_NEWCELL | OP_NEWTABLE
                    | OP_NEWTABLE_LONG | OP_DUPTABLE | OP_DUPTABLE_LONG | OP_ADD_RR | OP_ADD_RK
                    | OP_ADD_KR | OP_SUB_RR | OP_SUB_RK | OP_SUB_KR | OP_MUL_RR | OP_MUL_RK
                    | OP_MUL_KR | OP_DIV_RR | OP_DIV_RK | OP_DIV_KR | OP_MOD_RR | OP_MOD_RK
                    | OP_ARITH_AUX | OP_NEG | OP_NOT | OP_LEN | OP_CONCAT | OP_CLOSURE
                    | OP_CLOSURE_LONG
                        if a == register =>
                    {
                        return None;
                    }
                    OP_SELFMETHOD_AUX | OP_SELFFIELD | OP_SELFFIELD_LONG if within(a, 2) => {
                        return None;
                    }
                    OP_LOADNIL if within(a, usize::from(op.b()) + 1) => return None,
                    OP_FORPREP | OP_FORLOOP | OP_FORLOOP_LONG | OP_FORLOOP1 | OP_FORLOOP1_LONG
                        if within(a, 4) =>
                    {
                        return None;
                    }
                    OP_FOREACH_CALL if within(a + 3, usize::from(op.b())) => {
                        return None;
                    }
                    OP_FOREACH_LOOP | OP_FOREACH_LOOP_LONG if within(a, 4) => return None,
                    OP_CALL | OP_TAILCALL | OP_VARARG if usize::from(a) <= r => {
                        return None;
                    }
                    _ => {}
                }
            }
            return None;
        }
    }

    /// The running native as its caller named it (`("global", "f")`, `("method", "rep")`, `("metamethod",
    /// "__index")`), or None when the caller gave it no name ('?' in messages), as LuaJIT names it.
    pub(crate) fn callee(&mut self) -> Result<Option<(&'static str, Vec<u8>)>, LuaError> {
        let Some(frame) = self.frames.last().copied() else {
            return Ok(None);
        };
        match self.call_site {
            CallSite::Call { register } => {
                let (proto, Some(pc)) = (
                    self.frame_proto(frame.function).clone(),
                    frame.pc.checked_sub(1),
                ) else {
                    return Ok(None);
                };
                self.describe_register(&proto, pc, register)
            }
            CallSite::Tail => {
                if let Some(event) = frame.metamethod {
                    return Ok(Some(("metamethod", event.as_bytes().to_vec())));
                }
                if frame.is_boundary() || frame.is_native_caller() || self.frames.len() < 2 {
                    return Ok(None);
                }
                let caller = self.frames[self.frames.len() - 2];
                let (proto, Some(pc)) = (
                    self.frame_proto(caller.function).clone(),
                    caller.pc.checked_sub(1),
                ) else {
                    return Ok(None);
                };
                let Some(op) = proto.code.get(pc).copied() else {
                    return Ok(None);
                };
                let func = match op.op() {
                    OP_CALL | OP_TAILCALL | OP_FOREACH_CALL => op.a(),
                    _ => return Ok(None),
                };
                self.describe_register(&proto, pc, func)
            }
            CallSite::Meta { event } => Ok(Some(("metamethod", event.as_bytes().to_vec()))),
            CallSite::Native | CallSite::None => Ok(None),
        }
    }

    /// Names the register an error was about (`local 'a'`, `upvalue 'u'`, `global 'x'`, `field 'y'`, `method 'z'`),
    /// as Lua's messages do.
    pub(super) fn name_error(
        &mut self,
        error: LuaError,
        proto: &Proto,
        pc: usize,
        register: u8,
    ) -> LuaError {
        if !matches!(
            &error,
            LuaError::Runtime(thrown) if !thrown.located && matches!(thrown.value, Value::String(_))
        ) {
            return error;
        }
        let Some((kind, n)) = (match self.describe_register(proto, pc, register) {
            Ok(found) => found,
            Err(limit) => return limit,
        }) else {
            return error;
        };
        self.name_error_with(error, kind, &n)
    }

    fn name_error_with(&mut self, error: LuaError, kind: &'static str, n: &[u8]) -> LuaError {
        let message = match &error {
            LuaError::Runtime(thrown) if !thrown.located => match thrown.value {
                Value::String(message) => message.to_local(),
                _ => return error,
            },
            _ => return error,
        };
        let cost = luagee_core::fuel::error_name(n.len());
        if cost > 0
            && let Err(limit) = self.charge_fuel(cost)
        {
            return limit;
        }
        crate::work::visit(crate::work::Work::Bytes, n.len());
        let text = self.heap.string(message);
        let Some(article) = find(text, b" a ").or_else(|| find(text, b" an ")) else {
            return error;
        };
        let mut rewritten = text[..article].to_vec();
        rewritten.extend_from_slice(format!(" {kind} '").as_bytes());
        rewritten.extend_from_slice(crate::c_string_prefix(n));
        rewritten.extend_from_slice(b"' (");
        rewritten.extend_from_slice(&text[article + 1..]);
        rewritten.push(b')');
        match self.intern_bytes(&rewritten) {
            Ok(s) => LuaError::runtime(
                self.to_value(SlotVal::string(s)),
                Traceback::default(),
                false,
            ),
            Err(e) => e,
        }
    }

    /// Executes a tail call to a resumable builtin out of line so `Vm::run` keeps a small native/wasm frame.
    #[cold]
    #[inline(never)]
    fn tail_call_resumable(
        &mut self,
        builtin: ResumableBuiltin,
        slot: usize,
        count: usize,
        _pc: usize,
    ) -> Result<ReturnStep, LuaError> {
        let caller = self.frames.pop().expect("a running frame");
        self.stack.copy_within(slot..slot + 1 + count, caller.slot);
        self.stack.truncate(caller.slot + 1 + count);
        let tail_site = self.tail_site_after_pop(&caller);
        self.start_resumable_builtin_tail(builtin, caller.slot, count, caller.want, tail_site)
            .map_err(|error| self.locate_for_site(error, tail_site))
    }

    /// Computes the post-pop `CallSite` for a tail-called resumable builtin whose Lua `caller` frame was just popped,
    /// matching [`Self::callee`] and [`Self::locate_tail`] for `CallSite::Tail`.
    fn tail_site_after_pop(&self, caller: &Frame) -> CallSite {
        if let Some(event) = caller.metamethod {
            return CallSite::Meta { event };
        }
        if !caller.has_lua_caller() {
            return CallSite::Native;
        }
        let Some(parent) = self.frames.last() else {
            return CallSite::Native;
        };
        let Some(pc) = parent.pc.checked_sub(1) else {
            return CallSite::Native;
        };
        let proto = self.frame_proto(parent.function);
        match proto.code.get(pc) {
            Some(op) if matches!(op.op(), OP_CALL | OP_TAILCALL | OP_FOREACH_CALL) => {
                CallSite::Call { register: op.a() }
            }
            _ => CallSite::Native,
        }
    }

    /// Returns `count` values from `first` out of the running frame, driving any waiting continuations.
    #[inline(never)]
    fn return_from_frame(&mut self, first: usize, count: usize) -> Result<ReturnStep, LuaError> {
        let frame = self.frames.pop().expect("a running frame");
        self.place_results(first, count, frame.slot, frame.want)?;
        if frame.has_cont() {
            return self.drive_continuations();
        }
        if frame.is_boundary() {
            return Ok(ReturnStep::Returned);
        }
        self.restore_frame_top()?;
        Ok(ReturnStep::Continue)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GcStress, Keys, Limits, Lua, vm::FRAME_BOUNDARY};

    #[test]
    fn captured_local_function_starts_with_nil_and_releases_the_previous_cells_value() {
        let mut observations = Vec::new();
        for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
            let mut lua = Lua::new(
                Limits::DEFAULT,
                Keys {
                    hash: [17, 19],
                    random: 0,
                },
            )
            .unwrap();
            let weak = lua
                .exec(
                    "setup",
                    br#"
                weak = setmetatable({}, { __mode = 'v' })
                function make() local t = {}; weak[1] = t; return t end
                return weak
            "#,
                )
                .unwrap()[0];
            let Value::Table(weak) = weak else {
                panic!("weak table")
            };
            let Value::Function(function) = lua
                .load(
                    "reuse",
                    br#"
                do
                    local old = make()
                    if false then return function() return old end end
                end
                local function recurse() return recurse end
            "#,
                )
                .unwrap()
            else {
                panic!("Lua function")
            };
            lua.set_gc_stress(stress);
            let vm = lua.vm();
            let function = function.to_local();
            let Function::Lua { proto, .. } = vm.heap.functions.get_mut(function) else {
                unreachable!()
            };
            let code = &mut Arc::get_mut(proto).unwrap().code;
            let closure = code
                .iter()
                .rposition(|op| matches!(op.op(), OP_CLOSURE | OP_CLOSURE_LONG))
                .unwrap();
            let new_cell = code[closure - 1];
            assert_eq!(new_cell.op(), OP_NEWCELL, "captured local declaration");
            let a = new_cell.a();
            // Stop just before the closure is built, while the fresh cell's initial value is live.
            code[closure] = Op::ab(OP_RETURN, a, 2);
            vm.push(SlotVal::function(function)).unwrap();
            vm.push_frame(function, 0, 0, 1, FRAME_BOUNDARY, None)
                .unwrap();
            assert!(matches!(vm.execute(), Ok(Exec::Returned)));
            let Some(cell) = vm.stack[0].as_cell() else {
                panic!("captured register must be a cell")
            };
            let initial = *vm.heap.cells.get(cell);
            vm.collect().unwrap();
            let remaining = vm.raw_get_i(weak, 1).unwrap();
            observations.push((stress, initial, remaining));
        }
        for (stress, initial, remaining) in observations {
            assert_eq!(
                (initial, remaining),
                (SlotVal::NIL, Value::Nil),
                "{stress:?}"
            );
        }
    }

    #[test]
    fn fused_iterator_call_releases_the_previous_iterations_scratch_registers() {
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash: [17, 19],
                random: 0,
            },
        )
        .expect("lua");
        let Value::Function(function) = lua
            .load(
                "iterator",
                b"for k in pairs({}) do local a, b, c = k, k, k end",
            )
            .expect("load")
        else {
            unreachable!("chunk")
        };
        let vm = lua.vm();
        let function = function.to_local();
        let proto = vm.frame_proto(function).clone();
        let (pc, slot) = proto
            .code
            .iter()
            .enumerate()
            .find_map(|(pc, op)| {
                (!proto.is_aux(pc) && op.op() == OP_FOREACH_CALL && op.b() == 1)
                    .then_some((pc, usize::from(op.a())))
            })
            .expect("iterator opcode");
        let state = vm.heap.new_table(0, 0).expect("iterator state");
        vm.set_stack(usize::from(proto.registers))
            .expect("registers");
        vm.stack[slot] = SlotVal::function(vm.next_fn.expect("builtin next"));
        vm.stack[slot + 1] = SlotVal::table(state);
        vm.stack[slot + 4] = SlotVal::table(state);
        let proto_id = vm.register_proto(&proto);
        let mut hot = HotFrame {
            func: function,
            base: 0,
            pc,
            fuel: 2,
            proto_slot: 0,
            proto_id,
            frame_env: vm.globals,
            uv_inline: [SlotVal::NIL; 4],
        };
        let ctx = HotCtx {
            index_name: vm.names.index,
            quiet: vm.table_reads.is_none(),
            mode_name: vm.names.mode,
            ipairs_fn: vm.ipairs_fn,
            next_fn: vm.next_fn,
            call_depth: (vm.limits.call_depth as usize).saturating_sub(vm.resumed_depth),
            conts_len: vm.conts.len(),
            math_mode: vm.limits.math_mode,
            can_fast_builtin: vm.native_depth < crate::vm::MAX_NATIVE_DEPTH,
        };
        match vm.heap.hot_arena_mode() {
            crate::heap::HotArenaMode::AllFlat => run_hot_loop::<true>(
                &vm.proto_pool,
                &mut vm.heap,
                &mut vm.stack,
                &mut vm.frames,
                &mut vm.top,
                ctx,
                &mut hot,
            ),
            crate::heap::HotArenaMode::PagedNoTail => run_hot_loop::<false>(
                &vm.proto_pool,
                &mut vm.heap,
                &mut vm.stack,
                &mut vm.frames,
                &mut vm.top,
                ctx,
                &mut hot,
            ),
            crate::heap::HotArenaMode::HasTail => unreachable!("test arenas have no partial page"),
        }
        assert_eq!(hot.pc, pc + 2);
        assert_eq!(
            vm.stack[slot + 4],
            SlotVal::NIL,
            "scratch register was cleared"
        );
    }

    #[test]
    fn specialized_hot_ops_preserve_errors_metamethods_and_loop_bounds() {
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash: [11, 23],
                random: 0,
            },
        )
        .unwrap();
        let results = lua
            .exec(
                "hot_ops",
                br#"
                -- 1. GetUpvalueField: hit, cache invalidation via __index, >=4 upvalues, and error naming
                local u0, u1, u2, u3, u4 = { a = 10 }, { b = 20 }, { c = 30 }, { d = 40 }, { e = 50 }
                local bad = 42
                local function read_all()
                    return u0.a + u1.b + u2.c + u3.d + u4.e
                end
                assert(read_all() == 150)
                assert(read_all() == 150)
                u0.a = nil
                setmetatable(u0, { __index = { a = 7 } })
                assert(read_all() == 147)
                local ok, err = pcall(function() return bad.x end)
                assert(not ok and string.find(err, "upvalue 'bad'", 1, true), tostring(err))
                local ok2, err2 = pcall(function() return u1.nope() end)
                assert(not ok2 and string.find(err2, "field 'nope'", 1, true), tostring(err2))

                -- 2. ForLoop1 edge cases (empty, single, fractional, NaN limit)
                local s = 0
                for i = 5, 1 do s = s + i end
                assert(s == 0)
                for i = 3, 3 do s = s + i end
                assert(s == 3)
                local frac = 0
                for i = 0.5, 2.5 do frac = frac + i end
                assert(frac == 4.5)
                local nan = 0 / 0
                local ncnt = 0
                for i = 1, nan do ncnt = ncnt + 1 end
                assert(ncnt == 0)

                -- 3. AddRR/AddRK..ModRK fast paths, coercion, and metamethods
                local mt = {
                    __add = function(a, b) return a.v + (type(b) == "table" and b.v or b) + 100 end,
                    __sub = function(a, b) return a.v - (type(b) == "table" and b.v or b) + 200 end,
                    __mul = function(a, b) return a.v * (type(b) == "table" and b.v or b) + 300 end,
                    __div = function(a, b) return a.v / (type(b) == "table" and b.v or b) + 400 end,
                    __mod = function(a, b) return a.v % (type(b) == "table" and b.v or b) + 500 end,
                }
                local x = setmetatable({ v = 12 }, mt)
                local y = setmetatable({ v = 5 }, mt)
                assert(x + y == 117 and x + 3 == 115)
                assert(x - y == 207 and x - 2 == 210)
                assert(x * y == 360 and x * 2 == 324)
                assert(x / y == 402.4 and x / 4 == 403)
                assert(x % y == 502 and x % 5 == 502)
                local sn = "10"
                assert(sn + 5 == 15 and sn - 3 == 7 and sn * 2 == 20 and sn / 4 == 2.5 and sn % 3 == 1)
                return true
            "#,
            )
            .unwrap();
        assert_eq!(results, vec![Value::Boolean(true)]);
    }

    #[test]
    fn hot_calls_tailcalls_index_caches_and_host_ops_preserve_semantics() {
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash: [31, 37],
                random: 0,
            },
        )
        .unwrap();
        let host_pair = lua
            .function(
                "host_pair",
                Arc::new(|vm, args| {
                    let x = vm.arg(args, 0);
                    let y = vm.arg(args, 1);
                    vm.results(&[x, y])
                }),
            )
            .unwrap();
        lua.set_global("host_pair", host_pair).unwrap();
        let ud_mt = lua.new_table().unwrap();
        let ud_methods = lua.new_table().unwrap();
        let ud_step = lua
            .function(
                "step",
                Arc::new(|vm, args| {
                    let Value::Number(n) = vm.arg(args, 1) else {
                        return Ok(0);
                    };
                    vm.results(&[Value::Number(number::add(n, 10.0))])
                }),
            )
            .unwrap();
        lua.vm()
            .raw_set_field(ud_methods, b"step", ud_step)
            .unwrap();
        lua.vm()
            .raw_set_field(ud_methods, b"bias", Value::Number(5.0))
            .unwrap();
        lua.vm()
            .raw_set_field(ud_mt, b"__index", Value::Table(ud_methods))
            .unwrap();
        let ud = lua.userdata_typed(7u32, Some(ud_mt), 0).unwrap();
        lua.set_global("ud", ud).unwrap();

        let results = lua
            .exec(
                "hot_calls_and_index",
                br#"
                -- 1. Self-recursion, mutual recursion, tail calls, multi-return, and depth limit
                local function fib(n)
                    if n < 2 then return n end
                    return fib(n - 1) + fib(n - 2)
                end
                assert(fib(12) == 144)

                local function tail_sum(n, acc)
                    if n == 0 then return acc, acc + 1 end
                    return tail_sum(n - 1, acc + n)
                end
                local s, s1 = tail_sum(100, 0)
                assert(s == 5050 and s1 == 5051)

                local function missing_args(a, b, c)
                    return a, b, c
                end
                local r1, r2, r3 = missing_args(9)
                assert(r1 == 9 and r2 == nil and r3 == nil)
                missing_args(1, 2, 3, 4, 5) -- 0 wanted results + excess args

                local function inf(n) return 1 + inf(n + 1) end
                local ok_depth, err_depth = pcall(inf, 0)
                assert(not ok_depth and string.find(err_depth, "stack overflow", 1, true))

                -- 2. OOP Table __index cache hit + own-field shadowing override
                local Class = {}
                Class.__index = Class
                Class.scale = 3
                function Class:calc(v) return self.base + v * self.scale end
                local a = setmetatable({ base = 10 }, Class)
                local b = setmetatable({ base = 20, scale = 10 }, Class)
                assert(a:calc(4) == 22)
                assert(a:calc(4) == 22)
                assert(b:calc(4) == 60) -- own field 'scale' shadows Class.scale
                a.calc = function(self, v) return self.base - v end
                assert(a:calc(4) == 6) -- own method shadows Class.calc

                -- 3. Userdata __index cache hit for GetField and SelfField + fused host_pair
                local acc = 0
                for i = 1, 20 do
                    acc = acc + ud:step(i) + ud.bias
                end
                assert(acc == 20 * 15 + 210)
                local p1, p2, p3 = host_pair(7, 8)
                assert(p1 == 7 and p2 == 8 and p3 == nil)
                local q1 = host_pair(99, 100)
                assert(q1 == 99)
                return true
            "#,
            )
            .unwrap();
        assert_eq!(results, vec![Value::Boolean(true)]);
    }

    #[test]
    fn run_cache_activates_and_proto_pool_sweeps_dead_chunks() {
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash: [13, 29],
                random: 0,
            },
        )
        .unwrap();

        // Executing a chunk via Lua::exec activates RunCache (native_depth == 1) and populates proto_pool.
        let out = lua
            .exec(
                "pool_life",
                br#"
                local function keep_fn(x) return x + 1 end
                local function drop_fn(x) return x * 2 end
                keep = keep_fn
                -- Also exercise hot-loop calls inside pcall and inside a coroutine.
                local ok, r1 = pcall(function() return keep_fn(drop_fn(10)) end)
                assert(ok and r1 == 21)
                local co = coroutine.create(function(v)
                    local function step(n) return n + 3 end
                    coroutine.yield(step(v))
                    return step(v + 1)
                end)
                local ok1, y1 = coroutine.resume(co, 5)
                local ok2, y2 = coroutine.resume(co)
                assert(ok1 and y1 == 8 and ok2 and y2 == 9)
                return r1 + y1 + y2
            "#,
            )
            .unwrap();
        assert_eq!(out, vec![Value::Number(38.0)]);
        assert!(
            lua.vm().run_cache.is_some(),
            "RunCache must be allocated and retained after Lua::exec"
        );
        let before = lua
            .vm()
            .proto_pool
            .iter()
            .filter(|slot| slot.is_some())
            .count();
        assert!(before >= 4, "expected registered chunk + nested protos");

        // Collect: only `keep` survives; the dead chunk root, drop_fn, pcall closure, and coroutine closures are evicted.
        lua.collect().unwrap();
        let after = lua
            .vm()
            .proto_pool
            .iter()
            .filter(|slot| slot.is_some())
            .count();
        assert_eq!(after, 1, "only live closure proto should remain in pool");

        // Surviving closure still executes via its stable pool_id.
        let out2 = lua.exec("use_keep", b"return keep(41)").unwrap();
        assert_eq!(out2, vec![Value::Number(42.0)]);

        // Unlink and collect: pool becomes empty.
        lua.set_global("keep", Value::Nil).unwrap();
        lua.collect().unwrap();
        assert!(lua.vm().proto_pool.is_empty());
    }

    #[test]
    fn fast_inline_builtins_preserve_semantics_coercions_math_mode_and_fuel() {
        for mode in [crate::MathMode::Deterministic, crate::MathMode::Native] {
            let mut lua = Lua::new(
                Limits::DEFAULT.with_math_mode(mode),
                Keys {
                    hash: [53, 71],
                    random: 0,
                },
            )
            .unwrap();
            let out = lua
                .exec(
                    "fast_builtins",
                    br#"
                    -- bit.* 1-arg, 2-arg, 4-arg fold, shifts, rotates, bswap, non-finite, coercion fallback
                    assert(bit.tobit(0xffffffff) == -1)
                    assert(bit.tobit(0/0) == 0 and bit.tobit(1/0) == 0)
                    assert(bit.bnot(0) == -1)
                    assert(bit.bswap(0x12345678) == 0x78563412)
                    assert(bit.band(0xff, 0x0f) == 0x0f)
                    assert(bit.bor(1, 2, 4, 8, 16) == 31)
                    assert(bit.bxor(0xaa, 0x55, 0xff, 0x0f) == 0x0f)
                    assert(bit.lshift(1, 5) == 32 and bit.rshift(-1, 24) == 255)
                    assert(bit.arshift(-16, 2) == -4)
                    assert(bit.rol(0x12345678, 8) == 0x34567812)
                    assert(bit.ror(0x12345678, 8) == 0x78123456)
                    assert(bit.band("15", 6) == 6) -- string coercion fallback
                    local ok_bit = pcall(bit.band)
                    assert(not ok_bit)

                    -- string.byte & string.len (1-arg, 2-arg, negative, out-of-range, 3-arg multi-byte fallback, coercion)
                    local s = "ABC"
                    assert(string.len(s) == 3 and string.len(1234) == 4)
                    assert(string.byte(s) == 65)
                    assert(string.byte(s, 2) == 66 and string.byte(s, -1) == 67)
                    assert(string.byte(s, 2.9) == 66)
                    assert(string.byte(s, 0) == nil and string.byte(s, 99) == nil)
                    local b1, b2, b3 = string.byte(s, 1, 3)
                    assert(b1 == 65 and b2 == 66 and b3 == 67)
                    local x, y = string.byte(s, 1)
                    assert(x == 65 and y == nil)
                    local n1, n2 = string.byte(s, 99)
                    assert(n1 == nil and n2 == nil)
                    assert(string.byte(987, 2) == 56) -- number coercion fallback

                    -- math.* unary, extremum, NaN, and sin/cos
                    assert(math.abs(-7.5) == 7.5 and math.floor(3.9) == 3 and math.ceil(3.1) == 4)
                    assert(math.sqrt(9) == 3)
                    assert(math.min(5, 2, 9, -1, 4) == -1)
                    assert(math.max(5, 2, 9, -1, 4) == 9)
                    local nan = 0 / 0
                    assert(math.min(3, nan) == 3 and math.max(3, nan) == 3)
                    assert(math.min(nan, 3) ~= math.min(nan, 3))
                    assert(math.abs("-4") == 4) -- coercion fallback
                    assert(math.sin(0) == 0 and math.cos(0) == 1)
                    assert(math.deg(math.rad(180)) == 180)
                    return math.sin(1.25), math.cos(1.25)
                "#,
                )
                .unwrap();
            let (exp_sin, exp_cos) = if mode == crate::MathMode::Deterministic {
                (number::det::sin(1.25), number::det::cos(1.25))
            } else {
                (number::math::sin(1.25), number::math::cos(1.25))
            };
            assert_eq!(out, vec![Value::Number(exp_sin), Value::Number(exp_cos)]);
        }
    }
}
