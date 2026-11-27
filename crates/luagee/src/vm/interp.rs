//! Bytecode dispatch loop, metamethod-aware operations, and register naming for error messages.

use std::rc::Rc;

use crate::heap::{Function, Phase};
use crate::number;
use crate::proto::{ArithOp, Capture, CompareOp, Op, Proto, Rk};
use crate::value::{CellId, FuncId, StrId, TableId, Value};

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

macro_rules! located {
    ($vm:ident, $result:expr, $pc:expr) => {
        match $result {
            Ok(value) => value,
            Err(error) => return Err($vm.locate(error, Some($pc))),
        }
    };
}

impl Vm {
    // --- metamethod-aware operations -------------------------------------------------------------------------

    /// `object[key]`, with `__index`.
    pub(crate) fn index(&mut self, object: Value, key: Value) -> Result<Value, LuaError> {
        let mut object = object;
        let mut watched = None;
        for _ in 0..100 {
            let handler = match object {
                Value::Table(t) => {
                    let value = self.heap.raw_get(t, key);
                    if value != Value::Nil {
                        return Ok(value);
                    }
                    if watched.is_none() {
                        watched = self.missing_namespace(t);
                    }
                    match self.heap.table(t).metatable {
                        Some(mt) => self.heap.raw_get(mt, Value::String(self.names.index)),
                        None => {
                            self.report_missing(watched, key);
                            return Ok(Value::Nil);
                        }
                    }
                }
                _ => {
                    let handler = self.metamethod(object, self.names.index);
                    if handler == Value::Nil {
                        return Err(self.error(format!(
                            "attempt to index a {} value",
                            Self::type_of(object)
                        )));
                    }
                    handler
                }
            };
            match handler {
                Value::Nil => {
                    self.report_missing(watched, key);
                    return Ok(Value::Nil);
                }
                Value::Function(_) => {
                    let result = self.call_metamethod(handler, &[object, key], "__index");
                    if !matches!(result, Ok(value) if value != Value::Nil) {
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
        object: Value,
        key: Value,
        value: Value,
    ) -> Result<(), LuaError> {
        let mut object = object;
        for _ in 0..100 {
            let handler = match object {
                Value::Table(t) => {
                    let present = self.heap.raw_get(t, key) != Value::Nil;
                    let handler = match self.heap.table(t).metatable {
                        Some(mt) if !present => {
                            self.heap.raw_get(mt, Value::String(self.names.newindex))
                        }
                        _ => Value::Nil,
                    };
                    if handler == Value::Nil {
                        return self.raw_set_checked(t, key, value);
                    }
                    handler
                }
                _ => {
                    let handler = self.metamethod(object, self.names.newindex);
                    if handler == Value::Nil {
                        return Err(self.error(format!(
                            "attempt to index a {} value",
                            Self::type_of(object)
                        )));
                    }
                    handler
                }
            };
            if let Value::Function(_) = handler {
                self.call_metamethod(handler, &[object, key, value], "__newindex")?;
                return Ok(());
            }
            object = handler;
            self.charge_fuel(1)?;
        }
        Err(self.error("loop in settable"))
    }

    fn arith_event(&self, op: ArithOp) -> StrId {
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
    pub(crate) fn arith(&mut self, op: ArithOp, a: Value, b: Value) -> Result<Value, LuaError> {
        if let (Some(x), Some(y)) = (self.coerce_number(a)?, self.coerce_number(b)?) {
            return Ok(Value::Number(self.arith_numbers(op, x, y)));
        }
        let event = self.arith_event(op);
        let mut handler = self.metamethod(a, event);
        if handler == Value::Nil {
            handler = self.metamethod(b, event);
        }
        if handler == Value::Nil {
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

    pub(crate) fn negate(&mut self, a: Value) -> Result<Value, LuaError> {
        if let Some(x) = self.coerce_number(a)? {
            return Ok(Value::Number(number::neg(x)));
        }
        let handler = self.metamethod(a, self.names.unm);
        if handler == Value::Nil {
            return Err(self.error(format!(
                "attempt to perform arithmetic on a {} value",
                Self::type_of(a)
            )));
        }
        self.call_metamethod(handler, &[a, a], "__unm")
    }

    pub(crate) fn length(&mut self, a: Value) -> Result<Value, LuaError> {
        match a {
            Value::String(s) => Ok(Value::Number(self.heap.string(s).len() as f64)),
            Value::Table(t) => Ok(Value::Number(self.heap.table(t).border() as f64)),
            _ => {
                let handler = self.metamethod(a, self.names.len);
                if handler == Value::Nil {
                    return Err(self.error(format!(
                        "attempt to get length of a {} value",
                        Self::type_of(a)
                    )));
                }
                self.call_metamethod(handler, &[a, Value::Nil], "__len")
            }
        }
    }

    /// Raw equality: numbers by value, everything else by identity (strings are interned).
    #[inline]
    pub(crate) fn raw_equal(a: Value, b: Value) -> bool {
        a == b
    }

    pub(crate) fn equal(&mut self, a: Value, b: Value) -> Result<bool, LuaError> {
        if a == b {
            return Ok(true);
        }
        match (a, b) {
            (Value::Table(_), Value::Table(_)) | (Value::Userdata(_), Value::Userdata(_)) => {
                let first = self.metamethod(a, self.names.eq);
                if first == Value::Nil || first != self.metamethod(b, self.names.eq) {
                    return Ok(false);
                }
                Ok(self.call_metamethod(first, &[a, b], "__eq")?.is_truthy())
            }
            _ => Ok(false),
        }
    }

    fn compare_error(&mut self, a: Value, b: Value) -> LuaError {
        let (x, y) = (Self::type_of(a), Self::type_of(b));
        if x == y {
            self.error(format!("attempt to compare two {x} values"))
        } else {
            self.error(format!("attempt to compare {x} with {y}"))
        }
    }

    fn order_handler(&self, a: Value, b: Value, event: StrId) -> Value {
        let first = self.metamethod(a, event);
        if first != Value::Nil
            && first == self.metamethod(b, event)
            && std::mem::discriminant(&a) == std::mem::discriminant(&b)
        {
            first
        } else {
            Value::Nil
        }
    }

    /// Pays for comparing two strings: up to the shorter one's bytes.
    fn charge_compare(&mut self, x: StrId, y: StrId) -> Result<(), LuaError> {
        let length = self.heap.string(x).len().min(self.heap.string(y).len());
        self.charge_fuel(length as u64 / 16)
    }

    pub(crate) fn less_than(&mut self, a: Value, b: Value) -> Result<bool, LuaError> {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => Ok(x < y),
            (Value::String(x), Value::String(y)) => {
                self.charge_compare(x, y)?;
                Ok(self.heap.string(x) < self.heap.string(y))
            }
            _ => {
                let handler = self.order_handler(a, b, self.names.lt);
                if handler == Value::Nil {
                    return Err(self.compare_error(a, b));
                }
                Ok(self.call_metamethod(handler, &[a, b], "__lt")?.is_truthy())
            }
        }
    }

    pub(crate) fn less_equal(&mut self, a: Value, b: Value) -> Result<bool, LuaError> {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => Ok(x <= y),
            (Value::String(x), Value::String(y)) => {
                self.charge_compare(x, y)?;
                Ok(self.heap.string(x) <= self.heap.string(y))
            }
            _ => {
                let handler = self.order_handler(a, b, self.names.le);
                if handler != Value::Nil {
                    return Ok(self.call_metamethod(handler, &[a, b], "__le")?.is_truthy());
                }
                let handler = self.order_handler(b, a, self.names.lt);
                if handler != Value::Nil {
                    return Ok(!self.call_metamethod(handler, &[b, a], "__lt")?.is_truthy());
                }
                Err(self.compare_error(a, b))
            }
        }
    }

    /// `R[first] .. ... .. R[last]`, right to left as Lua 5.1 does, joining runs of strings and numbers at once.
    /// Concatenates the stack's `first..=last`, right to left as Lua does. When an operand cannot be concatenated,
    /// `culprit` gets its slot, for the message to name it.
    fn concat(
        &mut self,
        first: usize,
        last: usize,
        culprit: &mut Option<usize>,
    ) -> Result<Value, LuaError> {
        let mut accumulated = self.stack[last];
        let mut i = last;
        while i > first {
            let left = self.stack[i - 1];
            let stringy = |v: Value| matches!(v, Value::String(_) | Value::Number(_));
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
                accumulated = self.new_string(buf.as_slice())?;
                i = start;
            } else {
                let mut handler = self.metamethod(left, self.names.concat);
                if handler == Value::Nil {
                    handler = self.metamethod(accumulated, self.names.concat);
                }
                if handler == Value::Nil {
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

    fn append_stringy(&mut self, buf: &mut VmBuf, value: Value) -> Result<(), LuaError> {
        match value {
            Value::String(s) => {
                let piece = self.heap.string_rc(s);
                buf.extend(self, &piece)
            }
            Value::Number(n) => buf.extend(self, number::format(n).as_bytes()),
            _ => unreachable!("only strings and numbers are appended"),
        }
    }

    // --- dispatch loop ---------------------------------------------------------------------------------------

    /// The loop itself.
    pub(super) fn run(&mut self) -> Result<Exec, LuaError> {
        'frame: loop {
            let frame = self.frames.last().expect("a running frame");
            let proto = frame.proto.clone();
            let base = frame.base;
            let mut pc = frame.pc;
            let code = &proto.code[..];
            let frame_top = base + usize::from(proto.registers);
            loop {
                if self.heap.fuel.left == 0 {
                    self.frames.last_mut().expect("a running frame").pc = pc;
                    return Err(LuaError::Limit(self.heap.fuel.limit));
                }
                self.heap.fuel.left -= 1;
                if self.heap.phase != Phase::Idle
                    || self.heap.memory >= self.gc_threshold
                    || self.gc_requested
                {
                    self.frames.last_mut().expect("a running frame").pc = pc;
                    located!(self, self.gc_point(), pc);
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
                        self.stack[base + usize::from(a)] = Value::Boolean(value);
                        if skip {
                            pc += 1;
                        }
                    }
                    Op::LoadNil { a, count } => {
                        let a = base + usize::from(a);
                        self.stack[a..=a + usize::from(count)].fill(Value::Nil);
                    }
                    Op::NewCell { a } => {
                        let value = self.stack[base + usize::from(a)];
                        let cell = located!(self, self.heap.new_cell(value), pc);
                        self.stack[base + usize::from(a)] = Value::Cell(cell);
                    }
                    Op::GetCell { a, cell } => {
                        let Value::Cell(cell) = self.stack[base + usize::from(cell)] else {
                            unreachable!("a cell register")
                        };
                        self.stack[base + usize::from(a)] = *self.heap.cells.get(cell.0);
                    }
                    Op::SetCell { cell, b } => {
                        let Value::Cell(cell) = self.stack[base + usize::from(cell)] else {
                            unreachable!("a cell register")
                        };
                        self.heap.set_cell(cell, self.stack[base + usize::from(b)]);
                    }
                    Op::GetUpvalue { a, upvalue } => {
                        let cell = self.frames.last().expect("a running frame").upvalues
                            [usize::from(upvalue)];
                        self.stack[base + usize::from(a)] = *self.heap.cells.get(cell.0);
                    }
                    Op::SetUpvalue { upvalue, b } => {
                        let cell = self.frames.last().expect("a running frame").upvalues
                            [usize::from(upvalue)];
                        self.heap.set_cell(cell, self.stack[base + usize::from(b)]);
                    }
                    Op::GetGlobal { a, k } => {
                        let env = self.running_env();
                        let key = proto.constants[k as usize];
                        let value = self.heap.raw_get(env, key);
                        let value =
                            if value == Value::Nil && self.heap.table(env).metatable.is_some() {
                                save_pc!(self, pc);
                                located!(self, self.index(Value::Table(env), key), pc)
                            } else {
                                if value == Value::Nil {
                                    self.report_missing(self.missing_namespace(env), key);
                                }
                                value
                            };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::SetGlobal { b, k } => {
                        let env = self.running_env();
                        let key = proto.constants[k as usize];
                        let value = self.stack[base + usize::from(b)];
                        if self.heap.table(env).metatable.is_none() {
                            located!(self, self.raw_set_checked(env, key, value), pc);
                        } else {
                            save_pc!(self, pc);
                            located!(self, self.set_index(Value::Table(env), key, value), pc);
                        }
                    }
                    Op::GetTable { a, table, key } => {
                        let object = self.stack[base + usize::from(table)];
                        let key = self.rk(&proto, base, key);
                        let value = match object {
                            Value::Table(t) => {
                                let value = self.heap.raw_get(t, key);
                                if value == Value::Nil && self.heap.table(t).metatable.is_some() {
                                    save_pc!(self, pc);
                                    located!(self, self.index(object, key), pc)
                                } else {
                                    if value == Value::Nil {
                                        self.report_missing(self.missing_namespace(t), key);
                                    }
                                    value
                                }
                            }
                            _ => {
                                save_pc!(self, pc);
                                let result = self.index(object, key);
                                let result =
                                    result.map_err(|e| self.name_error(e, &proto, pc - 1, table));
                                located!(self, result, pc)
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::SetTable { table, key, value } => {
                        let object = self.stack[base + usize::from(table)];
                        let key = self.rk(&proto, base, key);
                        let value = self.rk(&proto, base, value);
                        let result = match object {
                            Value::Table(t) if self.heap.table(t).metatable.is_none() => {
                                self.raw_set_checked(t, key, value)
                            }
                            _ => {
                                save_pc!(self, pc);
                                self.set_index(object, key, value)
                                    .map_err(|e| self.name_error(e, &proto, pc - 1, table))
                            }
                        };
                        located!(self, result, pc);
                    }
                    Op::NewTable { a, array, hash } => {
                        located!(self, self.charge_fuel(ALLOCATION_FUEL), pc);
                        let t = located!(
                            self,
                            self.allocate_table(usize::from(array), usize::from(hash)),
                            pc
                        );
                        self.stack[base + usize::from(a)] = Value::Table(t);
                    }
                    Op::SelfMethod { a, object, key } => {
                        let receiver = self.stack[base + usize::from(object)];
                        let key = self.rk(&proto, base, key);
                        save_pc!(self, pc);
                        let result = self
                            .index(receiver, key)
                            .map_err(|e| self.name_error(e, &proto, pc - 1, object));
                        let method = located!(self, result, pc);
                        self.stack[base + usize::from(a) + 1] = receiver;
                        self.stack[base + usize::from(a)] = method;
                    }
                    Op::Arith { op, a, b, c } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let value = match (x, y) {
                            (Value::Number(x), Value::Number(y)) => {
                                Value::Number(self.arith_numbers(op, x, y))
                            }
                            _ => {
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
                                            r if r < Rk::CONSTANT => {
                                                Err(self.name_error(error, &proto, pc - 1, r as u8))
                                            }
                                            _ => Err(error),
                                        }
                                    }
                                    Err(limit) => Err(limit),
                                };
                                located!(self, result, pc)
                            }
                        };
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Neg { a, b } => {
                        save_pc!(self, pc);
                        let result = self
                            .negate(self.stack[base + usize::from(b)])
                            .map_err(|e| self.name_error(e, &proto, pc - 1, b));
                        let value = located!(self, result, pc);
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Not { a, b } => {
                        self.stack[base + usize::from(a)] =
                            Value::Boolean(!self.stack[base + usize::from(b)].is_truthy());
                    }
                    Op::Len { a, b } => {
                        save_pc!(self, pc);
                        let result = self
                            .length(self.stack[base + usize::from(b)])
                            .map_err(|e| self.name_error(e, &proto, pc - 1, b));
                        let value = located!(self, result, pc);
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Concat { a, first, last } => {
                        save_pc!(self, pc);
                        let mut culprit = None;
                        let result = self
                            .concat(
                                base + usize::from(first),
                                base + usize::from(last),
                                &mut culprit,
                            )
                            .map_err(|e| match culprit {
                                Some(slot) => {
                                    self.name_error(e, &proto, pc - 1, (slot - base) as u8)
                                }
                                None => e,
                            });
                        let value = located!(self, result, pc);
                        self.stack[base + usize::from(a)] = value;
                    }
                    Op::Jump { offset } => pc = (pc as i64 + i64::from(offset)) as usize,
                    Op::Compare { op, b, c, expect } => {
                        let x = self.rk(&proto, base, b);
                        let y = self.rk(&proto, base, c);
                        let result = match (op, x, y) {
                            (CompareOp::Lt, Value::Number(x), Value::Number(y)) => x < y,
                            (CompareOp::Le, Value::Number(x), Value::Number(y)) => x <= y,
                            (CompareOp::Eq, _, _) => {
                                save_pc!(self, pc);
                                located!(self, self.equal(x, y), pc)
                            }
                            (CompareOp::Lt, _, _) => {
                                save_pc!(self, pc);
                                located!(self, self.less_than(x, y), pc)
                            }
                            (CompareOp::Le, _, _) => {
                                save_pc!(self, pc);
                                located!(self, self.less_equal(x, y), pc)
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
                        self.stack.truncate(slot + 1 + count);
                        let called = self
                            .callable(slot, count)
                            .map_err(|e| self.name_error(e, &proto, pc - 1, func));
                        let (function, count) = located!(self, called, pc);
                        if matches!(self.heap.functions.get(function.0), Function::Lua { .. }) {
                            located!(
                                self,
                                self.push_frame(function, slot, count, want, false),
                                pc
                            );
                            continue 'frame;
                        }
                        if let Some(xpcall) = self.protected_kind(function) {
                            match located!(self, self.protected(slot, count, want, xpcall), pc) {
                                Protected::Frame => continue 'frame,
                                Protected::Yielded => return Ok(Exec::Yielded),
                                Protected::Done => {}
                            }
                            if self.stack.len() < frame_top {
                                located!(self, self.set_stack(frame_top), pc);
                            }
                            continue;
                        }
                        let site = CallSite::Call { register: func };
                        let produced =
                            located!(self, self.call_native(function, slot, count, site), pc);
                        if self.yielding {
                            self.yielding = false;
                            let thread = self.threads.get_mut(self.current.0);
                            thread.pending = Some(Pending {
                                values: slot,
                                slot,
                                want,
                                protected: false,
                            });
                            return Ok(Exec::Yielded);
                        }
                        located!(self, self.place_results(slot, produced, slot, want), pc);
                        if self.stack.len() < frame_top {
                            located!(self, self.set_stack(frame_top), pc);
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
                        let called = self
                            .callable(slot, count)
                            .map_err(|e| self.name_error(e, &proto, pc - 1, func));
                        let (function, count) = located!(self, called, pc);
                        let frame = self.frames.last().expect("a running frame");
                        let (frame_slot, want, boundary) = (frame.slot, frame.want, frame.boundary);
                        if matches!(self.heap.functions.get(function.0), Function::Lua { .. }) {
                            // Reuse this frame's place: the callee and its arguments move down to its slot, and it
                            // catches errors and keeps metamethod attribution when this frame did.
                            self.stack.copy_within(slot..slot + 1 + count, frame_slot);
                            self.stack.truncate(frame_slot + 1 + count);
                            let caller = self.frames.pop().expect("a running frame");
                            if let Err(error) =
                                self.push_frame(function, frame_slot, count, want, boundary)
                            {
                                self.frames.push(caller);
                                return Err(self.locate(error, Some(pc)));
                            }
                            let pushed = self.frames.last_mut().expect("the frame just pushed");
                            pushed.catch = caller.catch;
                            pushed.metamethod = caller.metamethod;
                            continue 'frame;
                        }
                        if let Some(xpcall) = self.protected_kind(function) {
                            // `return pcall(...)`: a plain call for all results; the `Return` after it returns them.
                            match located!(self, self.protected(slot, count, -1, xpcall), pc) {
                                Protected::Frame => continue 'frame,
                                Protected::Yielded => return Ok(Exec::Yielded),
                                Protected::Done => continue,
                            }
                        }
                        let produced = self.call_native(function, slot, count, CallSite::Tail);
                        let produced = match produced {
                            Ok(produced) => produced,
                            Err(error) => return Err(self.locate_tail(error)),
                        };
                        if self.yielding {
                            self.yielding = false;
                            let thread = self.threads.get_mut(self.current.0);
                            thread.pending = Some(Pending {
                                values: slot,
                                slot,
                                want: -1,
                                protected: false,
                            });
                            // The yield's results return from this frame when the coroutine resumes.
                            self.frames.last_mut().expect("a running frame").pc = pc;
                            return Ok(Exec::Yielded);
                        }
                        match self.return_from_frame(slot, produced) {
                            Ok(true) => return Ok(Exec::Returned),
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
                        match self.return_from_frame(first, count) {
                            Ok(true) => return Ok(Exec::Returned),
                            Ok(false) => continue 'frame,
                            Err(e) => return Err(e),
                        }
                    }
                    Op::ForPrep { a, offset } => {
                        let a = base + usize::from(a);
                        let start = located!(self, self.coerce_number(self.stack[a]), pc);
                        let limit = located!(self, self.coerce_number(self.stack[a + 1]), pc);
                        let step = located!(self, self.coerce_number(self.stack[a + 2]), pc);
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
                        self.stack[a] = Value::Number(start);
                        self.stack[a + 1] = Value::Number(limit);
                        self.stack[a + 2] = Value::Number(step);
                        if number::for_in_range(start, limit, step) {
                            self.stack[a + 3] = Value::Number(start);
                        } else {
                            pc = (pc as i64 + i64::from(offset)) as usize;
                        }
                    }
                    Op::ForLoop { a, offset } => {
                        let a = base + usize::from(a);
                        let (Value::Number(index), Value::Number(limit), Value::Number(step)) =
                            (self.stack[a], self.stack[a + 1], self.stack[a + 2])
                        else {
                            unreachable!("the loop's prep made numbers")
                        };
                        let index = number::add(index, step);
                        let more = number::for_in_range(index, limit, step);
                        self.stack[a] = Value::Number(index);
                        if more {
                            self.stack[a + 3] = Value::Number(index);
                            pc = (pc as i64 + i64::from(offset)) as usize;
                        }
                    }
                    Op::ForEachLoop { a, offset } => {
                        let a = base + usize::from(a);
                        let control = self.stack[a + 3];
                        if control != Value::Nil {
                            self.stack[a + 2] = control;
                            pc = (pc as i64 + i64::from(offset)) as usize;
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
                        let Value::Table(id) = self.stack[t] else {
                            unreachable!("a table constructor's table")
                        };
                        located!(self, self.charge_fuel((count / VALUES_PER_FUEL) as u64), pc);
                        for i in 0..count {
                            let key = Value::Number((start as usize + i) as f64);
                            let value = self.stack[t + 1 + i];
                            located!(self, self.raw_set_checked(id, key, value), pc);
                        }
                        if self.stack.len() < frame_top {
                            located!(self, self.set_stack(frame_top), pc);
                        }
                    }
                    Op::Closure { a, proto: index } => {
                        let child = proto.protos[index as usize].clone();
                        let f = located!(self, self.create_closure(base, child), pc);
                        self.stack[base + usize::from(a)] = Value::Function(f);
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
                        located!(
                            self,
                            self.charge_fuel((wanted / VALUES_PER_FUEL) as u64),
                            pc
                        );
                        if a + wanted > self.stack.len() {
                            located!(self, self.set_stack(a + wanted), pc);
                        }
                        for i in 0..wanted {
                            self.stack[a + i] = if i < available {
                                self.stack[start + i]
                            } else {
                                Value::Nil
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
    fn create_closure(&mut self, base: usize, child: Rc<Proto>) -> Result<FuncId, LuaError> {
        // The cells it copies are paid before they are copied: 1 a 8, like any values moved, so that a host's
        // `Limits::function_upvalues` of 255 costs no more per fuel than a closure of a few.
        self.charge_fuel(ALLOCATION_FUEL + (child.captures.len() / VALUES_PER_FUEL) as u64)?;
        let env = self.running_env();
        let (stack, frame) = (&self.stack, self.frames.last().expect("a running frame"));
        let captures = child.captures.len();
        // The cells are gathered once the heap has counted and made room for the function.
        self.heap.new_lua_function(captures, || {
            crate::work::visit(crate::work::Work::Cells, captures);
            let upvalues: Rc<[CellId]> = child
                .captures
                .iter()
                .map(|capture| match *capture {
                    Capture::Register(r) => match stack[base + usize::from(r)] {
                        Value::Cell(cell) => cell,
                        other => unreachable!("a captured local lives in a cell, found {other:?}"),
                    },
                    Capture::Upvalue(u) => frame.upvalues[usize::from(u)],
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
    #[inline]
    fn running_env(&self) -> TableId {
        let function = self.frames.last().expect("a running frame").function;
        match self.heap.functions.get(function.0) {
            Function::Lua { env, .. } => *env,
            Function::Native { .. } => unreachable!("a frame runs a Lua function"),
        }
    }

    /// The operand value of an `Rk`.
    #[inline]
    fn rk(&self, proto: &Proto, base: usize, rk: Rk) -> Value {
        if rk.0 >= Rk::CONSTANT {
            proto.constants[usize::from(rk.0 - Rk::CONSTANT)]
        } else {
            self.stack[base + usize::from(rk.0)]
        }
    }

    /// After a compare or test at `pc - 1`: the next instruction is a jump, taken when `jump`.
    #[inline]
    fn follow_jump(code: &[Op], pc: usize, jump: bool) -> usize {
        if jump {
            let Op::Jump { offset } = code[pc] else {
                unreachable!("a test is followed by a jump")
            };
            (pc as i64 + 1 + i64::from(offset)) as usize
        } else {
            pc + 1
        }
    }

    /// What a register held at an instruction, as Lua's messages name it (`("local", "a")`, `("global", "x")`, ...):
    /// a local active there, else what the last instruction before it that wrote the register read, following moves,
    /// as LuaJIT finds it (straight back through the code, jumps and all).
    pub(crate) fn describe_register(
        &mut self,
        proto: &Proto,
        pc: usize,
        register: u8,
    ) -> Option<(&'static str, Vec<u8>)> {
        // The scan walks back through the function, its locals at each register it follows, and copies a name: no
        // further than the fuel left pays for, at eight units a fuel, and then paid. Past that the error goes unnamed
        // and the call ends at its next instruction.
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
            Value::String(s) if afford(self.heap.string(s).len()) => {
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
                    Op::GetGlobal { a, k } if a == register => {
                        return constant(k as usize).map(|n| ("global", n));
                    }
                    Op::GetTable { a, key, .. } if a == register => {
                        return (key.0 >= Rk::CONSTANT)
                            .then(|| {
                                constant(usize::from(key.0 - Rk::CONSTANT)).map(|n| ("field", n))
                            })
                            .flatten();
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
                    | Op::Arith { a, .. }
                    | Op::Neg { a, .. }
                    | Op::Not { a, .. }
                    | Op::Len { a, .. }
                    | Op::Concat { a, .. }
                    | Op::Closure { a, .. }
                        if a == register =>
                    {
                        return None;
                    }
                    Op::SelfMethod { a, .. } if within(a, 2) => return None,
                    Op::LoadNil { a, count } if within(a, usize::from(count) + 1) => return None,
                    Op::ForPrep { a, .. } | Op::ForLoop { a, .. } if within(a, 4) => return None,
                    Op::ForEachLoop { a, .. } if within(a, 4) => return None,
                    // A call or `...` writes its first register and every one above it.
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
        let frame = self.frames.last()?;
        match self.call_site {
            CallSite::Call { register } => {
                let (proto, pc) = (frame.proto.clone(), frame.pc.checked_sub(1)?);
                self.describe_register(&proto, pc, register)
            }
            CallSite::Tail => {
                if frame.catch.is_some() || self.frames.len() < 2 {
                    return None;
                }
                // A metamethod's frame was set off by an instruction: the native is named for the event.
                if frame.boundary {
                    return frame
                        .metamethod
                        .map(|event| ("metamethod", event.as_bytes().to_vec()));
                }
                let caller = &self.frames[self.frames.len() - 2];
                let (proto, pc) = (caller.proto.clone(), caller.pc.checked_sub(1)?);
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
                Value::String(message) => message,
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
        // "attempt to call a nil value" becomes "attempt to call global 'f' (a nil value)".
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
            Ok(s) => LuaError::runtime(Value::String(s), Traceback::default(), false),
            Err(e) => e,
        }
    }

    /// Returns `count` values from `first` out of the running frame; true when that frame was a boundary.
    fn return_from_frame(&mut self, first: usize, count: usize) -> Result<bool, LuaError> {
        let frame = self.frames.pop().expect("a running frame");
        self.place_results(first, count, frame.slot, frame.want)?;
        if frame.catch.is_some() {
            self.stack[frame.slot - 1] = Value::Boolean(true);
            if self.top == frame.slot && frame.want < 0 {
                self.top = frame.slot;
            }
        }
        if frame.boundary {
            return Ok(true);
        }
        let caller = self.frames.last().expect("a caller");
        let caller_top = caller.base + usize::from(caller.proto.registers);
        if self.stack.len() < caller_top {
            self.set_stack(caller_top)?;
        }
        Ok(false)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
