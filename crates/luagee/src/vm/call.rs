//! Call dispatch, native calls, protected calls (`pcall`/`xpcall`), and error unwinding.

use crate::heap::{Function, NativeFn};
use crate::value::{FuncId, Value};

use super::{
    Args, CallSite, Catch, Exec, Frame, LuaError, MAX_NATIVE_DEPTH, Pending, Protected, Thrown,
    VALUES_PER_FUEL, Vm,
};

impl Vm {
    /// Calls a metamethod (or any function) from inside an instruction with these arguments; its first result.
    pub(crate) fn call_meta(&mut self, function: Value, args: &[Value]) -> Result<Value, LuaError> {
        self.call_as(function, args, CallSite::Native)
    }

    /// Calls the handler of a metamethod `event`: as `call_meta`, the handler (if a native) named for the event when
    /// an instruction set it off, as LuaJIT names it.
    pub(super) fn call_metamethod(
        &mut self,
        handler: Value,
        args: &[Value],
        event: &'static str,
    ) -> Result<Value, LuaError> {
        // Set off by a native (`tostring`, `table.concat`), it is a call from that native.
        let site = if self.call_site == CallSite::None {
            CallSite::Meta { event }
        } else {
            CallSite::Native
        };
        self.call_as(handler, args, site)
    }

    fn call_as(
        &mut self,
        function: Value,
        args: &[Value],
        site: CallSite,
    ) -> Result<Value, LuaError> {
        let slot = self.stack.len();
        self.push(function)?;
        for &arg in args {
            self.push(arg)?;
        }
        let count = self.call_value_as(slot, args.len(), site)?;
        let result = if count > 0 {
            self.stack[slot]
        } else {
            Value::Nil
        };
        self.stack.truncate(slot);
        Ok(result)
    }

    /// Calls the function at `slot` with the `count` arguments after it; its results end up from `slot` on, the stack
    /// ends after them, and their number is returned.
    pub(crate) fn call_value(&mut self, slot: usize, count: usize) -> Result<usize, LuaError> {
        self.call_value_as(slot, count, CallSite::Native)
    }

    /// `call_value`, a native callee being called as `site` says.
    fn call_value_as(
        &mut self,
        slot: usize,
        count: usize,
        site: CallSite,
    ) -> Result<usize, LuaError> {
        if self.retired {
            return Err(self.error(crate::error::RETIRED_MESSAGE));
        }
        self.stack.truncate(slot + 1 + count);
        let (function, count) = self.callable(slot, count)?;
        match self.heap.functions.get(function.0) {
            Function::Native { .. } => {
                // A native calling a native pays as a call instruction would: the callee may do no paid work at all,
                // so a native looping over callbacks (`table.foreachi(t, type)`) would otherwise run for free.
                if site == CallSite::Native {
                    self.charge_fuel(1)?;
                    crate::work::visit(crate::work::Work::Steps, 1);
                }
                self.call_native(function, slot, count, site)
            }
            Function::Lua { .. } => {
                let previous_native_depth = self.native_depth;
                self.enter_native()?;
                let depth = self.frames.len();
                let caller = std::mem::replace(&mut self.call_site, CallSite::None);
                let result = self
                    .push_frame(function, slot, count, -1, true)
                    .and_then(|()| {
                        if let CallSite::Meta { event } = site {
                            self.frames
                                .last_mut()
                                .expect("the frame just pushed")
                                .metamethod = Some(event);
                        }
                        self.execute(depth)
                    });
                self.call_site = caller;
                self.native_depth = previous_native_depth;
                match result {
                    Ok(Exec::Returned) => {
                        debug_assert_eq!(self.frames.len(), depth, "a returned call left no frame");
                        Ok(self.top - slot)
                    }
                    Ok(Exec::Yielded) => unreachable!("a yield across a native call is refused"),
                    // The failed call's frames stay for whoever catches the error: its handler sees them, then it
                    // drops them (`protect_with`, `execute`, or the host's call).
                    Err(e) => Err(e),
                }
            }
        }
    }

    fn enter_native(&mut self) -> Result<(), LuaError> {
        self.native_depth += 1;
        if self.native_depth > MAX_NATIVE_DEPTH {
            self.native_depth -= 1;
            return Err(self.error("C stack overflow"));
        }
        Ok(())
    }

