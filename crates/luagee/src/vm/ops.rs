//! Runtime operations shared by bytecode dispatch and compiled Lua frames.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::cont::{CallStep, ContKind, IndexStep, ReturnStep, SetIndexStep};
use super::{
    ALLOCATION_FUEL, CallSite, Frame, GcStress, HostCache, LuaError, Pending, VALUES_PER_FUEL, Vm,
};
use crate::heap::{Function, NativeFn, ResumableBuiltin};
use crate::number;
use crate::proto::{ArithOp, Capture, Op, ProtoInstance, Rk};
use crate::value::{LocalHandle, SlotVal};

pub(super) struct RunState {
    pub(super) fuel: u64,
    pub(super) need_gc: bool,
}

impl RunState {
    #[inline(always)]
    pub(super) fn new(vm: &Vm) -> Self {
        Self {
            fuel: vm.heap.fuel.left,
            need_gc: vm.heap.memory >= vm.gc_threshold,
        }
    }

    #[inline(always)]
    fn synced<T>(&mut self, vm: &mut Vm, run: impl FnOnce(&mut Vm) -> T) -> T {
        vm.heap.fuel.left = self.fuel;
        let result = run(vm);
        *self = Self::new(vm);
        result
    }
}

impl Vm {
    /// Save the continuation PC before an operation that can call back into Lua.
    #[inline(always)]
    pub(super) fn save_pc(&mut self, pc: usize) {
        self.frames.last_mut().expect("a running frame").pc = pc;
    }

    /// Pays for an instruction and advances the collector at the same point for either backend.
    #[inline(always)]
    pub(super) fn rt_safepoint(
        &mut self,
        state: &mut RunState,
        code: &[Op],
        pc: usize,
    ) -> Result<(), LuaError> {
        if state.fuel == 0 {
            self.heap.fuel.left = 0;
            self.save_pc(pc);
            return Err(LuaError::Limit(self.heap.fuel.limit));
        }
        state.fuel -= 1;
        if state.need_gc {
            let defer = !self.gc_requested
                && self.gc_stress == GcStress::Off
                && self.heap.memory <= self.heap.cap
                && matches!(
                    code[pc],
                    Op::Test { clear: true, .. }
                        | Op::Eq { clear: 1.., .. }
                        | Op::Lt { clear: 1.., .. }
                        | Op::Le { clear: 1.., .. }
                );
            if !defer {
                self.save_pc(pc);
                state
                    .synced(self, Vm::gc_point)
                    .map_err(|error| self.locate(error, Some(pc)))?;
            }
        }
        Ok(())
    }

    #[inline(always)]
    pub(super) fn rt_get_table(
        &mut self,
        state: &mut RunState,
        proto: &ProtoInstance,
        pc: usize,
        base: usize,
        (a, table, key): (u8, u8, Rk),
    ) -> Result<CallStep, LuaError> {
        let object = self.stack[base + usize::from(table)];
        let key = self.rk(proto, base, key);
        if let SlotVal::Table(t) = object {
            if let SlotVal::Number(n) = key {
                if let Some(index) = number::to_array_index(n) {
                    if let Some(&value) = self.heap.tables.get(t).array().get(index) {
                        if !value.is_nil() {
                            self.stack[base + usize::from(a)] = value;
                            return Ok(CallStep::Done);
                        }
                    }
                }
            }
            let value = self.heap.raw_get(t, key);
            if !value.is_nil() {
                self.stack[base + usize::from(a)] = value;
                return Ok(CallStep::Done);
            }
            state.synced(self, |vm| vm.rt_get_table_miss(t, key, pc, a, None))
        } else {
            state.synced(self, |vm| {
                vm.rt_index_named(proto, pc, object, key, table, a, None)
            })
        }
    }

