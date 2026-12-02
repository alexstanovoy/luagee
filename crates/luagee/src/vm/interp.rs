//! Bytecode dispatch loop, metamethod-aware operations, inline field caches, and register naming for error messages.

use std::sync::Arc;

use crate::heap::Function;
use crate::number;
use crate::proto::{ArithOp, Op, ProtoInstance, Rk};
use crate::value::{LocalHandle, SlotVal, Value};

use super::cont::{CallStep, ReturnStep};
use super::ops::RunState;
use super::{
    ALLOCATION_FUEL, AotEntry, AotStep, CallSite, Exec, LuaError, PROTO_CACHE_LEN, RunCache,
    Traceback, VALUES_PER_FUEL, Vm,
};

#[inline(always)]
fn proto_cache_slot(proto: &Arc<ProtoInstance>) -> usize {
    let addr = Arc::as_ptr(proto) as usize;
    ((addr >> 7) ^ (addr >> 13)) & (PROTO_CACHE_LEN - 1)
}

impl Vm {
    // --- dispatch loop ---------------------------------------------------------------------------------------

    #[cold]
    #[inline(never)]
    fn enter_aot(
        &mut self,
        entry: AotEntry,
        pc: usize,
        state: &mut RunState,
    ) -> Result<AotStep, LuaError> {
        self.heap.fuel.left = state.fuel;
        let step = entry(self, pc)?;
        state.fuel = self.heap.fuel.left;
        state.need_gc = self.heap.memory >= self.gc_threshold;
        Ok(step)
    }