    /// The function to call at `slot`, going through `__call` (which shifts the arguments right by one).
    pub(super) fn callable(
        &mut self,
        slot: usize,
        count: usize,
    ) -> Result<(FuncId, usize), LuaError> {
        for count in (count..).take(100) {
            let value = self.stack[slot];
            if let Value::Function(f) = value {
                return Ok((f, count));
            }
            let handler = self.metamethod(value, self.names.call);
            if handler == Value::Nil {
                return Err(self.call_error(value));
            }
            self.charge_fuel(1 + ((self.stack.len() - slot) as u64 / VALUES_PER_FUEL as u64))?;
            self.reserve_stack(self.stack.len() + 1)?;
            self.stack.insert(slot, handler);
        }
        Err(self.error("loop in __call"))
    }

    fn call_error(&mut self, value: Value) -> LuaError {
        self.error(format!("attempt to call a {} value", Self::type_of(value)))
    }

    /// Calls a native function at `slot` with `count` arguments; moves its results to `slot`.
    pub(super) fn call_native(
        &mut self,
        function: FuncId,
        slot: usize,
        count: usize,
        site: CallSite,
    ) -> Result<usize, LuaError> {
        let Function::Native {
            function: native, ..
        } = self.heap.functions.get(function.0)
        else {
            unreachable!("a native")
        };
        let native = native.clone();
        let serial = self
            .next_serial
            .checked_add(1)
            .ok_or_else(|| self.error("callback invocation limit exceeded"))?;
        self.next_serial = serial;
        let previous_native_depth = self.native_depth;
        self.enter_native()?;
        let previous_serial = std::mem::replace(&mut self.active_serial, serial);
        let previous_host_depth = self.host_depth;
        if matches!(native, NativeFn::Host(_)) {
            self.host_depth += 1;
        }
        let caller = std::mem::replace(&mut self.call_site, site);
        self.stack.truncate(slot + 1 + count);
        let args = Args {
            owner: self.owner,
            serial,
            base: slot + 1,
            count,
        };
        let result_start = self.stack.len();
        let result = self.unwind_scope(|vm| match &native {
            NativeFn::Builtin(f) => f(vm, args),
            NativeFn::Host(f) => f(vm, args),
        });
        let result = match result {
            Err(LuaError::Runtime(thrown)) if matches!(native, NativeFn::Host(_)) => self
                .validate(thrown.value)
                .and(Err(LuaError::Runtime(thrown))),
            other => other,
        };
        self.native_depth = previous_native_depth;
        self.call_site = caller;
        self.active_serial = previous_serial;
        self.host_depth = previous_host_depth;
        let results = result?;
        if matches!(native, NativeFn::Host(_))
            && results > self.stack.len().saturating_sub(result_start)
        {
            return Err(self.error("invalid host result count"));
        }
        let start = self.stack.len() - results;
        self.stack.copy_within(start.., slot);
        self.stack.truncate(slot + results);
        self.top = slot + results;
        Ok(results)
    }

    /// The upvalues (cells) and closure data for the native being called: its own upvalues.
    pub(crate) fn native_upvalue(&self, args: Args, i: usize) -> Value {
        let Value::Function(f) = self.stack[args.base - 1] else {
            return Value::Nil;
        };
        match self.heap.functions.get(f.0) {
            Function::Native { upvalues, .. } => upvalues.get(i).copied().unwrap_or(Value::Nil),
            Function::Lua { .. } => Value::Nil,
        }
    }

    /// Pushes a frame for a Lua function at `slot` called with `count` arguments.
    pub(crate) fn push_frame(
        &mut self,
        function: FuncId,
        slot: usize,
        count: usize,
        want: i32,
        boundary: bool,
    ) -> Result<(), LuaError> {
        if self.frames.len() >= self.limits.call_depth as usize {
            return Err(self.error("stack overflow"));
        }
        let Function::Lua {
            proto, upvalues, ..
        } = self.heap.functions.get(function.0)
        else {
            unreachable!("a Lua function")
        };
        let (proto, upvalues) = (proto.clone(), upvalues.clone());
        let params = usize::from(proto.params);
        let given = count.min(params);
        let first = slot + 1;
        let (base, varargs) = if proto.vararg {
            let base = first + count;
            self.set_stack(base + given)?;
            for i in 0..given {
                self.stack[base + i] = self.stack[first + i];
            }
            (
                base,
                (first + params.min(count), count.saturating_sub(params)),
            )
        } else {
            (first, (0, 0))
        };
        self.stack.truncate(base + given);
        self.set_stack(base + usize::from(proto.registers))?;
        self.reserve_frame()?;
        self.frames.push(Frame {
            function,
            proto,
            upvalues,
            pc: 0,
            base,
            slot,
            want,
            varargs,
            boundary,
            catch: None,
            metamethod: None,
        });
        Ok(())
    }

