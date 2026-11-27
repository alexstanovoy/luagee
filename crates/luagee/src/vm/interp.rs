//! Bytecode dispatch loop, metamethod-aware operations, inline field caches, and register naming for error messages.

use std::rc::Rc;

use crate::heap::Function;
use crate::number;
use crate::proto::{ArithOp, Capture, Op, Proto, Rk};
use crate::value::{LocalHandle, SlotVal, Value};

use super::{
    ALLOCATION_FUEL, CallSite, Exec, LuaError, Pending, Protected, Traceback, VALUES_PER_FUEL, Vm,
    VmBuf,
};

/// Saves the running frame's position before an instruction's slow path, which may run a metamethod: what that
/// metamethod's `error(message, 2)` and a native's messages report.
macro_rules! save_pc {
    ($vm:ident, $pc:expr) => {
        $vm.frames.last_mut().expect("a running frame").pc = $pc
    };
}

#[derive(Clone, Copy)]
struct RunState {
    fuel: u64,
    need_gc: bool,
}

impl Vm {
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
                        return Err(self.error(format!(
                            "attempt to index a {} value",
                            Self::type_of(object)
                        )));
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
                        return Err(self.error(format!(
                            "attempt to index a {} value",
                            Self::type_of(object)
                        )));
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

    #[inline(never)]
    pub(crate) fn arith(
        &mut self,
        op: ArithOp,
        a: SlotVal,
        b: SlotVal,
    ) -> Result<SlotVal, LuaError> {
        if let (Some(x), Some(y)) = (self.coerce_number(a)?, self.coerce_number(b)?) {
            return Ok(SlotVal::Number(self.arith_numbers(op, x, y)));
        }
        let event = self.arith_event(op);
        let mut handler = self.metamethod(a, event);
        if handler.is_nil() {
            handler = self.metamethod(b, event);
        }
        if handler.is_nil() {
            let culprit = if self.coerce_number(a)?.is_some() {
                b
            } else {
                a
            };
            return Err(self.error(format!(
                "attempt to perform arithmetic on a {} value",
                Self::type_of(culprit)
            )));
        }
        self.call_metamethod(handler, &[a, b], Self::arith_event_name(op))
    }

    #[inline(never)]
    fn arith_slow(
        &mut self,
        proto: &Proto,
        pc: usize,
        op: ArithOp,
        operands: (Rk, Rk),
        values: (SlotVal, SlotVal),
    ) -> Result<SlotVal, LuaError> {
        let (b, c) = operands;
        let (x, y) = values;
        save_pc!(self, pc);
        let result = match self.arith(op, x, y) {
            Ok(value) => Ok(value),
            Err(error @ LuaError::Runtime(_)) => {
                let culprit = match self.coerce_number(x) {
                    Ok(Some(_)) => c,
                    Ok(None) => b,
                    Err(limit) => return Err(limit),
                };
                match culprit.0 {
                    r if r < Rk::CONSTANT => Err(self.name_error(error, proto, pc - 1, r as u8)),
                    _ => Err(error),
                }
            }
            Err(limit) => Err(limit),
        };
        result.map_err(|error| self.locate(error, Some(pc)))
    }