    #[inline(always)]
    pub(super) fn rt_set_table(
        &mut self,
        state: &mut RunState,
        proto: &ProtoInstance,
        pc: usize,
        base: usize,
        (table, key, value): (u8, Rk, Rk),
    ) -> Result<CallStep, LuaError> {
        let object = self.stack[base + usize::from(table)];
        let key = self.rk(proto, base, key);
        let value = self.rk(proto, base, value);
        if let (SlotVal::Table(t), SlotVal::Number(n)) = (object, key) {
            if let Some(index) = number::to_array_index(n) {
                if state.fuel > 0 {
                    let table = self.heap.tables.get_mut(t);
                    let has_meta = table.metatable.is_some();
                    if let Some(slot) = table.array_mut().get_mut(index) {
                        if !has_meta || !slot.is_nil() {
                            *slot = value;
                            state.fuel -= 1;
                            self.heap.barrier(value);
                            if self.heap.phase == crate::heap::Phase::Marking
                                && has_meta
                                && self.heap.weak_mode(t) != crate::table::WeakMode::Strong
                            {
                                self.heap.weak_dirty = true;
                            }
                            return Ok(CallStep::Done);
                        }
                    }
                }
            }
        }
        state.synced(self, |vm| match object {
            SlotVal::Table(t) if vm.heap.table(t).metatable.is_none() => {
                vm.raw_set_checked(t, key, value)
                    .map_err(|error| vm.locate(error, Some(pc)))?;
                Ok(CallStep::Done)
            }
            _ => vm.rt_set_index_named(proto, pc, object, key, value, table),
        })
    }

    #[inline]
    pub(super) fn rt_concat(
        &mut self,
        pc: usize,
        base: usize,
        a: u8,
        first: u8,
        last: u8,
    ) -> Result<CallStep, LuaError> {
        self.save_pc(pc);
        let accumulated = self.stack[base + usize::from(last)];
        self.concat_step_cont(a, first, last, accumulated)
    }

    #[inline(always)]
    fn rt_resolve_call(
        &mut self,
        proto: &ProtoInstance,
        frame: Frame,
        pc: usize,
        func: u8,
        args: u8,
    ) -> Result<(usize, LocalHandle, usize), LuaError> {
        let slot = frame.base + usize::from(func);
        let count = if args == 0 {
            self.top - slot - 1
        } else {
            usize::from(args) - 1
        };
        self.save_pc(pc);
        let (function, count) = match self.stack[slot] {
            SlotVal::Function(f) => (f, count),
            _ => {
                self.stack.truncate(slot + 1 + count);
                self.callable(slot, count).map_err(|error| {
                    let error = self.name_error(error, proto, pc - 1, func);
                    self.locate(error, Some(pc))
                })?
            }
        };
        Ok((slot, function, count))
    }

    #[inline(always)]
    pub(super) fn rt_call(
        &mut self,
        proto: &ProtoInstance,
        frame: Frame,
        pc: usize,
        (func, args, results): (u8, u8, u8),
        host_cache: Option<&mut HostCache>,
    ) -> Result<CallStep, LuaError> {
        let (slot, function, count) = self.rt_resolve_call(proto, frame, pc, func, args)?;
        let want = i32::from(results) - 1;
        let site = CallSite::Call { register: func };
        match self.heap.functions.get(function) {
            Function::Lua { .. } => {
                self.push_frame(function, slot, count, want, 0)
                    .map_err(|error| self.locate(error, Some(pc)))?;
                Ok(CallStep::Frame)
            }
            Function::Native {
                function: NativeFn::Resumable(builtin),
                ..
            } => self
                .start_resumable_builtin(*builtin, slot, count, want, site)
                .map_err(|error| self.locate(error, Some(pc))),
            Function::Native { .. } => {
                self.stack.truncate(slot + 1 + count);
                let produced = self
                    .call_native_cached(function, slot, count, site, host_cache)
                    .map_err(|error| self.locate(error, Some(pc)))?;
                if self.yielding {
                    self.suspend_yield(slot, want);
                    return Ok(CallStep::Yielded);
                }
                self.place_results(slot, produced, slot, want)
                    .map_err(|error| self.locate(error, Some(pc)))?;
                self.restore_frame_top()
                    .map_err(|error| self.locate(error, Some(pc)))?;
                Ok(CallStep::Done)
            }
        }
    }

