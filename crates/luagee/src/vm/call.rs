//! Call dispatch, native calls, protected calls (`pcall`/`xpcall`), and error unwinding.

use crate::heap::{Function, NativeFn};
use crate::value::{LocalHandle, SlotVal};

use super::{
    Args, CallSite, Catch, Exec, Frame, LuaError, MAX_NATIVE_DEPTH, Pending, Protected, Thrown,
    VALUES_PER_FUEL, Vm,
};

impl Vm {
    /// Calls a metamethod (or any function) from inside an instruction with these arguments; its first result.
    pub(crate) fn call_meta(
        &mut self,
        function: SlotVal,
        args: &[SlotVal],
    ) -> Result<SlotVal, LuaError> {
        self.call_as(function, args, CallSite::Native)
    }

    /// Calls the handler of a metamethod `event`: as `call_meta`, the handler (if a native) named for the event when
    /// an instruction set it off, as LuaJIT names it.
    pub(super) fn call_metamethod(
        &mut self,
        handler: SlotVal,
        args: &[SlotVal],
        event: &'static str,
    ) -> Result<SlotVal, LuaError> {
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
        function: SlotVal,
        args: &[SlotVal],
        site: CallSite,
    ) -> Result<SlotVal, LuaError> {
        // A synchronous callback crosses a native boundary as well as running its own code.
        self.charge_fuel(4)?;
        crate::work::visit(crate::work::Work::Steps, 4);
        let slot = self.stack.len();
        self.push(function)?;
        for &arg in args {
            self.push(arg)?;
        }
        let count = self.call_value_as(slot, args.len(), site)?;
        let result = if count > 0 {
            self.stack[slot]
        } else {
            SlotVal::Nil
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
    pub(super) fn call_value_as(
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
        match self.heap.functions.get(function) {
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

    pub(super) fn enter_native(&mut self) -> Result<(), LuaError> {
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
    ) -> Result<(LocalHandle, usize), LuaError> {
        for count in (count..).take(100) {
            let value = self.stack[slot];
            if let SlotVal::Function(f) = value {
                return Ok((f, count));
            }
            let handler = self.metamethod(value, self.names.call);
            if handler.is_nil() {
                return Err(self.call_error(value));
            }
            self.charge_fuel(1 + ((self.stack.len() - slot) as u64 / VALUES_PER_FUEL as u64))?;
            self.reserve_stack(self.stack.len() + 1)?;
            self.stack.insert(slot, handler);
        }
        Err(self.error("loop in __call"))
    }

    fn call_error(&mut self, value: SlotVal) -> LuaError {
        self.error(format!("attempt to call a {} value", value.type_name()))
    }

    /// Calls a native function at `slot` with `count` arguments; moves its results to `slot`.
    pub(super) fn call_native(
        &mut self,
        function: LocalHandle,
        slot: usize,
        count: usize,
        site: CallSite,
    ) -> Result<usize, LuaError> {
        self.call_native_cached(function, slot, count, site, None)
    }

    /// Calls a native function at `slot` with `count` arguments, reusing a per-VM host callback cache
    /// when available to avoid `Arc` refcount traffic on hot host calls.
    pub(super) fn call_native_cached(
        &mut self,
        function: LocalHandle,
        slot: usize,
        count: usize,
        site: CallSite,
        host_cache: Option<
            &mut [Option<std::sync::Arc<crate::heap::HostFn>>; super::HOST_CACHE_LEN],
        >,
    ) -> Result<usize, LuaError> {
        let Function::Native {
            function: native, ..
        } = self.heap.functions.get(function)
        else {
            unreachable!("a native")
        };
        let mut owned_host: Option<std::sync::Arc<crate::heap::HostFn>> = None;
        let (builtin, cached_host) = match native {
            NativeFn::Builtin(f) => (Some(*f), None),
            NativeFn::Host(f) => {
                if let Some(cache) = host_cache {
                    let hslot = (function.index() as usize) & (super::HOST_CACHE_LEN - 1);
                    if !matches!(&cache[hslot], Some(cached) if std::sync::Arc::ptr_eq(cached, f)) {
                        super::RunCache::store_host(&mut cache[hslot], f);
                    }
                    (None, cache[hslot].as_deref())
                } else {
                    owned_host = Some(std::sync::Arc::clone(f));
                    (None, None)
                }
            }
        };
        let host = cached_host.or(owned_host.as_deref());
        let is_host = host.is_some();
        let serial = self
            .next_serial
            .checked_add(1)
            .ok_or_else(|| self.error("callback invocation limit exceeded"))?;
        self.next_serial = serial;
        let previous_native_depth = self.native_depth;
        self.enter_native()?;
        let previous_serial = std::mem::replace(&mut self.active_serial, serial);
        let previous_host_depth = self.host_depth;
        if is_host {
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
        let result = self.unwind_scope(|vm| {
            if let Some(f) = builtin {
                f(vm, args)
            } else {
                host.expect("host callback")(vm, args)
            }
        });
        let result = match result {
            Err(LuaError::Runtime(thrown)) if is_host => self
                .validate(thrown.value)
                .and(Err(LuaError::Runtime(thrown))),
            other => other,
        };
        self.native_depth = previous_native_depth;
        self.call_site = caller;
        self.active_serial = previous_serial;
        self.host_depth = previous_host_depth;
        let results = match result {
            Ok(results) => results,
            Err(error) => {
                self.yielding = false;
                return Err(error);
            }
        };
        if is_host && results > self.stack.len().saturating_sub(result_start) {
            self.yielding = false;
            return Err(self.error("invalid host result count"));
        }
        let start = self.stack.len() - results;
        self.stack.copy_within(start.., slot);
        self.stack.truncate(slot + results);
        self.top = slot + results;
        Ok(results)
    }

    /// The upvalues (cells) and closure data for the native being called: its own upvalues.
    pub(crate) fn native_upvalue(&self, args: Args, i: usize) -> SlotVal {
        let SlotVal::Function(f) = self.stack[args.base - 1] else {
            return SlotVal::Nil;
        };
        match self.heap.functions.get(f) {
            Function::Native { upvalues, .. } => upvalues.get(i).copied().unwrap_or(SlotVal::Nil),
            Function::Lua { .. } => SlotVal::Nil,
        }
    }

    /// Pushes a frame for a Lua function at `slot` called with `count` arguments.
    #[inline]
    pub(crate) fn push_frame(
        &mut self,
        function: LocalHandle,
        slot: usize,
        count: usize,
        want: i32,
        boundary: bool,
    ) -> Result<(), LuaError> {
        if self.frames.len() >= self.limits.call_depth as usize {
            return Err(self.error("stack overflow"));
        }
        let Function::Lua { proto, .. } = self.heap.functions.get(function) else {
            unreachable!("a Lua function")
        };
        let params = usize::from(proto.params);
        let registers = proto.registers;
        let vararg = proto.vararg;
        let given = count.min(params);
        let first = slot + 1;
        let (base, varargs) = if !vararg {
            let needed = first + usize::from(registers);
            let filled = first + given;
            if needed <= self.stack.len() {
                if filled < needed {
                    self.stack[filled..needed].fill(SlotVal::Nil);
                }
                self.stack.truncate(needed);
            } else {
                self.stack.truncate(filled);
                self.set_stack(needed)?;
            }
            (first, (0, 0))
        } else {
            let base = first + count;
            self.set_stack(base + given)?;
            for i in 0..given {
                self.stack[base + i] = self.stack[first + i];
            }
            self.stack.truncate(base + given);
            self.set_stack(base + usize::from(registers))?;
            (
                base,
                (first + params.min(count), count.saturating_sub(params)),
            )
        };
        if self.frames.len() == self.frames.capacity() {
            self.reserve_frame()?;
        }
        self.frames.push(Frame {
            function,
            pc: 0,
            base,
            slot,
            want,
            registers,
            varargs,
            boundary,
            catch: None,
            metamethod: None,
        });
        Ok(())
    }

    /// Puts `count` results from `from` at `slot` as a caller wanting `want` expects them.
    #[inline]
    pub(super) fn place_results(
        &mut self,
        from: usize,
        count: usize,
        slot: usize,
        want: i32,
    ) -> Result<(), LuaError> {
        // Moving many values is work one instruction must not get for free.
        if count >= VALUES_PER_FUEL {
            self.charge_fuel((count / VALUES_PER_FUEL) as u64)?;
        }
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
        assert!(
            self.frames[boundary].boundary,
            "execution starts at a boundary frame"
        );
        debug_assert!(
            self.frames[boundary + 1..].iter().all(|f| !f.boundary),
            "the boundary is the innermost"
        );
        let mut cache = self.run_cache.take();
        if cache.is_none() && self.native_depth == 0 {
            cache = Some(super::RunCache::boxed(self.gc_epoch));
        }
        let outcome = loop {
            if let Err(err) = self.check_active() {
                break Err(err);
            }
            let result = self.run(cache.as_deref_mut());
            if let Err(err) = self.check_active() {
                break Err(err);
            }
            match result {
                Err(LuaError::Runtime(thrown)) => {
                    if let Err(err) = self.catch(boundary, thrown) {
                        break Err(err);
                    }
                }
                other => break other,
            }
        };
        if let Some(mut cache) = cache {
            if !self.retired {
                if cache.epoch != self.gc_epoch {
                    cache.clear(self.gc_epoch);
                }
                self.run_cache = Some(cache);
            }
        }
        outcome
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
        let value = self.handle(catch.handler, SlotVal::from_validated(thrown.value))?;
        self.frames.truncate(boundary + at);
        self.stack.truncate(slot);
        self.finish_protected(slot - 1, value, catch.want)
    }

    /// What a failed protected call returns besides `false`: the error, or what the `xpcall` handler made of it. The
    /// handler runs where the error happened, the failed call's frames still there (so `debug.traceback` shows them),
    /// as in LuaJIT; an error in the handler is "error in error handling".
    pub(crate) fn handle(&mut self, handler: SlotVal, error: SlotVal) -> Result<SlotVal, LuaError> {
        self.handle_checked(handler, error).map(|(value, _)| value)
    }

    /// As [`handle`](Self::handle), also reporting whether the handler itself failed (`LUA_ERRERR`).
    pub(crate) fn handle_checked(
        &mut self,
        handler: SlotVal,
        error: SlotVal,
    ) -> Result<(SlotVal, bool), LuaError> {
        if self.retired {
            return Err(self.error(crate::error::RETIRED_MESSAGE));
        }
        if handler.is_nil() {
            return Ok((error, false));
        }
        match self.protect(|vm| vm.call_meta(handler, &[error])) {
            Ok(Ok(value)) => Ok((value, false)),
            Ok(Err(_)) => Ok((
                SlotVal::String(self.heap.intern(b"error in error handling")?),
                true,
            )),
            Err(limit) => Err(limit),
        }
    }

    /// Runs `f`, turning a Lua error into Ok(Err(value)) and restoring the frames and nesting; limits pass through.
    pub(crate) fn protect<T>(
        &mut self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<Result<T, SlotVal>, LuaError> {
        self.protect_with(SlotVal::Nil, f)
    }

    /// [`protect`](Self::protect) with a message handler, which runs on the error before the failed call's frames
    /// are dropped.
    pub(crate) fn protect_with<T>(
        &mut self,
        handler: SlotVal,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<Result<T, SlotVal>, LuaError> {
        self.protect_with_checked(handler, f)
            .map(|r| r.map_err(|(value, _)| value))
    }

    /// As [`protect_with`](Self::protect_with), also reporting whether the error handler itself raised an error.
    pub(crate) fn protect_with_checked<T>(
        &mut self,
        handler: SlotVal,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<Result<T, (SlotVal, bool)>, LuaError> {
        let depth = self.frames.len();
        let native_depth = self.native_depth;
        let stack = self.stack.len();
        self.check_active()?;
        let mut vm = self.root_guard();
        if !handler.is_nil() {
            vm.push_root(handler)?;
        }
        let result = f(&mut vm);
        vm.check_active()?;
        match result {
            Ok(value) => Ok(Ok(value)),
            Err(LuaError::Runtime(thrown)) => {
                let value = vm.handle_checked(handler, SlotVal::from_validated(thrown.value));
                vm.frames.truncate(depth);
                vm.native_depth = native_depth;
                vm.stack.truncate(stack);
                value.map(Err)
            }
            Err(limit) => Err(limit),
        }
    }

    /// Puts `false, value` where the protected call sat, as its caller wants, and gives the caller its registers back.
    fn finish_protected(&mut self, slot: usize, value: SlotVal, want: i32) -> Result<(), LuaError> {
        self.stack.truncate(slot);
        self.push(SlotVal::Boolean(false))?;
        self.push(value)?;
        self.place_results(slot, 2, slot, want)?;
        self.restore_frame_top()
    }

    /// Whether a native is `pcall` (Some(false)) or `xpcall` (Some(true)).
    pub(super) fn protected_kind(&self, function: LocalHandle) -> Option<bool> {
        match self.heap.functions.get(function) {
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
            SlotVal::Nil
        };
        let count = count + 1 - needed;
        let inner_want = if want < 0 { -1 } else { (want - 1).max(0) };
        match self.protect_with(handler, |vm| {
            let (function, count) = vm.callable(slot + 1, count - 1)?;
            if matches!(vm.heap.functions.get(function), Function::Lua { .. }) {
                vm.push_frame(function, slot + 1, count, inner_want, false)?;
                vm.frames.last_mut().expect("the protected frame").catch =
                    Some(Catch { handler, want });
                return Ok(None);
            }
            vm.call_native(function, slot + 1, count, CallSite::Native)
                .map(Some)
        })? {
            Ok(None) => return Ok(Protected::Frame),
            Ok(Some(_)) if self.yielding => {
                self.yielding = false;
                let current = self.current;
                let thread = self.heap.threads.get_mut(current);
                thread.pending = Some(Pending {
                    values: slot + 1,
                    slot,
                    want,
                    protected: true,
                });
                return Ok(Protected::Yielded);
            }
            Ok(Some(produced)) => {
                self.stack[slot] = SlotVal::Boolean(true);
                self.place_results(slot, produced + 1, slot, want)?;
            }
            Err(value) => self.finish_protected(slot, value, want)?,
        }
        Ok(Protected::Done)
    }
}