    pub(crate) fn negate(&mut self, a: SlotVal) -> Result<SlotVal, LuaError> {
        if let Some(x) = self.coerce_number(a)? {
            return Ok(SlotVal::Number(number::neg(x)));
        }
        let handler = self.metamethod(a, self.names.unm);
        if handler.is_nil() {
            return Err(self.error(format!(
                "attempt to perform arithmetic on a {} value",
                Self::type_of(a)
            )));
        }
        self.call_metamethod(handler, &[a, a], "__unm")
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
                        Self::type_of(a)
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

    fn compare_error(&mut self, a: SlotVal, b: SlotVal) -> LuaError {
        let (x, y) = (Self::type_of(a), Self::type_of(b));
        if x == y {
            self.error(format!("attempt to compare two {x} values"))
        } else {
            self.error(format!("attempt to compare {x} with {y}"))
        }
    }

    fn order_handler(&self, a: SlotVal, b: SlotVal, event: LocalHandle) -> SlotVal {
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

    pub(crate) fn less_equal(&mut self, a: SlotVal, b: SlotVal) -> Result<bool, LuaError> {
        match (a, b) {
            (SlotVal::Number(x), SlotVal::Number(y)) => Ok(x <= y),
            (SlotVal::String(x), SlotVal::String(y)) => {
                self.charge_compare(x, y)?;
                Ok(self.heap.string(x) <= self.heap.string(y))
            }
            _ => {
                let handler = self.order_handler(a, b, self.names.le);
                if !handler.is_nil() {
                    return Ok(self.call_metamethod(handler, &[a, b], "__le")?.is_truthy());
                }
                let handler = self.order_handler(b, a, self.names.lt);
                if !handler.is_nil() {
                    return Ok(!self.call_metamethod(handler, &[b, a], "__lt")?.is_truthy());
                }
                Err(self.compare_error(a, b))
            }
        }
    }

    /// Concatenates the stack's `first..=last`, right to left as Lua does. When an operand cannot be concatenated,
    /// `culprit` gets its slot, for the message to name it.
    fn concat(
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
                let mut buf = VmBuf::new();
                for j in start..i {
                    self.append_stringy(&mut buf, self.stack[j])?;
                }
                self.append_stringy(&mut buf, accumulated)?;
                accumulated = self.new_string_slot(buf.as_slice())?;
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
                        Self::type_of(value)
                    )));
                }
                accumulated = self.call_metamethod(handler, &[left, accumulated], "__concat")?;
                i -= 1;
            }
        }
        Ok(accumulated)
    }

    fn append_stringy(&mut self, buf: &mut VmBuf, value: SlotVal) -> Result<(), LuaError> {
        match value {
            SlotVal::String(s) => {
                let piece = self.heap.string_rc(s);
                buf.extend(self, &piece)
            }
            SlotVal::Number(n) => buf.extend(self, number::format(n).as_bytes()),
            _ => unreachable!("only strings and numbers are appended"),
        }
    }

    /// Polymorphic cached string-field read on a known table handle; populates `proto.caches[cache]` on miss.
    #[inline(always)]
    fn get_field_cached(
        &mut self,
        proto: &Proto,
        pc: usize,
        t: LocalHandle,
        key: SlotVal,
        cache: u16,
        state: &mut RunState,
    ) -> Result<SlotVal, LuaError> {
        let SlotVal::String(ks) = key else {
            unreachable!("field op always uses a string constant key")
        };
        let tbl = self.heap.tables.get(t);
        let hint = proto.caches[usize::from(cache)].get() as usize;
        if let Some(entry) = tbl.entries_get(hint) {
            if matches!(entry.key, SlotVal::String(ek) if ek == ks) && !entry.value.is_nil() {
                return Ok(entry.value);
            }
        }
        self.heap.fuel.left = state.fuel;
        let out = self.get_field_miss(proto, pc, t, key, cache);
        state.fuel = self.heap.fuel.left;
        state.need_gc = self.heap.memory >= self.gc_threshold;
        out
    }

    #[inline(never)]
    fn get_field_miss(
        &mut self,
        proto: &Proto,
        pc: usize,
        t: LocalHandle,
        key: SlotVal,
        cache: u16,
    ) -> Result<SlotVal, LuaError> {
        let SlotVal::String(s) = key else {
            unreachable!("field op always uses a string constant key")
        };
        let hash = self.heap.strings.get(s).hash;
        let tbl = self.heap.tables.get(t);
        let (value, found) = tbl.get_string_with_slot(key, hash);
        if let Some(slot) = found {
            proto.caches[usize::from(cache)].set(slot as u32);
        }
        if !value.is_nil() {
            return Ok(value);
        }
        if tbl.metatable.is_some() {
            save_pc!(self, pc);
            return self
                .index(SlotVal::Table(t), key)
                .map_err(|e| self.locate(e, Some(pc)));
        }
        self.report_missing(self.missing_namespace(t), key);
        Ok(SlotVal::Nil)
    }

    /// Polymorphic cached string-field write on a known table handle; populates `proto.caches[cache]` on miss.
    #[inline(always)]
    fn set_field_cached(
        &mut self,
        proto: &Proto,
        pc: usize,
        t: LocalHandle,
        kv: (SlotVal, SlotVal),
        cache: u16,
        state: &mut RunState,
    ) -> Result<(), LuaError> {
        let (key, value) = kv;
        let SlotVal::String(ks) = key else {
            unreachable!("field op always uses a string constant key")
        };
        let hint = proto.caches[usize::from(cache)].get() as usize;
        if state.fuel > 0 {
            let tbl = self.heap.tables.get_mut(t);
            if let Some(entry) = tbl.entries_get_mut(hint) {
                if matches!(entry.key, SlotVal::String(ek) if ek == ks) && !entry.value.is_nil() {
                    entry.value = value;
                    state.fuel -= 1;
                    self.heap.barrier(value);
                    return Ok(());
                }
            }
        }
        self.heap.fuel.left = state.fuel;
        let out = self.set_field_miss(proto, pc, t, key, value, cache);
        state.fuel = self.heap.fuel.left;
        state.need_gc = self.heap.memory >= self.gc_threshold;
        out
    }

    #[inline(never)]
    fn set_field_miss(
        &mut self,
        proto: &Proto,
        pc: usize,
        t: LocalHandle,
        key: SlotVal,
        value: SlotVal,
        cache: u16,
    ) -> Result<(), LuaError> {
        let written = if self.heap.table(t).metatable.is_none() {
            self.raw_set_checked(t, key, value)
        } else {
            save_pc!(self, pc);
            self.set_index(SlotVal::Table(t), key, value)
        };
        match written {
            Ok(Some(slot)) => {
                proto.caches[usize::from(cache)].set(slot as u32);
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) => Err(self.locate(error, Some(pc))),
        }
    }

    // --- dispatch loop ---------------------------------------------------------------------------------------

    /// The loop itself.
    pub(super) fn run(&mut self) -> Result<Exec, LuaError> {
        let mut cur_func = self.frames.last().expect("a running frame").function;
        let (mut proto, mut upvalues) = match self.heap.functions.get(cur_func) {
            Function::Lua {
                proto, upvalues, ..
            } => (proto.clone(), upvalues.clone()),
            Function::Native { .. } => unreachable!("a Lua frame"),
        };
        let mut state = RunState {
            fuel: self.heap.fuel.left,
            need_gc: self.heap.memory >= self.gc_threshold,
        };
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
            let frame = *self.frames.last().expect("a running frame");
            if frame.function != cur_func {
                cur_func = frame.function;
                let Function::Lua {
                    proto: next_proto,
                    upvalues: next_upvalues,
                    ..
                } = self.heap.functions.get(cur_func)
                else {
                    unreachable!("a Lua frame")
                };
                proto = next_proto.clone();
                upvalues = next_upvalues.clone();
            }
            let base = frame.base;
            let mut pc = frame.pc;
            let code = &proto.code[..];
            let frame_top = base + usize::from(frame.registers);
            loop {
                if state.fuel == 0 {
                    self.heap.fuel.left = 0;
                    self.frames.last_mut().expect("a running frame").pc = pc;
                    return Err(LuaError::Limit(self.heap.fuel.limit));
                }
                state.fuel -= 1;
                if state.need_gc {
                    self.frames.last_mut().expect("a running frame").pc = pc;
                    loc!(self.gc_point(), pc);
                }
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
                        let cell = upvalues[usize::from(upvalue)];
                        self.stack[base + usize::from(a)] = *self.heap.cells.get(cell);
                    }
                    Op::SetUpvalue { upvalue, b } => {
                        let cell = upvalues[usize::from(upvalue)];
                        self.heap.set_cell(cell, self.stack[base + usize::from(b)]);
                    }
                    Op::GetGlobal { a, k, cache } => {
                        let env = self.running_env();
                        let key = proto.constants[usize::from(k)];
                        let value =
                            self.get_field_cached(&proto, pc, env, key, cache, &mut state)?;
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::GetGlobalLong { a, k } => {
                        let env = self.running_env();
                        let key = proto.constants[k as usize];
                        let value = self.heap.raw_get(env, key);
                        let value = if value.is_nil() && self.heap.table(env).metatable.is_some() {
                            save_pc!(self, pc);
                            loc!(self.index(SlotVal::Table(env), key), pc)
                        } else {
                            if value.is_nil() {
                                self.report_missing(self.missing_namespace(env), key);
                            }
                            value
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::SetGlobal { b, k, cache } => {
                        let env = self.running_env();
                        let key = proto.constants[usize::from(k)];
                        let value = self.stack[base + usize::from(b)];
                        self.set_field_cached(&proto, pc, env, (key, value), cache, &mut state)?;
                    }
                    Op::SetGlobalLong { b, k } => {
                        let env = self.running_env();
                        let key = proto.constants[k as usize];
                        let value = self.stack[base + usize::from(b)];
                        if self.heap.table(env).metatable.is_none() {
                            loc!(self.raw_set_checked(env, key, value), pc);
                        } else {
                            save_pc!(self, pc);
                            loc!(self.set_index(SlotVal::Table(env), key, value), pc);
                        }
                    }
                    Op::GetField { a, table, k, cache } => {
                        let object = self.stack[base + usize::from(table)];
                        let key = proto.constants[usize::from(k)];
                        let value = match object {
                            SlotVal::Table(t) => {
                                self.get_field_cached(&proto, pc, t, key, cache, &mut state)?
                            }
                            _ => {
                                save_pc!(self, pc);
                                let result =
                                    synced!(self.index(object, key).map_err(|e| {
                                        self.name_error(e, &proto, pc - 1, table)
                                    }));
                                match result {
                                    Ok(v) => v,
                                    Err(e) => return Err(self.locate(e, Some(pc))),
                                }
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::GetTable { a, table, key } => {
                        let object = self.stack[base + usize::from(table)];
                        let key = self.rk(&proto, base, key);
                        let value = match object {
                            SlotVal::Table(t) => {
                                if let SlotVal::Number(n) = key {
                                    if let Some(idx) = number::to_array_index(n) {
                                        if let Some(&val) = self.heap.tables.get(t).array().get(idx)
                                        {
                                            if !val.is_nil() {
                                                self.stack[base + usize::from(a)] = val;
                                                continue;
                                            }
                                        }
                                    }
                                }
                                let value = self.heap.raw_get(t, key);
                                if value.is_nil() && self.heap.table(t).metatable.is_some() {
                                    save_pc!(self, pc);
                                    loc!(self.index(object, key), pc)
                                } else {
                                    if value.is_nil() {
                                        self.report_missing(self.missing_namespace(t), key);
                                    }
                                    value
                                }
                            }
                            _ => {
                                save_pc!(self, pc);
                                let result =
                                    synced!(self.index(object, key).map_err(|e| {
                                        self.name_error(e, &proto, pc - 1, table)
                                    }));
                                match result {
                                    Ok(v) => v,
                                    Err(e) => return Err(self.locate(e, Some(pc))),
                                }
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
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
                        match object {
                            SlotVal::Table(t) => {
                                self.set_field_cached(
                                    &proto,
                                    pc,
                                    t,
                                    (key, value),
                                    cache,
                                    &mut state,
                                )?;
                            }
                            _ => {
                                save_pc!(self, pc);
                                let result = synced!(
                                    self.set_index(object, key, value)
                                        .map_err(|e| self.name_error(e, &proto, pc - 1, table))
                                );
                                if let Err(e) = result {
                                    return Err(self.locate(e, Some(pc)));
                                }
                            }
                        }
                    }
                    Op::SetTable { table, key, value } => {
                        let object = self.stack[base + usize::from(table)];
                        let key = self.rk(&proto, base, key);
                        let value = self.rk(&proto, base, value);
                        if let (SlotVal::Table(t), SlotVal::Number(n)) = (object, key) {
                            if let Some(idx) = number::to_array_index(n) {
                                if state.fuel > 0 {
                                    let tbl = self.heap.tables.get_mut(t);
                                    let has_meta = tbl.metatable.is_some();
                                    if let Some(slot) = tbl.array_mut().get_mut(idx) {
                                        if !has_meta || !slot.is_nil() {
                                            *slot = value;
                                            state.fuel -= 1;
                                            self.heap.barrier(value);
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                        let result = synced!(match object {
                            SlotVal::Table(t) if self.heap.table(t).metatable.is_none() => {
                                self.raw_set_checked(t, key, value)
                            }
                            _ => {
                                save_pc!(self, pc);
                                self.set_index(object, key, value)
                                    .map_err(|e| self.name_error(e, &proto, pc - 1, table))
                            }
                        });
                        if let Err(e) = result {
                            return Err(self.locate(e, Some(pc)));
                        }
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
                        let method = match receiver {
                            SlotVal::Table(t) => {
                                self.get_field_cached(&proto, pc, t, key, cache, &mut state)?
                            }
                            _ => {
                                save_pc!(self, pc);
                                let result =
                                    synced!(self.index(receiver, key).map_err(|e| {
                                        self.name_error(e, &proto, pc - 1, object)
                                    }));
                                match result {
                                    Ok(v) => v,
                                    Err(e) => return Err(self.locate(e, Some(pc))),
                                }
                            }
                        };
                        self.stack[base + usize::from(a) + 1] = receiver;
                        self.stack[base + usize::from(a)] = method;
                    }
                    Op::SelfMethod { a, object, key } => {
                        let receiver = self.stack[base + usize::from(object)];
                        let key = self.rk(&proto, base, key);
                        save_pc!(self, pc);
                        let result =
                            synced!(self.index(receiver, key).map_err(|e| self.name_error(
                                e,
                                &proto,
                                pc - 1,
                                object
                            )));
                        let method = match result {
                            Ok(v) => v,
                            Err(e) => return Err(self.locate(e, Some(pc))),
                        };
                        self.stack[base + usize::from(a) + 1] = receiver;
                        self.stack[base + usize::from(a)] = method;
                    }
                    Op::Add { a, b, c } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let value = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => {
                                SlotVal::Number(number::add(x, y))
                            }
                            _ => {
                                synced!(self.arith_slow(&proto, pc, ArithOp::Add, (b, c), (x, y)))?
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Sub { a, b, c } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let value = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => {
                                SlotVal::Number(number::sub(x, y))
                            }
                            _ => {
                                synced!(self.arith_slow(&proto, pc, ArithOp::Sub, (b, c), (x, y)))?
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Mul { a, b, c } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let value = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => {
                                SlotVal::Number(number::mul(x, y))
                            }
                            _ => {
                                synced!(self.arith_slow(&proto, pc, ArithOp::Mul, (b, c), (x, y)))?
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Div { a, b, c } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let value = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => {
                                SlotVal::Number(number::div(x, y))
                            }
                            _ => {
                                synced!(self.arith_slow(&proto, pc, ArithOp::Div, (b, c), (x, y)))?
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Mod { a, b, c } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let value = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => {
                                SlotVal::Number(number::modulo(x, y))
                            }
                            _ => {
                                synced!(self.arith_slow(&proto, pc, ArithOp::Mod, (b, c), (x, y)))?
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Pow { a, b, c } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let value = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => {
                                SlotVal::Number(number::pow_with(self.limits.math_mode, x, y))
                            }
                            _ => {
                                synced!(self.arith_slow(&proto, pc, ArithOp::Pow, (b, c), (x, y)))?
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Neg { a, b } => {
                        let val = self.stack[base + usize::from(b)];
                        let value = match val {
                            SlotVal::Number(x) => SlotVal::Number(number::neg(x)),
                            _ => {
                                save_pc!(self, pc);
                                let result =
                                    synced!(self.negate(val).map_err(|e| self.name_error(
                                        e,
                                        &proto,
                                        pc - 1,
                                        b
                                    )));
                                match result {
                                    Ok(v) => v,
                                    Err(e) => return Err(self.locate(e, Some(pc))),
                                }
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Not { a, b } => {
                        self.stack[base + usize::from(a)] =
                            SlotVal::Boolean(!self.stack[base + usize::from(b)].is_truthy());
                    }
                    Op::Len { a, b } => {
                        let val = self.stack[base + usize::from(b)];
                        let value = match val {
                            SlotVal::Table(t) => {
                                SlotVal::Number(self.heap.table(t).border() as f64)
                            }
                            SlotVal::String(s) => SlotVal::Number(self.heap.string(s).len() as f64),
                            _ => {
                                save_pc!(self, pc);
                                let result =
                                    synced!(self.length(val).map_err(|e| self.name_error(
                                        e,
                                        &proto,
                                        pc - 1,
                                        b
                                    )));
                                match result {
                                    Ok(v) => v,
                                    Err(e) => return Err(self.locate(e, Some(pc))),
                                }
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Concat { a, first, last } => {
                        save_pc!(self, pc);
                        let mut culprit = None;
                        let result = synced!(
                            self.concat(
                                base + usize::from(first),
                                base + usize::from(last),
                                &mut culprit,
                            )
                            .map_err(|e| match culprit {
                                Some(slot) => {
                                    self.name_error(e, &proto, pc - 1, (slot - base) as u8)
                                }
                                None => e,
                            })
                        );
                        let value = match result {
                            Ok(v) => v,
                            Err(e) => return Err(self.locate(e, Some(pc))),
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Jump { offset } => pc = pc.wrapping_add_signed(offset as isize),
                    Op::Eq { b, c, expect } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let result = if x == y {
                            true
                        } else if matches!(
                            (x, y),
                            (SlotVal::Table(_), SlotVal::Table(_))
                                | (SlotVal::Userdata(_), SlotVal::Userdata(_))
                        ) {
                            save_pc!(self, pc);
                            loc!(self.equal(x, y), pc)
                        } else {
                            false
                        };
                        pc = Self::follow_jump(code, pc, result == expect);
                    }
                    Op::Lt { b, c, expect } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let result = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => x < y,
                            _ => {
                                save_pc!(self, pc);
                                loc!(self.less_than(x, y), pc)
                            }
                        };
                        pc = Self::follow_jump(code, pc, result == expect);
                    }
                    Op::Le { b, c, expect } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let result = match (x, y) {
                            (SlotVal::Number(x), SlotVal::Number(y)) => x <= y,
                            _ => {
                                save_pc!(self, pc);
                                loc!(self.less_equal(x, y), pc)
                            }
                        };
                        pc = Self::follow_jump(code, pc, result == expect);
                    }
                    Op::Test { a, expect } => {
                        let truthy = self.stack[base + usize::from(a)].is_truthy();
                        pc = Self::follow_jump(code, pc, truthy == expect);
                    }
                    Op::Call {
                        func,
                        args,
                        results,
                    } => {
                        let slot = base + usize::from(func);
                        let count = if args == 0 {
                            self.top - slot - 1
                        } else {
                            usize::from(args) - 1
                        };
                        let want = i32::from(results) - 1;
                        self.frames.last_mut().expect("a running frame").pc = pc;
                        let (function, count) =
                            match self.stack[slot] {
                                SlotVal::Function(f) => (f, count),
                                _ => {
                                    self.stack.truncate(slot + 1 + count);
                                    let called =
                                        synced!(
                                            self.callable(slot, count).map_err(
                                                |e| self.name_error(e, &proto, pc - 1, func)
                                            )
                                        );
                                    match called {
                                        Ok(v) => v,
                                        Err(e) => return Err(self.locate(e, Some(pc))),
                                    }
                                }
                            };
                        if matches!(self.heap.functions.get(function), Function::Lua { .. }) {
                            loc!(self.push_frame(function, slot, count, want, false), pc);
                            continue 'frame;
                        }
                        self.stack.truncate(slot + 1 + count);
                        if let Some(xpcall) = self.protected_kind(function) {
                            match loc!(self.protected(slot, count, want, xpcall), pc) {
                                Protected::Frame => continue 'frame,
                                Protected::Yielded => {
                                    self.heap.fuel.left = state.fuel;
                                    return Ok(Exec::Yielded);
                                }
                                Protected::Done => {}
                            }
                            if self.stack.len() < frame_top {
                                loc!(self.set_stack(frame_top), pc);
                            }
                            continue;
                        }
                        let site = CallSite::Call { register: func };
                        let produced = loc!(self.call_native(function, slot, count, site), pc);
                        if self.yielding {
                            self.yielding = false;
                            let thread = self.threads.get_mut(self.current);
                            thread.pending = Some(Pending {
                                values: slot,
                                slot,
                                want,
                                protected: false,
                            });
                            self.heap.fuel.left = state.fuel;
                            return Ok(Exec::Yielded);
                        }
                        loc!(self.place_results(slot, produced, slot, want), pc);
                        if self.stack.len() < frame_top {
                            loc!(self.set_stack(frame_top), pc);
                        }
                    }
                    Op::TailCall { func, args } => {
                        let slot = base + usize::from(func);
                        let count = if args == 0 {
                            self.top - slot - 1
                        } else {
                            usize::from(args) - 1
                        };
                        self.frames.last_mut().expect("a running frame").pc = pc;
                        self.stack.truncate(slot + 1 + count);
                        let called =
                            synced!(self.callable(slot, count).map_err(|e| self.name_error(
                                e,
                                &proto,
                                pc - 1,
                                func
                            )));
                        let (function, count) = match called {
                            Ok(v) => v,
                            Err(e) => return Err(self.locate(e, Some(pc))),
                        };
                        let frame = *self.frames.last().expect("a running frame");
                        let (frame_slot, want, boundary) = (frame.slot, frame.want, frame.boundary);
                        if matches!(self.heap.functions.get(function), Function::Lua { .. }) {
                            self.stack.copy_within(slot..slot + 1 + count, frame_slot);
                            self.stack.truncate(frame_slot + 1 + count);
                            let caller = self.frames.pop().expect("a running frame");
                            if let Err(error) = synced!(
                                self.push_frame(function, frame_slot, count, want, boundary)
                            ) {
                                self.frames.push(caller);
                                return Err(self.locate(error, Some(pc)));
                            }
                            let pushed = self.frames.last_mut().expect("the frame just pushed");
                            pushed.catch = caller.catch;
                            pushed.metamethod = caller.metamethod;
                            continue 'frame;
                        }
                        if let Some(xpcall) = self.protected_kind(function) {
                            match loc!(self.protected(slot, count, -1, xpcall), pc) {
                                Protected::Frame => continue 'frame,
                                Protected::Yielded => {
                                    self.heap.fuel.left = state.fuel;
                                    return Ok(Exec::Yielded);
                                }
                                Protected::Done => continue,
                            }
                        }
                        let produced =
                            synced!(self.call_native(function, slot, count, CallSite::Tail));
                        let produced = match produced {
                            Ok(produced) => produced,
                            Err(error) => return Err(self.locate_tail(error)),
                        };
                        if self.yielding {
                            self.yielding = false;
                            let thread = self.threads.get_mut(self.current);
                            thread.pending = Some(Pending {
                                values: slot,
                                slot,
                                want: -1,
                                protected: false,
                            });
                            self.frames.last_mut().expect("a running frame").pc = pc;
                            self.heap.fuel.left = state.fuel;
                            return Ok(Exec::Yielded);
                        }
                        match synced!(self.return_from_frame(slot, produced)) {
                            Ok(true) => {
                                self.heap.fuel.left = state.fuel;
                                return Ok(Exec::Returned);
                            }
                            Ok(false) => continue 'frame,
                            Err(e) => return Err(e),
                        }
                    }
                    Op::Return { first, count } => {
                        let first = base + usize::from(first);
                        let count = if count == 0 {
                            self.top - first
                        } else {
                            usize::from(count) - 1
                        };
                        if count == 1 && frame.want == 1 && !frame.boundary && frame.catch.is_none()
                        {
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
                        match synced!(self.return_from_frame(first, count)) {
                            Ok(true) => {
                                self.heap.fuel.left = state.fuel;
                                return Ok(Exec::Returned);
                            }
                            Ok(false) => continue 'frame,
                            Err(e) => return Err(e),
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
                        if self.stack.len() < frame_top {
                            loc!(self.set_stack(frame_top), pc);
                        }
                    }
                    Op::Closure { a, proto: index } => {
                        let child = proto.protos[index as usize].clone();
                        let f = loc!(self.create_closure(base, child), pc);
                        self.stack[base + usize::from(a)] = SlotVal::Function(f);
                    }
                    Op::VarArg { a, count } => {
                        let (start, available) =
                            self.frames.last().expect("a running frame").varargs;
                        let a = base + usize::from(a);
                        let wanted = if count == 0 {
                            available
                        } else {
                            usize::from(count) - 1
                        };
                        loc!(self.charge_fuel((wanted / VALUES_PER_FUEL) as u64), pc);
                        if a + wanted > self.stack.len() {
                            loc!(self.set_stack(a + wanted), pc);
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
                    }
                }
            }
        }
    }

    // Closure construction does not reenter execution; keep its temporaries off recursive execution frames.
    #[inline(never)]
    fn create_closure(&mut self, base: usize, child: Rc<Proto>) -> Result<LocalHandle, LuaError> {
        self.charge_fuel(ALLOCATION_FUEL + (child.captures.len() / VALUES_PER_FUEL) as u64)?;
        let env = self.running_env();
        let function = self.frames.last().expect("a running frame").function;
        let parent_upvalues = self.frame_upvalues(function).clone();
        let stack = &self.stack;
        let captures = child.captures.len();
        self.heap.new_lua_function(captures, || {
            crate::work::visit(crate::work::Work::Cells, captures);
            let upvalues: Rc<[LocalHandle]> = child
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
                proto: child.clone(),
                upvalues,
                env,
            }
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
    fn follow_jump(code: &[Op], pc: usize, jump: bool) -> usize {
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
        proto: &Proto,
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
        proto: &Proto,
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
                if frame.catch.is_some() || self.frames.len() < 2 {
                    return None;
                }
                if frame.boundary {
                    return frame
                        .metamethod
                        .map(|event| ("metamethod", event.as_bytes().to_vec()));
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
    fn name_error(&mut self, error: LuaError, proto: &Proto, pc: usize, register: u8) -> LuaError {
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

    /// Returns `count` values from `first` out of the running frame; true when that frame was a boundary.
    #[inline]
    fn return_from_frame(&mut self, first: usize, count: usize) -> Result<bool, LuaError> {
        let frame = self.frames.pop().expect("a running frame");
        self.place_results(first, count, frame.slot, frame.want)?;
        if frame.catch.is_some() {
            self.stack[frame.slot - 1] = SlotVal::Boolean(true);
            if self.top == frame.slot && frame.want < 0 {
                self.top = frame.slot;
            }
        }
        if frame.boundary {
            return Ok(true);
        }
        let caller = self.frames.last().expect("a caller");
        let caller_top = caller.base + usize::from(caller.registers);
        if self.stack.len() < caller_top {
            self.set_stack(caller_top)?;
        }
        Ok(false)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