    /// Puts `count` results from `from` at `slot` as a caller wanting `want` expects them, and returns where the
    /// caller's stack must end at least.
    pub(super) fn place_results(
        &mut self,
        from: usize,
        count: usize,
        slot: usize,
        want: i32,
    ) -> Result<(), LuaError> {
        // Moving many values is work one instruction must not get for free.
        self.charge_fuel((count / VALUES_PER_FUEL) as u64)?;
        if from != slot {
            self.stack.copy_within(from..from + count, slot);
        }
        if want < 0 {
            self.stack.truncate(slot + count);
            self.top = slot + count;
        } else {
            let want = want as usize;
            self.stack.truncate(slot + count.min(want));
            self.set_stack(slot + want)?;
            self.top = slot + want;
        }
        Ok(())
    }

    /// Runs Lua frames until the boundary frame that started this loop (the frame at `boundary`, the innermost) returns
    /// or the coroutine yields; an error stops at the innermost `pcall` this loop runs.
    pub(crate) fn execute(&mut self, boundary: usize) -> Result<Exec, LuaError> {
        // This loop runs the frames from its boundary up. A native's failed call leaves its frames above them (none
        // of which catches), for the handler of the frame that catches to see; that frame drops them. The caller
        // knows the boundary: finding it would walk every frame of a deep coroutine at each resume.
        assert!(
            self.frames[boundary].boundary,
            "execution starts at a boundary frame"
        );
        debug_assert!(
            self.frames[boundary + 1..].iter().all(|f| !f.boundary),
            "the boundary is the innermost"
        );
        loop {
            if self.retired {
                return Err(self.error(crate::error::RETIRED_MESSAGE));
            }
            let result = self.run();
            if self.retired {
                return Err(self.error(crate::error::RETIRED_MESSAGE));
            }
            match result {
                Err(LuaError::Runtime(thrown)) => self.catch(boundary, thrown)?,
                other => return other,
            }
        }
    }

    /// Hands an error to the innermost `pcall` this loop runs (its handler runs first, where the error happened),
    /// which then returns `false` and the error; with none, the error goes on out. Out of line: every native re-entry
    /// nests `execute`, and this keeps its frame small.
    #[inline(never)]
    fn catch(&mut self, boundary: usize, thrown: Box<Thrown>) -> Result<(), LuaError> {
        let Some(at) = self.frames[boundary..]
            .iter()
            .rposition(|f| f.catch.is_some())
        else {
            return Err(LuaError::Runtime(thrown));
        };
        let frame = &self.frames[boundary + at];
        let (slot, catch) = (frame.slot, frame.catch.expect("a catching frame"));
        let value = self.handle(catch.handler, thrown.value)?;
        self.frames.truncate(boundary + at);
        self.stack.truncate(slot);
        self.finish_protected(slot - 1, value, catch.want)
    }