    #[inline(always)]
    pub(super) fn rt_tailcall(
        &mut self,
        proto: &ProtoInstance,
        frame: Frame,
        pc: usize,
        (func, args): (u8, u8),
        host_cache: Option<&mut HostCache>,
    ) -> Result<ReturnStep, LuaError> {
        let (slot, function, count) = self.rt_resolve_call(proto, frame, pc, func, args)?;
        match self.heap.functions.get(function) {
            Function::Lua { .. } => {
                self.stack.copy_within(slot..slot + 1 + count, frame.slot);
                self.stack.truncate(frame.slot + 1 + count);
                let caller = self.frames.pop().expect("a running frame");
                if let Err(error) =
                    self.push_frame(function, frame.slot, count, frame.want, caller.flags)
                {
                    self.frames.push(caller);
                    return Err(self.locate(error, Some(pc)));
                }
                self.frames
                    .last_mut()
                    .expect("the frame just pushed")
                    .metamethod = caller.metamethod;
                Ok(ReturnStep::Continue)
            }
            Function::Native {
                function: NativeFn::Resumable(builtin),
                ..
            } => self.tail_call_resumable(*builtin, slot, count, pc),
            Function::Native { .. } => {
                self.stack.truncate(slot + 1 + count);
                let produced = self
                    .call_native_cached(function, slot, count, CallSite::Tail, host_cache)
                    .map_err(|error| self.locate_tail(error))?;
                if self.yielding {
                    self.suspend_yield(slot, -1);
                    return Ok(ReturnStep::Yielded);
                }
                self.return_from_frame(slot, produced)
            }
        }
    }

    #[inline]
    pub(super) fn rt_vararg(&mut self, base: usize, a: u8, count: u8) -> Result<(), LuaError> {
        let (start, available) = self.frames.last().expect("a running frame").varargs;
        let a = base + usize::from(a);
        let wanted = if count == 0 {
            available
        } else {
            usize::from(count) - 1
        };
        self.charge_fuel((wanted / VALUES_PER_FUEL) as u64)?;
        if a + wanted > self.stack.len() {
            self.set_stack(a + wanted)?;
        }
        for i in 0..wanted {
            self.stack[a + i] = if i < available {
                self.stack[start + i]
            } else {
                SlotVal::Nil
            };
        }
        if count == 0 {
            self.top = a + wanted;
        }
        Ok(())
    }

    // --- metamethod-aware operations -------------------------------------------------------------------------