    /// The loop itself.
    pub(super) fn run(&mut self, cache: Option<&mut RunCache>) -> Result<Exec, LuaError> {
        let (mut proto_cache, mut host_cache) = match cache {
            Some(c) => (Some(&mut c.protos), Some(&mut c.hosts)),
            None => (None, None),
        };
        let mut fallback_proto: Option<Arc<ProtoInstance>> = None;
        let mut cur_func: Option<LocalHandle> = None;
        let mut proto_slot = 0usize;
        let mut uv_inline = [self.globals; 4];
        let mut state = RunState::new(self);
        macro_rules! synced {
            ($expr:expr) => {{
                self.heap.fuel.left = state.fuel;
                let _r = $expr;
                state.fuel = self.heap.fuel.left;
                state.need_gc = self.heap.memory >= self.gc_threshold;
                _r
            }};
        }
        macro_rules! loc {
            ($expr:expr, $pc:expr) => {{
                self.heap.fuel.left = state.fuel;
                match $expr {
                    Ok(value) => {
                        state.fuel = self.heap.fuel.left;
                        state.need_gc = self.heap.memory >= self.gc_threshold;
                        value
                    }
                    Err(error) => return Err(self.locate(error, Some($pc))),
                }
            }};
        }
        'frame: loop {
            let mut frame = *self.frames.last().expect("a running frame");
            let frame_func = frame.function;
            if cur_func != Some(frame_func) {
                cur_func = Some(frame_func);
                let Function::Lua {
                    proto: next_proto,
                    upvalues: next_upvalues,
                    ..
                } = self.heap.functions.get(frame_func)
                else {
                    unreachable!("a Lua frame")
                };
                if !next_upvalues.is_empty() {
                    let n = next_upvalues.len().min(4);
                    uv_inline[..n].copy_from_slice(&next_upvalues[..n]);
                }
                if let Some(cache) = proto_cache.as_deref_mut() {
                    let slot = proto_cache_slot(next_proto);
                    if !matches!(&cache[slot], Some(cached) if Arc::ptr_eq(cached, next_proto)) {
                        RunCache::store_proto(&mut cache[slot], next_proto);
                    }
                    proto_slot = slot;
                } else if !matches!(&fallback_proto, Some(cached) if Arc::ptr_eq(cached, next_proto))
                {
                    RunCache::store_proto(&mut fallback_proto, next_proto);
                }
            }
            let proto: &ProtoInstance = if let Some(cache) = proto_cache.as_deref() {
                cache[proto_slot].as_deref().expect("cached proto")
            } else {
                fallback_proto.as_deref().expect("fallback proto")
            };
            if let Some(entry) = proto.template.aot {
                match self.enter_aot(entry, frame.pc, &mut state)? {
                    AotStep::Interpret => {
                        frame = *self.frames.last().expect("a running frame");
                        debug_assert_eq!(frame.function, frame_func);
                    }
                    AotStep::Continue => continue 'frame,
                    AotStep::Exit(exit) => return Ok(exit),
                }
            }
            let base = frame.base;
            let mut pc = frame.pc;
            let code = &proto.code[..];
            macro_rules! call_step {
                ($result:expr) => {{
                    match $result? {
                        CallStep::Done => {}
                        CallStep::Frame => continue 'frame,
                        CallStep::Yielded => {
                            self.heap.fuel.left = state.fuel;
                            return Ok(Exec::Yielded);
                        }
                    }
                }};
            }
            macro_rules! meta_step {
                ($expr:expr) => {
                    call_step!(synced!($expr))
                };
            }
            macro_rules! arith_op {
                ($a:expr, $b:expr, $c:expr, $op:ident, $fast:expr) => {{
                    let x = self.rk(proto, base, $b);
                    let y = self.rk(proto, base, $c);
                    if let (SlotVal::Number(x), SlotVal::Number(y)) = (x, y) {
                        self.stack[base + usize::from($a)] = SlotVal::Number(($fast)(x, y));
                    } else {
                        meta_step!(self.rt_arith_slow(
                            proto,
                            pc,
                            ArithOp::$op,
                            $a,
                            ($b, $c),
                            (x, y),
                        ));
                    }
                }};
            }
            loop {
                self.rt_safepoint(&mut state, code, pc)?;
                let op = code[pc];
                pc += 1;
                match op {
                    Op::Move { a, b } => {
                        self.stack[base + usize::from(a)] = self.stack[base + usize::from(b)]
                    }
                    Op::LoadK { a, k } => {
                        self.stack[base + usize::from(a)] = proto.constants[k as usize]
                    }
                    Op::LoadBool { a, value, skip } => {
                        self.stack[base + usize::from(a)] = SlotVal::Boolean(value);
                        if skip {
                            pc += 1;
                        }
                    }
                    Op::LoadNil { a, count } => {
                        let a = base + usize::from(a);
                        self.stack[a..=a + usize::from(count)].fill(SlotVal::Nil);
                    }
                    Op::NewCell { a } => {
                        let value = self.stack[base + usize::from(a)];
                        let cell = loc!(self.heap.new_cell(value), pc);
                        self.stack[base + usize::from(a)] = SlotVal::Cell(cell);
                    }
                    Op::GetCell { a, cell } => {
                        let SlotVal::Cell(cell) = self.stack[base + usize::from(cell)] else {
                            unreachable!("a cell register")
                        };
                        self.stack[base + usize::from(a)] = *self.heap.cells.get(cell);
                    }
                    Op::SetCell { cell, b } => {
                        let SlotVal::Cell(cell) = self.stack[base + usize::from(cell)] else {
                            unreachable!("a cell register")
                        };
                        self.heap.set_cell(cell, self.stack[base + usize::from(b)]);
                    }
                    Op::GetUpvalue { a, upvalue } => {
                        let idx = usize::from(upvalue);
                        let cell = if idx < 4 {
                            uv_inline[idx]
                        } else {
                            self.frame_upvalues(frame_func)[idx]
                        };
                        self.stack[base + usize::from(a)] = *self.heap.cells.get(cell);
                    }
                    Op::SetUpvalue { upvalue, b } => {
                        let idx = usize::from(upvalue);
                        let cell = if idx < 4 {
                            uv_inline[idx]
                        } else {
                            self.frame_upvalues(frame_func)[idx]
                        };
                        self.heap.set_cell(cell, self.stack[base + usize::from(b)]);
                    }
                    Op::GetGlobal { a, k, cache } => {
                        let env = self.running_env();
                        let key = proto.constants[usize::from(k)];
                        if let Some(value) = self.try_get_field_fast(proto, env, key, cache) {
                            self.stack[base + usize::from(a)] = value;
                        } else {
                            meta_step!(
                                self.rt_get_field_miss(proto, pc, env, key, cache, a, None,)
                            );
                        }
                    }
                    Op::GetGlobalLong { a, k } => {
                        let env = self.running_env();
                        let key = proto.constants[k as usize];
                        let value = self.heap.raw_get(env, key);
                        if !value.is_nil() {
                            self.stack[base + usize::from(a)] = value;
                        } else {
                            meta_step!(self.rt_get_table_miss(env, key, pc, a, None));
                        }
                    }
                    Op::SetGlobal { b, k, cache } => {
                        let env = self.running_env();
                        let key = proto.constants[usize::from(k)];
                        let value = self.stack[base + usize::from(b)];
                        if !self.try_set_field_fast(proto, env, key, value, cache, &mut state) {
                            meta_step!(self.rt_set_field_slow(
                                env,
                                key,
                                value,
                                pc,
                                Some((proto, cache)),
                            ));
                        }
                    }
                    Op::SetGlobalLong { b, k } => {
                        let env = self.running_env();
                        let key = proto.constants[k as usize];
                        let value = self.stack[base + usize::from(b)];
                        meta_step!(self.rt_set_field_slow(env, key, value, pc, None));
                    }
                    Op::GetField { a, table, k, cache } => {
                        let object = self.stack[base + usize::from(table)];
                        let key = proto.constants[usize::from(k)];
                        if let SlotVal::Table(t) = object {
                            if let Some(value) = self.try_get_field_fast(proto, t, key, cache) {
                                self.stack[base + usize::from(a)] = value;
                            } else {
                                meta_step!(
                                    self.rt_get_field_miss(proto, pc, t, key, cache, a, None,)
                                );
                            }
                        } else {
                            meta_step!(
                                self.rt_index_named(proto, pc, object, key, table, a, None,)
                            );
                        }
                    }
                    Op::GetTable { a, table, key } => {
                        call_step!(self.rt_get_table(&mut state, proto, pc, base, (a, table, key)));
                    }
                    Op::SetField {
                        table,
                        value,
                        k,
                        cache,
                    } => {
                        let object = self.stack[base + usize::from(table)];
                        let key = proto.constants[usize::from(k)];
                        let value = self.stack[base + usize::from(value)];
                        if let SlotVal::Table(t) = object {
                            if !self.try_set_field_fast(proto, t, key, value, cache, &mut state) {
                                meta_step!(self.rt_set_field_slow(
                                    t,
                                    key,
                                    value,
                                    pc,
                                    Some((proto, cache)),
                                ));
                            }
                        } else {
                            meta_step!(
                                self.rt_set_index_named(proto, pc, object, key, value, table,)
                            );
                        }
                    }
                    Op::SetTable { table, key, value } => {
                        call_step!(self.rt_set_table(
                            &mut state,
                            proto,
                            pc,
                            base,
                            (table, key, value)
                        ));
                    }
                    Op::NewTable { a, array, hash } => {
                        loc!(self.charge_fuel(ALLOCATION_FUEL), pc);
                        let t = loc!(
                            self.allocate_table(usize::from(array), usize::from(hash)),
                            pc
                        );
                        self.stack[base + usize::from(a)] = SlotVal::Table(t);
                    }
                    Op::SelfField {
                        a,
                        object,
                        k,
                        cache,
                    } => {
                        let receiver = self.stack[base + usize::from(object)];
                        let key = proto.constants[usize::from(k)];
                        if let SlotVal::Table(t) = receiver {
                            if let Some(method) = self.try_get_field_fast(proto, t, key, cache) {
                                self.stack[base + usize::from(a) + 1] = receiver;
                                self.stack[base + usize::from(a)] = method;
                            } else {
                                meta_step!(self.rt_get_field_miss(
                                    proto,
                                    pc,
                                    t,
                                    key,
                                    cache,
                                    a,
                                    Some(receiver),
                                ));
                            }
                        } else {
                            meta_step!(self.rt_index_named(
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
                    Op::SelfMethod { a, object, key } => {
                        let receiver = self.stack[base + usize::from(object)];
                        let key = self.rk(proto, base, key);
                        meta_step!(self.rt_index_named(
                            proto,
                            pc,
                            receiver,
                            key,
                            object,
                            a,
                            Some(receiver),
                        ));
                    }
                    Op::Add { a, b, c } => arith_op!(a, b, c, Add, number::add),
                    Op::Sub { a, b, c } => arith_op!(a, b, c, Sub, number::sub),
                    Op::Mul { a, b, c } => arith_op!(a, b, c, Mul, number::mul),
                    Op::Div { a, b, c } => arith_op!(a, b, c, Div, number::div),
                    Op::Mod { a, b, c } => arith_op!(a, b, c, Mod, number::modulo),
                    Op::Pow { a, b, c } => arith_op!(a, b, c, Pow, |x, y| {
                        number::pow_with(self.limits.math_mode, x, y)
                    }),
                    Op::Neg { a, b } => {
                        let val = self.stack[base + usize::from(b)];
                        if let SlotVal::Number(x) = val {
                            self.stack[base + usize::from(a)] = SlotVal::Number(number::neg(x));
                        } else {
                            meta_step!(self.rt_negate_slow(proto, pc, a, b, val));
                        }
                    }
                    Op::Not { a, b } => {
                        self.stack[base + usize::from(a)] =
                            SlotVal::Boolean(!self.stack[base + usize::from(b)].is_truthy());
                    }
                    Op::Len { a, b } => {
                        let val = self.stack[base + usize::from(b)];
                        match val {
                            SlotVal::Table(t) => {
                                self.stack[base + usize::from(a)] =
                                    SlotVal::Number(self.heap.table(t).border() as f64);
                            }
                            SlotVal::String(s) => {
                                self.stack[base + usize::from(a)] =
                                    SlotVal::Number(self.heap.string(s).len() as f64);
                            }
                            _ => {
                                meta_step!(self.rt_len_slow(proto, pc, a, b, val));
                            }
                        }
                    }
                    Op::Concat { a, first, last } => {
                        meta_step!(self.rt_concat(pc, base, a, first, last));
                    }
                    Op::Jump { offset } => pc = pc.wrapping_add_signed(offset as isize),
                    Op::Eq {
                        b,
                        c,
                        expect,
                        clear,
                    } => {
                        let x = self.rk(proto, base, b);
                        let y = self.rk(proto, base, c);
                        let result = if x == y {
                            true
                        } else if matches!(
                            (x, y),
                            (SlotVal::Table(_), SlotVal::Table(_))
                                | (SlotVal::Userdata(_), SlotVal::Userdata(_))
                        ) {
                            match synced!(self.rt_eq_slow(pc, x, y))? {
                                None => false,
                                Some(CallStep::Done) => {
                                    pc = self.frames.last().expect("a running frame").pc;
                                    continue;
                                }
                                Some(CallStep::Frame) => continue 'frame,
                                Some(CallStep::Yielded) => {
                                    self.heap.fuel.left = state.fuel;
                                    return Ok(Exec::Yielded);
                                }
                            }
                        } else {
                            false
                        };
                        if clear & 1 != 0 {
                            self.stack[base + usize::from(b.0)] = SlotVal::Nil;
                        }
                        if clear & 2 != 0 {
                            self.stack[base + usize::from(c.0)] = SlotVal::Nil;
                        }
                        pc = Self::follow_jump(code, pc, result == expect);
                    }
                    Op::Lt {
                        b,
                        c,
                        expect,
                        clear,
                    } => {
                        let x = self.rk(proto, base, b);
                        let y = self.rk(proto, base, c);
                        let result = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => x < y,
                            _ => match synced!(self.rt_lt_slow(pc, x, y))? {
                                Ok(v) => v,
                                Err(CallStep::Done) => {
                                    pc = self.frames.last().expect("a running frame").pc;
                                    continue;
                                }
                                Err(CallStep::Frame) => continue 'frame,
                                Err(CallStep::Yielded) => {
                                    self.heap.fuel.left = state.fuel;
                                    return Ok(Exec::Yielded);
                                }
                            },
                        };
                        if clear & 1 != 0 {
                            self.stack[base + usize::from(b.0)] = SlotVal::Nil;
                        }
                        if clear & 2 != 0 {
                            self.stack[base + usize::from(c.0)] = SlotVal::Nil;
                        }
                        pc = Self::follow_jump(code, pc, result == expect);
                    }
                    Op::Le {
                        b,
                        c,
                        expect,
                        clear,
                    } => {
                        let x = self.rk(proto, base, b);
                        let y = self.rk(proto, base, c);
                        let result = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => x <= y,
                            _ => match synced!(self.rt_le_slow(pc, x, y))? {
                                Ok(v) => v,
                                Err(CallStep::Done) => {
                                    pc = self.frames.last().expect("a running frame").pc;
                                    continue;
                                }
                                Err(CallStep::Frame) => continue 'frame,
                                Err(CallStep::Yielded) => {
                                    self.heap.fuel.left = state.fuel;
                                    return Ok(Exec::Yielded);
                                }
                            },
                        };
                        if clear & 1 != 0 {
                            self.stack[base + usize::from(b.0)] = SlotVal::Nil;
                        }
                        if clear & 2 != 0 {
                            self.stack[base + usize::from(c.0)] = SlotVal::Nil;
                        }
                        pc = Self::follow_jump(code, pc, result == expect);
                    }
                    Op::Test { a, expect, clear } => {
                        let slot = &mut self.stack[base + usize::from(a)];
                        let truthy = slot.is_truthy();
                        if clear {
                            *slot = SlotVal::Nil;
                        }
                        pc = Self::follow_jump(code, pc, truthy == expect);
                    }
                    Op::Call {
                        func,
                        args,
                        results,
                    } => {
                        match synced!(self.rt_call(
                            proto,
                            frame,
                            pc,
                            (func, args, results),
                            host_cache.as_deref_mut()
                        ))? {
                            CallStep::Frame => continue 'frame,
                            CallStep::Yielded => return Ok(Exec::Yielded),
                            CallStep::Done => continue,
                        }
                    }
                    Op::TailCall { func, args } => {
                        match synced!(self.rt_tailcall(
                            proto,
                            frame,
                            pc,
                            (func, args),
                            host_cache.as_deref_mut()
                        ))? {
                            ReturnStep::Continue => continue 'frame,
                            ReturnStep::Returned => return Ok(Exec::Returned),
                            ReturnStep::Yielded => return Ok(Exec::Yielded),
                        }
                    }
                    Op::Return { first, count } => {
                        let first = base + usize::from(first);
                        let count = if count == 0 {
                            self.top - first
                        } else {
                            usize::from(count) - 1
                        };
                        if count == 1 && frame.want == 1 && frame.flags == 0 {
                            self.frames.pop();
                            let value = self.stack[first];
                            self.stack[frame.slot] = value;
                            let caller = *self.frames.last().expect("a caller");
                            let caller_top = caller.base + usize::from(caller.registers);
                            if frame.slot + 1 < caller_top {
                                if self.stack.len() >= caller_top {
                                    self.stack[frame.slot + 1..caller_top].fill(SlotVal::Nil);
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
                                self.heap.fuel.left = state.fuel;
                                return Ok(Exec::Returned);
                            }
                            ReturnStep::Yielded => {
                                self.heap.fuel.left = state.fuel;
                                return Ok(Exec::Yielded);
                            }
                        }
                    }
                    Op::ForPrep { a, offset } => {
                        let a = base + usize::from(a);
                        let (start, limit, step) =
                            match (self.stack[a], self.stack[a + 1], self.stack[a + 2]) {
                                (
                                    SlotVal::Number(start),
                                    SlotVal::Number(limit),
                                    SlotVal::Number(step),
                                ) => (start, limit, step),
                                (v0, v1, v2) => {
                                    let start = loc!(self.coerce_number(v0), pc);
                                    let limit = loc!(self.coerce_number(v1), pc);
                                    let step = loc!(self.coerce_number(v2), pc);
                                    let (Some(start), Some(limit), Some(step)) =
                                        (start, limit, step)
                                    else {
                                        let message = if start.is_none() {
                                            "'for' initial value must be a number"
                                        } else if limit.is_none() {
                                            "'for' limit must be a number"
                                        } else {
                                            "'for' step must be a number"
                                        };
                                        self.heap.fuel.left = state.fuel;
                                        let error = self.error(message);
                                        return Err(self.locate(error, Some(pc)));
                                    };
                                    (start, limit, step)
                                }
                            };
                        self.stack[a] = SlotVal::Number(start);
                        self.stack[a + 1] = SlotVal::Number(limit);
                        self.stack[a + 2] = SlotVal::Number(step);
                        if number::for_in_range(start, limit, step) {
                            self.stack[a + 3] = SlotVal::Number(start);
                        } else {
                            pc = pc.wrapping_add_signed(offset as isize);
                        }
                    }
                    Op::ForLoop { a, offset } => {
                        let a = base + usize::from(a);
                        let (SlotVal::Number(index), SlotVal::Number(limit), SlotVal::Number(step)) =
                            (self.stack[a], self.stack[a + 1], self.stack[a + 2])
                        else {
                            unreachable!("the loop's prep made numbers")
                        };
                        let index = number::add(index, step);
                        let more = number::for_in_range(index, limit, step);
                        self.stack[a] = SlotVal::Number(index);
                        if more {
                            self.stack[a + 3] = SlotVal::Number(index);
                            pc = pc.wrapping_add_signed(offset as isize);
                        }
                    }
                    Op::ForEachLoop { a, offset } => {
                        let a = base + usize::from(a);
                        let control = self.stack[a + 3];
                        if !control.is_nil() {
                            self.stack[a + 2] = control;
                            pc = pc.wrapping_add_signed(offset as isize);
                        }
                    }
                    Op::SetList {
                        table,
                        count,
                        start,
                    } => {
                        let t = base + usize::from(table);
                        let count = if count == 0 {
                            self.top - t - 1
                        } else {
                            usize::from(count) - 1
                        };
                        let SlotVal::Table(id) = self.stack[t] else {
                            unreachable!("a table constructor's table")
                        };
                        loc!(self.charge_fuel((count / VALUES_PER_FUEL) as u64), pc);
                        for i in 0..count {
                            let key = SlotVal::Number((start as usize + i) as f64);
                            let value = self.stack[t + 1 + i];
                            loc!(self.raw_set_checked(id, key, value), pc);
                        }
                        loc!(self.restore_frame_top(), pc);
                    }
                    Op::Closure { a, proto: index } => {
                        let child = proto.protos[index as usize].clone();
                        let f = loc!(self.rt_closure(base, child), pc);
                        self.stack[base + usize::from(a)] = SlotVal::Function(f);
                    }
                    Op::VarArg { a, count } => {
                        loc!(self.rt_vararg(base, a, count), pc);
                    }
                }
            }
        }
    }

    #[inline(always)]
    pub(super) fn rk(&self, proto: &ProtoInstance, base: usize, rk: Rk) -> SlotVal {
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
            let Op::Jump { offset } = code[pc] else {
                unreachable!("a test is followed by a jump")
            };
            (pc + 1).wrapping_add_signed(offset as isize)
        } else {
            pc + 1
        }
    }

    /// What a register held at an instruction, as Lua's messages name it (`("local", "a")`, `("global", "x")`, ...).
    pub(crate) fn describe_register(
        &mut self,
        proto: &ProtoInstance,
        pc: usize,
        register: u8,
    ) -> Option<(&'static str, Vec<u8>)> {
        let limit = self.heap.fuel.affordable(VALUES_PER_FUEL);
        let units = std::cell::Cell::new(1usize);
        let afford = |more: usize| {
            units.set(units.get().saturating_add(more));
            crate::work::visit(crate::work::Work::Slots, more);
            units.get() <= limit
        };
        let named = self.scan_register(proto, pc, register, &afford);
        if units.get() > limit {
            let _ = self.heap.fuel.exhaust();
            return None;
        }
        self.heap.fuel.left -= (units.get() / VALUES_PER_FUEL) as u64;
        named
    }

    /// `describe_register`'s scan; `afford(units)` counts work about to be done, false when it is not paid for.
    fn scan_register(
        &self,
        proto: &ProtoInstance,
        pc: usize,
        register: u8,
        afford: &dyn Fn(usize) -> bool,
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
                .filter(|l| afford(l.name.len()))
                .map(|l| l.name.clone())
        };
        let constant = |k: usize| match proto.constants[k] {
            SlotVal::String(s) if afford(self.heap.string(s).len()) => {
                Some(self.heap.string(s).to_vec())
            }
            _ => None,
        };
        let mut register = register;
        let mut i = pc.min(proto.code.len());
        'register: loop {
            if let Some(name) = local_name(register) {
                return Some(("local", name.into_vec()));
            }
            while i > 0 {
                if !afford(1) {
                    return None;
                }
                i -= 1;
                let r = usize::from(register);
                let within = |first: u8, count: usize| {
                    usize::from(first) <= r && r < usize::from(first) + count
                };
                match proto.code[i] {
                    Op::GetGlobal { a, k, .. } if a == register => {
                        return constant(usize::from(k)).map(|n| ("global", n));
                    }
                    Op::GetGlobalLong { a, k } if a == register => {
                        return constant(k as usize).map(|n| ("global", n));
                    }
                    Op::GetField { a, k, .. } if a == register => {
                        return constant(usize::from(k)).map(|n| ("field", n));
                    }
                    Op::GetTable { a, key, .. } if a == register => {
                        return (key.0 >= Rk::CONSTANT)
                            .then(|| {
                                constant(usize::from(key.0 - Rk::CONSTANT)).map(|n| ("field", n))
                            })
                            .flatten();
                    }
                    Op::SelfField { a, k, .. } if a == register => {
                        return constant(usize::from(k)).map(|n| ("method", n));
                    }
                    Op::SelfMethod { a, key, .. } if a == register => {
                        return (key.0 >= Rk::CONSTANT)
                            .then(|| {
                                constant(usize::from(key.0 - Rk::CONSTANT)).map(|n| ("method", n))
                            })
                            .flatten();
                    }
                    Op::GetUpvalue { a, upvalue } if a == register => {
                        return proto
                            .upvalue_names
                            .get(usize::from(upvalue))
                            .filter(|n| afford(n.len()))
                            .map(|n| ("upvalue", n.to_vec()));
                    }
                    Op::GetCell { a, cell } if a == register => {
                        return local_name(cell).map(|n| ("local", n.into_vec()));
                    }
                    Op::Move { a, b } if a == register => {
                        register = b;
                        continue 'register;
                    }
                    Op::LoadK { a, .. }
                    | Op::LoadBool { a, .. }
                    | Op::NewCell { a }
                    | Op::NewTable { a, .. }
                    | Op::Add { a, .. }
                    | Op::Sub { a, .. }
                    | Op::Mul { a, .. }
                    | Op::Div { a, .. }
                    | Op::Mod { a, .. }
                    | Op::Pow { a, .. }
                    | Op::Neg { a, .. }
                    | Op::Not { a, .. }
                    | Op::Len { a, .. }
                    | Op::Concat { a, .. }
                    | Op::Closure { a, .. }
                        if a == register =>
                    {
                        return None;
                    }
                    Op::SelfMethod { a, .. } | Op::SelfField { a, .. } if within(a, 2) => {
                        return None;
                    }
                    Op::LoadNil { a, count } if within(a, usize::from(count) + 1) => return None,
                    Op::ForPrep { a, .. } | Op::ForLoop { a, .. } if within(a, 4) => return None,
                    Op::ForEachLoop { a, .. } if within(a, 4) => return None,
                    Op::Call { func: a, .. }
                    | Op::TailCall { func: a, .. }
                    | Op::VarArg { a, .. }
                        if usize::from(a) <= r =>
                    {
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
    pub(crate) fn callee(&mut self) -> Option<(&'static str, Vec<u8>)> {
        let frame = *self.frames.last()?;
        match self.call_site {
            CallSite::Call { register } => {
                let (proto, pc) = (
                    self.frame_proto(frame.function).clone(),
                    frame.pc.checked_sub(1)?,
                );
                self.describe_register(&proto, pc, register)
            }
            CallSite::Tail => {
                if let Some(event) = frame.metamethod {
                    return Some(("metamethod", event.as_bytes().to_vec()));
                }
                if frame.is_boundary() || frame.is_native_caller() || self.frames.len() < 2 {
                    return None;
                }
                let caller = self.frames[self.frames.len() - 2];
                let (proto, pc) = (
                    self.frame_proto(caller.function).clone(),
                    caller.pc.checked_sub(1)?,
                );
                let (Op::Call { func, .. } | Op::TailCall { func, .. }) = *proto.code.get(pc)?
                else {
                    return None;
                };
                self.describe_register(&proto, pc, func)
            }
            CallSite::Meta { event } => Some(("metamethod", event.as_bytes().to_vec())),
            CallSite::Native | CallSite::None => None,
        }
    }

    /// Names the register an error was about (`local 'a'`, `upvalue 'u'`, `global 'x'`, `field 'y'`, `method 'z'`),
    /// as Lua's messages do.
    pub(super) fn name_error(
        &mut self,
        error: LuaError,
        proto: &ProtoInstance,
        pc: usize,
        register: u8,
    ) -> LuaError {
        let message = match &error {
            LuaError::Runtime(thrown) if !thrown.located => match thrown.value {
                Value::String(message) => message.0.to_local(),
                _ => return error,
            },
            _ => return error,
        };
        let Some((kind, n)) = self.describe_register(proto, pc, register) else {
            return error;
        };
        if let Err(limit) = self.charge_fuel(1 + n.len() as u64 / 16) {
            return limit;
        }
        let text = self.heap.string(message);
        let Some(article) = find(text, b" a ").or_else(|| find(text, b" an ")) else {
            return error;
        };
        let mut rewritten = text[..article].to_vec();
        rewritten.extend_from_slice(format!(" {kind} '").as_bytes());
        rewritten.extend_from_slice(crate::c_string_prefix(&n));
        rewritten.extend_from_slice(b"' (");
        rewritten.extend_from_slice(&text[article + 1..]);
        rewritten.push(b')');
        match self.heap.intern(&rewritten) {
            Ok(s) => LuaError::runtime(
                self.to_value(SlotVal::String(s)),
                Traceback::default(),
                false,
            ),
            Err(e) => e,
        }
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
            let function = function.0.to_local();
            let Function::Lua { proto, .. } = vm.heap.functions.get_mut(function) else {
                unreachable!()
            };
            let proto = Arc::get_mut(proto).unwrap();
            let code = &mut Arc::get_mut(&mut proto.template).unwrap().code;
            let closure = code
                .iter()
                .rposition(|op| matches!(op, Op::Closure { .. }))
                .unwrap();
            let Op::NewCell { a } = code[closure - 1] else {
                panic!("captured local declaration")
            };
            // Stop just before the closure is built, while the fresh cell's initial value is live.
            code[closure] = Op::Return { first: a, count: 2 };
            vm.push(SlotVal::Function(function)).unwrap();
            vm.push_frame(function, 0, 0, 1, FRAME_BOUNDARY).unwrap();
            assert!(matches!(vm.execute(), Ok(Exec::Returned)));
            let SlotVal::Cell(cell) = vm.stack[0] else {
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
                (SlotVal::Nil, Value::Nil),
                "{stress:?}"
            );
        }
    }
}