    /// What a failed protected call returns besides `false`: the error, or what the `xpcall` handler made of it. The
    /// handler runs where the error happened, the failed call's frames still there (so `debug.traceback` shows them),
    /// as in LuaJIT; an error in the handler is "error in error handling".
    pub(crate) fn handle(&mut self, handler: Value, error: Value) -> Result<Value, LuaError> {
        if self.retired {
            return Err(self.error(crate::error::RETIRED_MESSAGE));
        }
        if handler == Value::Nil {
            return Ok(error);
        }
        match self.protect(|vm| vm.call_meta(handler, &[error])) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Ok(Value::String(self.heap.intern(b"error in error handling")?)),
            Err(limit) => Err(limit),
        }
    }

    /// Runs `f`, turning a Lua error into Ok(Err(value)) and restoring the frames and nesting; limits pass through.
    pub(crate) fn protect<T>(
        &mut self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<Result<T, Value>, LuaError> {
        self.protect_with(Value::Nil, f)
    }

    /// [`protect`](Self::protect) with a message handler, which runs on the error before the failed call's frames
    /// are dropped.
    pub(crate) fn protect_with<T>(
        &mut self,
        handler: Value,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<Result<T, Value>, LuaError> {
        let depth = self.frames.len();
        let native_depth = self.native_depth;
        let stack = self.stack.len();
        if self.retired {
            return Err(self.error(crate::error::RETIRED_MESSAGE));
        }
        let mut vm = self.root_guard();
        if handler != Value::Nil {
            vm.push_root(handler)?;
        }
        let result = f(&mut vm);
        if vm.retired {
            return Err(vm.error(crate::error::RETIRED_MESSAGE));
        }
        match result {
            Ok(value) => Ok(Ok(value)),
            Err(LuaError::Runtime(thrown)) => {
                let value = vm.handle(handler, thrown.value);
                vm.frames.truncate(depth);
                vm.native_depth = native_depth;
                vm.stack.truncate(stack);
                value.map(Err)
            }
            Err(limit) => Err(limit),
        }
    }

    /// Puts `false, value` where the protected call sat, as its caller wants, and gives the caller its registers back.
    fn finish_protected(&mut self, slot: usize, value: Value, want: i32) -> Result<(), LuaError> {
        self.stack.truncate(slot);
        self.push(Value::Boolean(false))?;
        self.push(value)?;
        self.place_results(slot, 2, slot, want)?;
        if let Some(caller) = self.frames.last() {
            let top = caller.base + usize::from(caller.proto.registers);
            if self.stack.len() < top {
                self.set_stack(top)?;
            }
        }
        Ok(())
    }

    /// Whether a native is `pcall` (Some(false)) or `xpcall` (Some(true)).
    pub(super) fn protected_kind(&self, function: FuncId) -> Option<bool> {
        match self.heap.functions.get(function.0) {
            Function::Native {
                function: NativeFn::Builtin(_),
                name: "pcall",
                ..
            } => Some(false),
            Function::Native {
                function: NativeFn::Builtin(_),
                name: "xpcall",
                ..
            } => Some(true),
            _ => None,
        }
    }

    /// `pcall(f, ...)` or `xpcall(f, handler, ...)` called from Lua at `slot`: a Lua `f` runs as a frame that catches
    /// errors (so a coroutine may yield inside it), returning true; a native `f` runs here, returning false.
    pub(super) fn protected(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        xpcall: bool,
    ) -> Result<Protected, LuaError> {
        let name = if xpcall { "xpcall" } else { "pcall" };
        let needed = if xpcall { 2 } else { 1 };
        if count < needed {
            let message = format!("bad argument #{} to '{name}' (value expected)", count + 1);
            return Err(self.error(message));
        }
        let handler = if xpcall {
            self.stack.remove(slot + 2)
        } else {
            Value::Nil
        };
        // Keep `handler` rooted across `callable`, `push_frame`, and `call_native` so GC cannot sweep it.
        let mut vm = self.root_guard();
        if handler != Value::Nil {
            vm.push_root(handler)?;
        }
        let count = count + 1 - needed;
        let (function, count) =
            match vm.protect_with(handler, |vm| vm.callable(slot + 1, count - 1))? {
                Ok(called) => called,
                Err(value) => {
                    vm.finish_protected(slot, value, want)?;
                    return Ok(Protected::Done);
                }
            };
        let inner_want = if want < 0 { -1 } else { (want - 1).max(0) };
        if matches!(vm.heap.functions.get(function.0), Function::Lua { .. }) {
            vm.push_frame(function, slot + 1, count, inner_want, false)?;
            vm.frames.last_mut().expect("the protected frame").catch =
                Some(Catch { handler, want });
            return Ok(Protected::Frame);
        }
        match vm.protect_with(handler, |vm| {
            vm.call_native(function, slot + 1, count, CallSite::Native)
        })? {
            Ok(_) if vm.yielding => {
                vm.yielding = false;
                let current = vm.current;
                let thread = vm.threads.get_mut(current.0);
                thread.pending = Some(Pending {
                    values: slot + 1,
                    slot,
                    want,
                    protected: true,
                });
                return Ok(Protected::Yielded);
            }
            Ok(produced) => {
                vm.stack[slot] = Value::Boolean(true);
                vm.place_results(slot, produced + 1, slot, want)?;
            }
            Err(value) => vm.finish_protected(slot, value, want)?,
        }
        Ok(Protected::Done)
    }
}