    /// `object[key]`, with `__index`.
    pub(crate) fn index(&mut self, object: SlotVal, key: SlotVal) -> Result<SlotVal, LuaError> {
        let mut object = object;
        let mut watched = None;
        for _ in 0..100 {
            let handler = match object {
                SlotVal::Table(t) => {
                    let value = self.heap.raw_get(t, key);
                    if !value.is_nil() {
                        return Ok(value);
                    }
                    if watched.is_none() {
                        watched = self.missing_namespace(t);
                    }
                    match self.heap.table(t).metatable {
                        Some(mt) => self.heap.raw_get(mt, SlotVal::String(self.names.index)),
                        None => {
                            self.report_missing(watched, key);
                            return Ok(SlotVal::Nil);
                        }
                    }
                }
                _ => {
                    let handler = self.metamethod(object, self.names.index);
                    if handler.is_nil() {
                        return Err(
                            self.error(format!("attempt to index a {} value", object.type_name()))
                        );
                    }
                    handler
                }
            };
            match handler {
                SlotVal::Nil => {
                    self.report_missing(watched, key);
                    return Ok(SlotVal::Nil);
                }
                SlotVal::Function(_) => {
                    let result = self.call_metamethod(handler, &[object, key], "__index");
                    if !matches!(result, Ok(value) if !value.is_nil()) {
                        self.report_missing(watched, key);
                    }
                    return result;
                }
                _ => object = handler,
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
            let handler = match object {
                SlotVal::Table(t) => {
                    let present = !self.heap.raw_get(t, key).is_nil();
                    let handler = match self.heap.table(t).metatable {
                        Some(mt) if !present => {
                            self.heap.raw_get(mt, SlotVal::String(self.names.newindex))
                        }
                        _ => SlotVal::Nil,
                    };
                    if handler.is_nil() {
                        return self.raw_set_checked(t, key, value);
                    }
                    handler
                }
                _ => {
                    let handler = self.metamethod(object, self.names.newindex);
                    if handler.is_nil() {
                        return Err(
                            self.error(format!("attempt to index a {} value", object.type_name()))
                        );
                    }
                    handler
                }
            };
            if let SlotVal::Function(_) = handler {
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
    pub(super) fn rt_arith_slow(
        &mut self,
        proto: &ProtoInstance,
        pc: usize,
        op: ArithOp,
        dst: u8,
        operands: (Rk, Rk),
        values: (SlotVal, SlotVal),
    ) -> Result<CallStep, LuaError> {
        let (b, c) = operands;
        let (x, y) = values;
        self.save_pc(pc);
        if let (Some(nx), Some(ny)) = (
            self.coerce_number(x)
                .map_err(|e| self.locate(e, Some(pc)))?,
            self.coerce_number(y)
                .map_err(|e| self.locate(e, Some(pc)))?,
        ) {
            let base = self.frames.last().expect("a running frame").base;
            self.stack[base + usize::from(dst)] = SlotVal::Number(self.arith_numbers(op, nx, ny));
            return Ok(CallStep::Done);
        }
        let event = self.arith_event(op);
        let mut handler = self.metamethod(x, event);
        if handler.is_nil() {
            handler = self.metamethod(y, event);
        }
        if handler.is_nil() {
            let (culprit_rk, culprit_val) = match self.coerce_number(x) {
                Ok(Some(_)) => (c, y),
                Ok(None) => (b, x),
                Err(limit) => return Err(limit),
            };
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
    pub(super) fn rt_negate_slow(
        &mut self,
        proto: &ProtoInstance,
        pc: usize,
        dst: u8,
        reg: u8,
        val: SlotVal,
    ) -> Result<CallStep, LuaError> {
        self.save_pc(pc);
        if let Some(x) = self
            .coerce_number(val)
            .map_err(|e| self.locate(e, Some(pc)))?
        {
            let base = self.frames.last().expect("a running frame").base;
            self.stack[base + usize::from(dst)] = SlotVal::Number(number::neg(x));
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
    pub(super) fn rt_len_slow(
        &mut self,
        proto: &ProtoInstance,
        pc: usize,
        dst: u8,
        reg: u8,
        val: SlotVal,
    ) -> Result<CallStep, LuaError> {
        self.save_pc(pc);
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
            &[val, SlotVal::Nil],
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
        match a {
            SlotVal::String(s) => Ok(SlotVal::Number(self.heap.string(s).len() as f64)),
            SlotVal::Table(t) => Ok(SlotVal::Number(self.heap.table(t).border() as f64)),
            _ => {
                let handler = self.metamethod(a, self.names.len);
                if handler.is_nil() {
                    return Err(self.error(format!(
                        "attempt to get length of a {} value",
                        a.type_name()
                    )));
                }
                self.call_metamethod(handler, &[a, SlotVal::Nil], "__len")
            }
        }
    }

    /// Raw equality: numbers by value, everything else by identity (strings are interned).
    #[inline]
    pub(crate) fn raw_equal(a: SlotVal, b: SlotVal) -> bool {
        a == b
    }

    pub(crate) fn equal(&mut self, a: SlotVal, b: SlotVal) -> Result<bool, LuaError> {
        if a == b {
            return Ok(true);
        }
        match (a, b) {
            (SlotVal::Table(_), SlotVal::Table(_))
            | (SlotVal::Userdata(_), SlotVal::Userdata(_)) => {
                let first = self.metamethod(a, self.names.eq);
                if first.is_nil() || first != self.metamethod(b, self.names.eq) {
                    return Ok(false);
                }
                Ok(self.call_metamethod(first, &[a, b], "__eq")?.is_truthy())
            }
            _ => Ok(false),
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
        if !first.is_nil()
            && first == self.metamethod(b, event)
            && std::mem::discriminant(&a) == std::mem::discriminant(&b)
        {
            first
        } else {
            SlotVal::Nil
        }
    }

    /// Pays for comparing two strings: up to the shorter one's bytes.
    fn charge_compare(&mut self, x: LocalHandle, y: LocalHandle) -> Result<(), LuaError> {
        let length = self.heap.string(x).len().min(self.heap.string(y).len());
        self.charge_fuel(length as u64 / 16)
    }

    pub(crate) fn less_than(&mut self, a: SlotVal, b: SlotVal) -> Result<bool, LuaError> {
        match (a, b) {
            (SlotVal::Number(x), SlotVal::Number(y)) => Ok(x < y),
            (SlotVal::String(x), SlotVal::String(y)) => {
                self.charge_compare(x, y)?;
                Ok(self.heap.string(x) < self.heap.string(y))
            }
            _ => {
                let handler = self.order_handler(a, b, self.names.lt);
                if handler.is_nil() {
                    return Err(self.compare_error(a, b));
                }
                Ok(self.call_metamethod(handler, &[a, b], "__lt")?.is_truthy())
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn rt_eq_slow(
        &mut self,
        pc: usize,
        x: SlotVal,
        y: SlotVal,
    ) -> Result<Option<CallStep>, LuaError> {
        let first = self.metamethod(x, self.names.eq);
        if first.is_nil() || first != self.metamethod(y, self.names.eq) {
            return Ok(None);
        }
        self.save_pc(pc);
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
    pub(super) fn rt_lt_slow(
        &mut self,
        pc: usize,
        x: SlotVal,
        y: SlotVal,
    ) -> Result<Result<bool, CallStep>, LuaError> {
        if let (SlotVal::String(sx), SlotVal::String(sy)) = (x, y) {
            self.charge_compare(sx, sy)
                .map_err(|e| self.locate(e, Some(pc)))?;
            return Ok(Ok(self.heap.string(sx) < self.heap.string(sy)));
        }
        self.save_pc(pc);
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
    pub(super) fn rt_le_slow(
        &mut self,
        pc: usize,
        x: SlotVal,
        y: SlotVal,
    ) -> Result<Result<bool, CallStep>, LuaError> {
        if let (SlotVal::String(sx), SlotVal::String(sy)) = (x, y) {
            self.charge_compare(sx, sy)
                .map_err(|e| self.locate(e, Some(pc)))?;
            return Ok(Ok(self.heap.string(sx) <= self.heap.string(sy)));
        }
        self.save_pc(pc);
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
            let stringy = |v: SlotVal| matches!(v, SlotVal::String(_) | SlotVal::Number(_));
            if stringy(left) && stringy(accumulated) {
                let mut start = i - 1;
                while start > first && stringy(self.stack[start - 1]) {
                    start -= 1;
                }
                accumulated = self.with_buf(|vm, buf| {
                    for j in start..i {
                        buf.extend_value(vm, vm.stack[j])?;
                    }
                    buf.extend_value(vm, accumulated)?;
                    vm.new_string_slot(buf.as_slice())
                })?;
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
    pub(super) fn try_get_field_fast(
        &self,
        proto: &ProtoInstance,
        t: LocalHandle,
        key: SlotVal,
        cache: u16,
    ) -> Option<SlotVal> {
        let SlotVal::String(ks) = key else {
            unreachable!("field op always uses a string constant key")
        };
        let tbl = self.heap.tables.get(t);
        let hint = proto.caches[usize::from(cache)].load(Ordering::Relaxed) as usize;
        if let Some(entry) = tbl.entries_get(hint) {
            if matches!(entry.key, SlotVal::String(ek) if ek == ks) && !entry.value.is_nil() {
                return Some(entry.value);
            }
        }
        None
    }

    #[cold]
    #[inline(never)]
    pub(super) fn rt_get_table_miss(
        &mut self,
        t: LocalHandle,
        key: SlotVal,
        pc: usize,
        dst: u8,
        self_receiver: Option<SlotVal>,
    ) -> Result<CallStep, LuaError> {
        if self.heap.table(t).metatable.is_some() {
            self.save_pc(pc);
            return self
                .index_cont_inner(SlotVal::Table(t), key, dst, self_receiver)
                .map_err(|e| self.locate(e, Some(pc)));
        }
        self.report_missing(self.missing_namespace(t), key);
        let base = self.frames.last().expect("a running frame").base;
        if let Some(receiver) = self_receiver {
            self.stack[base + usize::from(dst) + 1] = receiver;
        }
        self.stack[base + usize::from(dst)] = SlotVal::Nil;
        Ok(CallStep::Done)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rt_get_field_miss(
        &mut self,
        proto: &ProtoInstance,
        pc: usize,
        t: LocalHandle,
        key: SlotVal,
        cache: u16,
        dst: u8,
        self_receiver: Option<SlotVal>,
    ) -> Result<CallStep, LuaError> {
        let SlotVal::String(s) = key else {
            unreachable!("field op always uses a string constant key")
        };
        let hash = self.heap.strings.get(s).hash;
        let (value, found) = self.heap.tables.get(t).get_string_with_slot(key, hash);
        if let Some(slot) = found {
            proto.caches[usize::from(cache)].store(slot as u32, Ordering::Relaxed);
        }
        if !value.is_nil() {
            let base = self.frames.last().expect("a running frame").base;
            if let Some(receiver) = self_receiver {
                self.stack[base + usize::from(dst) + 1] = receiver;
            }
            self.stack[base + usize::from(dst)] = value;
            return Ok(CallStep::Done);
        }
        self.rt_get_table_miss(t, key, pc, dst, self_receiver)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rt_index_named(
        &mut self,
        proto: &ProtoInstance,
        pc: usize,
        object: SlotVal,
        key: SlotVal,
        reg: u8,
        dst: u8,
        self_receiver: Option<SlotVal>,
    ) -> Result<CallStep, LuaError> {
        self.save_pc(pc);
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
    pub(super) fn try_set_field_fast(
        &mut self,
        proto: &ProtoInstance,
        t: LocalHandle,
        key: SlotVal,
        value: SlotVal,
        cache: u16,
        state: &mut RunState,
    ) -> bool {
        let SlotVal::String(ks) = key else {
            unreachable!("field op always uses a string constant key")
        };
        let hint = proto.caches[usize::from(cache)].load(Ordering::Relaxed) as usize;
        if state.fuel > 0 && ks != self.names.mode {
            let tbl = self.heap.tables.get_mut(t);
            if let Some(entry) = tbl.entries_get_mut(hint) {
                if matches!(entry.key, SlotVal::String(ek) if ek == ks) && !entry.value.is_nil() {
                    entry.value = value;
                    state.fuel -= 1;
                    self.heap.barrier(value);
                    if self.heap.phase == crate::heap::Phase::Marking
                        && self.heap.weak_mode(t) != crate::table::WeakMode::Strong
                    {
                        self.heap.weak_dirty = true;
                    }
                    return true;
                }
            }
        }
        false
    }

    #[cold]
    #[inline(never)]
    pub(super) fn rt_set_field_slow(
        &mut self,
        t: LocalHandle,
        key: SlotVal,
        value: SlotVal,
        pc: usize,
        cache: Option<(&ProtoInstance, u16)>,
    ) -> Result<CallStep, LuaError> {
        if self.heap.table(t).metatable.is_none() {
            let written = self
                .raw_set_checked(t, key, value)
                .map_err(|e| self.locate(e, Some(pc)))?;
            if let (Some(slot), Some((proto, cache_idx))) = (written, cache) {
                proto.caches[usize::from(cache_idx)].store(slot as u32, Ordering::Relaxed);
            }
            return Ok(CallStep::Done);
        }
        self.save_pc(pc);
        match self
            .resolve_set_index_step(SlotVal::Table(t), key, value)
            .map_err(|e| self.locate(e, Some(pc)))?
        {
            SetIndexStep::Written(written) => {
                if let (Some(slot), Some((proto, cache_idx))) = (written, cache) {
                    proto.caches[usize::from(cache_idx)].store(slot as u32, Ordering::Relaxed);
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
    pub(super) fn rt_set_index_named(
        &mut self,
        proto: &ProtoInstance,
        pc: usize,
        object: SlotVal,
        key: SlotVal,
        value: SlotVal,
        reg: u8,
    ) -> Result<CallStep, LuaError> {
        self.save_pc(pc);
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
    fn suspend_yield(&mut self, slot: usize, want: i32) {
        self.yielding = false;
        self.heap.threads.get_mut(self.current).pending = Some(Pending {
            values: slot,
            slot,
            want,
        });
    }

    /// Executes a tail call to a resumable builtin out of line so `Vm::run` keeps a small native/wasm frame.
    #[cold]
    #[inline(never)]
    fn tail_call_resumable(
        &mut self,
        builtin: ResumableBuiltin,
        slot: usize,
        count: usize,
        pc: usize,
    ) -> Result<ReturnStep, LuaError> {
        self.charge_fuel(1 + (count / VALUES_PER_FUEL) as u64)
            .map_err(|e| self.locate(e, Some(pc)))?;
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
            Some(&(Op::Call { func, .. } | Op::TailCall { func, .. })) => {
                CallSite::Call { register: func }
            }
            _ => CallSite::Native,
        }
    }

    /// Returns `count` values from `first` out of the running frame, driving any waiting continuations.
    #[inline(never)]
    pub(super) fn return_from_frame(
        &mut self,
        first: usize,
        count: usize,
    ) -> Result<ReturnStep, LuaError> {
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

    // Closure construction does not reenter execution; keep its temporaries off recursive execution frames.
    #[inline(never)]
    pub(super) fn rt_closure(
        &mut self,
        base: usize,
        child: Arc<ProtoInstance>,
    ) -> Result<LocalHandle, LuaError> {
        self.charge_fuel(ALLOCATION_FUEL + (child.captures.len() / VALUES_PER_FUEL) as u64)?;
        let env = self.running_env();
        let function = self.frames.last().expect("a running frame").function;
        let stack = &self.stack;
        let captures = child.captures.len();
        self.heap.new_lua_function(captures, |functions| {
            crate::work::visit(crate::work::Work::Cells, captures);
            let parent_upvalues = match functions.get(function) {
                Function::Lua { upvalues, .. } => upvalues.as_ref(),
                Function::Native { .. } => unreachable!("a Lua frame"),
            };
            let upvalues: Box<[LocalHandle]> = child
                .captures
                .iter()
                .map(|capture| match *capture {
                    Capture::Register(r) => match stack[base + usize::from(r)] {
                        SlotVal::Cell(cell) => cell,
                        other => unreachable!("a captured local lives in a cell, found {other:?}"),
                    },
                    Capture::Upvalue(u) => parent_upvalues[usize::from(u)],
                })
                .collect();
            Function::Lua {
                proto: child,
                upvalues,
                env,
            }
        })
    }

    /// The running function's environment, read from the function itself (never a copy that `setfenv` could leave
    /// stale).
    #[inline(always)]
    pub(super) fn running_env(&self) -> LocalHandle {
        let function = self.frames.last().expect("a running frame").function;
        match self.heap.functions.get(function) {
            Function::Lua { env, .. } => *env,
            Function::Native { .. } => unreachable!("a frame runs a Lua function"),
        }
    }
}
