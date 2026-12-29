//! The host's handle on an interpreter.

use std::sync::Arc;

use crate::heap::{Function, LuaUpvalues};
use crate::value::{LocalHandle, SlotVal, TableId, ThreadId, Value};
use crate::vm::{LuaError, PcallOutcome, PrintSink, ResumeOutcome, Thrown, Vm};
use crate::work::WorkRecorder;
use crate::{Error, Keys, Limit, Limits};
use luagee_syntax::ParseError;

/// A host function: it reads its arguments with [`Vm`]'s accessors and pushes its results, returning their count.
pub type HostFunction = Arc<crate::heap::HostFn>;

/// A sandboxed interpreter with the standard library open. Interpreters share no script state; an opaque
/// process-local identity counter distinguishes their host handles, even with identical keys.
pub struct Lua {
    vm: Vm,
}

/// Restores top-level call state on both normal return and host Rust unwinding.
struct CallScope<'a> {
    vm: &'a mut Vm,
    slot: usize,
    budget: u64,
    charge_tick: bool,
    completed: bool,
}

impl Drop for CallScope<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.vm.retired = true;
            self.vm.heap.refresh_arena_slack();
        }
        if self.charge_tick {
            self.vm.tick_fuel = self
                .vm
                .tick_fuel
                .saturating_sub(self.budget.saturating_sub(self.vm.heap.fuel.left));
        }
        self.vm.stack.truncate(self.slot);
        self.vm.temp_roots.clear();
        self.vm.frames.clear();
        self.vm.unwind_conts_on_error(0);
        self.vm.native_depth = 0;
        self.vm.host_depth = 0;
        self.vm.native_c_frames = 0;
        self.vm.err_native_c_frames = 0;
        self.vm.resumed_depth = 0;
        self.vm.finalizer_depth = 0;
        self.vm.active_serial = 0;
        self.vm.call_site = crate::vm::CallSite::None;
        self.vm.yielding = false;
    }
}

/// Compiles source into a function in the thread's globals: `Ok(Err((line, message)))` when it does not compile.
pub(crate) fn compile_chunk(
    vm: &mut Vm,
    source: &[u8],
    name: LocalHandle,
    chunk: &str,
) -> Result<Result<SlotVal, (u32, String)>, LuaError> {
    let mut stage = 0u8;
    loop {
        let attempt = compile_chunk_once(vm, source, name, chunk);
        match attempt {
            Err(LuaError::Limit(Limit::Memory)) => {
                if !vm.oom_retry_step(&[SlotVal::string(name)], &mut stage)? {
                    return Err(LuaError::Limit(Limit::Memory));
                }
            }
            other => return other,
        }
    }
}

fn compile_chunk_once(
    vm: &mut Vm,
    source: &[u8],
    name: LocalHandle,
    chunk: &str,
) -> Result<Result<SlotVal, (u32, String)>, LuaError> {
    let budget = vm.heap.room_to_ceiling();
    let parsed = match luagee_syntax::parse_with_work(
        source,
        vm.limits.syntax_depth,
        vm.limits.string_length,
        budget,
        &mut vm.heap.fuel,
        WorkRecorder,
    ) {
        Ok(parsed) => parsed,
        Err(ParseError::Syntax(e)) => {
            return Ok(Err((e.line, format!("{chunk}:{}: {}", e.line, e.message))));
        }
        Err(ParseError::Limit(limit)) => return Err(LuaError::Limit(limit)),
    };
    let (proto, charged_protos) = match crate::compiler::compile(
        parsed,
        chunk.into(),
        name,
        &mut vm.heap,
        vm.limits.syntax_depth,
        vm.limits.function_upvalues,
    ) {
        Ok(compiled) => compiled,
        Err(ParseError::Syntax(e)) => {
            return Ok(Err((e.line, format!("{chunk}:{}: {}", e.line, e.message))));
        }
        Err(ParseError::Limit(limit)) => return Err(LuaError::Limit(limit)),
    };
    let function = Function::Lua {
        proto,
        upvalues: LuaUpvalues::Empty,
        env: vm.thread_env(vm.current),
    };
    let id = match vm.heap.new_function(function) {
        Ok(id) => id,
        Err(error) => {
            vm.heap.memory = vm.heap.memory.saturating_sub(charged_protos);
            return Err(error);
        }
    };
    vm.heap.record_swept_delta(charged_protos);
    Ok(Ok(SlotVal::function(id)))
}

impl Lua {
    /// An interpreter with these limits and keys; `Error::InvalidLimits` when the limits cannot hold one.
    pub fn new(limits: Limits, keys: Keys) -> Result<Lua, Error> {
        limits.validate().map_err(Error::InvalidLimits)?;
        let owner = crate::value::next_owner()?;
        let mut vm = Vm::new(limits, keys, owner).map_err(|e| to_error(None, e))?;
        vm.unmetered(crate::stdlib::open)
            .map_err(|e| to_error(None, e))?;
        vm.heap.gc_alloc = 0;
        vm.gc_threshold = vm.next_runway(vm.heap.memory);
        Ok(Lua { vm })
    }

    /// An interpreter with an empty global environment (no standard libraries opened yet).
    pub fn new_empty(limits: Limits, keys: Keys) -> Result<Lua, Error> {
        limits.validate().map_err(Error::InvalidLimits)?;
        let owner = crate::value::next_owner()?;
        let vm = Vm::new(limits, keys, owner).map_err(|e| to_error(None, e))?;
        Ok(Lua { vm })
    }

    pub(crate) fn from_vm(vm: Vm) -> Lua {
        Lua { vm }
    }

    pub(crate) fn into_vm(self) -> Vm {
        self.vm
    }

    /// Current interpreter limits.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.vm.limits()
    }

    /// Whether a host callback is currently active on this interpreter.
    #[must_use]
    pub fn in_callback(&self) -> bool {
        self.vm.host_depth > 0
    }

    /// Read-only access to the underlying [`Vm`].
    #[must_use]
    pub fn vm_ref(&self) -> &Vm {
        &self.vm
    }

    /// The shared immutable bytes of a string value, or `None` for non-strings or stale handles.
    #[must_use]
    pub fn string_bytes_arc(&self, value: Value) -> Option<Arc<[u8]>> {
        self.vm.string_bytes_arc(value)
    }

    /// Updates interpreter limits after validation, adjusting memory cap, GC threshold, and tick fuel.
    pub fn set_limits(&mut self, limits: Limits) -> Result<(), Error> {
        limits.validate().map_err(Error::InvalidLimits)?;
        self.ensure_active()?;
        self.vm
            .set_limits(limits)
            .map_err(|e| to_error(Some(&self.vm), e))
    }

    /// Replaces the table/string SipHash key and reseeds `math.random` in place.
    pub fn set_keys(&mut self, keys: Keys) {
        self.vm.set_keys(keys);
    }

    /// Where `print` writes; without one it writes nothing.
    pub fn set_print(&mut self, sink: PrintSink) {
        self.vm.print = Some(sink);
    }

    /// What `require`, `loadfile`, and `dofile` read modules from; without one, no module is found.
    pub fn set_loader(&mut self, loader: impl crate::Loader + 'static) {
        self.vm.loader = Some(Box::new(loader));
    }

    fn prepare_call_fuel(&self) -> (u64, Limit) {
        let budget = self.vm.limits.fuel_per_call.min(self.vm.tick_fuel);
        let limit = if self.vm.limits.fuel_per_call <= self.vm.tick_fuel {
            Limit::FuelPerCall
        } else {
            Limit::FuelPerTick
        };
        (budget, limit)
    }

    fn host_op<T>(&mut self, f: impl FnOnce(&mut Vm) -> Result<T, LuaError>) -> Result<T, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        vm.unmetered(f).map_err(|e| to_error(Some(vm), e))
    }

    fn setup_or_metered<T>(
        &mut self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, Error> {
        if self.vm.host_depth > 0 {
            self.ensure_active()?;
            let vm = &mut self.vm;
            f(vm).map_err(|e| to_error(Some(vm), e))
        } else {
            self.host_op(f)
        }
    }

    /// Starts a host tick: the fuel all calls of the tick may spend is full again.
    pub fn begin_tick(&mut self) {
        self.vm.tick_fuel = self.vm.limits.fuel_per_tick;
        if self.vm.host_depth == 0 {
            let (budget, limit) = self.prepare_call_fuel();
            self.vm.heap.fuel.left = budget;
            self.vm.heap.fuel.limit = limit;
        }
    }

    /// The fuel the current tick has left; what the tick's calls spent is `fuel_per_tick` minus this.
    #[must_use]
    pub fn tick_fuel_left(&self) -> u64 {
        self.vm.tick_fuel
    }

    /// Compiles source into a function (not run yet). The chunk name is what error positions print.
    ///
    /// At top level this runs outside script fuel (source, memory, and string-length limits still apply); inside a
    /// host callback it charges the active fuel budget.
    pub fn load(&mut self, chunk: &str, source: &[u8]) -> Result<Value, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        if chunk.len().saturating_add(1) > vm.limits.string_length {
            let err = vm.string_overflow();
            return Err(to_error(Some(vm), err));
        }
        if vm.host_depth > 0 {
            let compiled = vm
                .new_string_slot(format!("@{chunk}").as_bytes())
                .and_then(|name| {
                    let Some(name) = name.as_string() else {
                        unreachable!("new_string_slot returns a string")
                    };
                    crate::stdlib::compile_source(vm, source, name, chunk, 0)
                })
                .map_err(|e| to_error(Some(vm), e))?;
            return compiled
                .map(|slot| vm.to_value(slot))
                .map_err(|(line, message)| Error::Syntax {
                    chunk: chunk.to_owned(),
                    line,
                    message,
                });
        }
        // The host's own loading is not a script's work: it spends no script fuel (the source limits still hold).
        // As a file is in Lua, the chunk's source is "@" and its name.
        let (saved_scripts, saved_modules) = (vm.scripts_loaded, vm.modules_loaded);
        let attempt = |vm: &mut Vm| {
            vm.heap
                .intern(format!("@{chunk}").as_bytes())
                .and_then(|name| crate::stdlib::compile_source(vm, source, name, chunk, 0))
        };
        let compiled = match vm.unmetered(attempt) {
            Err(LuaError::Limit(Limit::Memory)) => {
                vm.scripts_loaded = saved_scripts;
                vm.modules_loaded = saved_modules;
                vm.unmetered(|vm| vm.unwind_scope(Vm::collect_without_finalizers))
                    .and_then(|()| vm.unmetered(attempt))
            }
            other => other,
        };
        let compiled = compiled.map_err(|e| to_error(Some(vm), e))?;
        compiled
            .map(|slot| vm.to_value(slot))
            .map_err(|(line, message)| Error::Syntax {
                chunk: chunk.to_owned(),
                line,
                message,
            })
    }

    fn run_with_budget<T>(
        &mut self,
        budget: u64,
        limit: Limit,
        charge_tick: bool,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> (Result<T, Error>, u64) {
        if let Err(error) = self.ensure_active() {
            return (Err(error), 0);
        }
        if self.vm.host_depth > 0 {
            return (
                Err(Error::Runtime {
                    message:
                        "cannot start a new top-level fuel budget inside an active host callback"
                            .to_owned(),
                    traceback: Vec::new(),
                }),
                0,
            );
        }
        let vm = &mut self.vm;
        vm.heap.fuel.left = budget;
        vm.heap.fuel.limit = limit;
        let slot = vm.stack.len();
        let mut scope = CallScope {
            vm,
            slot,
            budget,
            charge_tick,
            completed: false,
        };
        let vm = &mut *scope.vm;
        let result = f(vm);
        let result = if vm.retired {
            Err(Error::Runtime {
                message: luagee_core::RETIRED_MESSAGE.to_owned(),
                traceback: Vec::new(),
            })
        } else {
            result.map_err(|error| {
                let error = match error {
                    LuaError::Runtime(thrown) => match vm.validate(thrown.value) {
                        Ok(()) => LuaError::Runtime(thrown),
                        Err(stale) => stale,
                    },
                    other => other,
                };
                let error = vm.locate(error, None);
                // Exporting a script's error can copy a string or convert a number before returning to the host.
                if let LuaError::Runtime(thrown) = &error {
                    let (price, bytes) = match thrown.value {
                        Value::String(message) => {
                            let length = vm.heap.string(message.to_local()).len();
                            (length as u64 / 16, length)
                        }
                        Value::Number(n) => (crate::number::default_format_fuel(n), 0),
                        _ => (0, 0),
                    };
                    if let Err(limit) = vm.charge_fuel(price) {
                        return to_error(Some(vm), limit);
                    }
                    crate::work::visit(crate::work::Work::Bytes, bytes);
                }
                to_error(Some(vm), error)
            })
        };
        let spent = budget.saturating_sub(vm.heap.fuel.left);
        scope.completed = true;
        (result, spent)
    }

    /// Calls a function with arguments under an explicit fuel budget and limit, returning its results and the fuel
    /// spent (including on error). Deducts spent fuel from the tick budget only when `charge_tick` is true.
    pub fn call_with_budget(
        &mut self,
        function: Value,
        args: &[Value],
        budget: u64,
        limit: Limit,
        charge_tick: bool,
    ) -> (Result<Vec<Value>, Error>, u64) {
        self.run_with_budget(budget, limit, charge_tick, |vm| {
            let slot = vm.stack.len();
            let count = vm.invoke_host_args(slot, function, args)?;
            if vm.gc_requested || vm.heap.total_memory() > vm.heap.cap {
                vm.tidy_between_calls()?;
            }
            let owner = vm.owner;
            Ok(vm.stack[slot..slot + count]
                .iter()
                .map(|&v| vm.heap.to_value(v, owner))
                .collect())
        })
    }

    /// Calls a function with arguments under the call's and the tick's fuel; its results.
    pub fn call(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, Error> {
        if self.vm.host_depth > 0 {
            self.ensure_active()?;
            let vm = &mut self.vm;
            return vm
                .reentrant_op(|vm| {
                    let slot = vm.stack.len();
                    let count = vm.invoke_host_args(slot, function, args)?;
                    if vm.yielding {
                        vm.yielding = false;
                        return Err(vm.error(crate::vm::YIELD_BOUNDARY_ERROR));
                    }
                    if vm.gc_requested || vm.heap.total_memory() > vm.heap.cap {
                        vm.tidy_between_calls()?;
                    }
                    vm.charge_fuel(1 + count as u64 / 8)?;
                    let owner = vm.owner;
                    Ok(vm.stack[slot..slot + count]
                        .iter()
                        .map(|&v| vm.heap.to_value(v, owner))
                        .collect())
                })
                .map_err(|e| to_error(Some(vm), e));
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.call_with_budget(function, args, budget, limit, true).0
    }

    /// Reads `object[key]` honoring `__index` metamethods under the active call and tick fuel budgets.
    pub fn index(&mut self, object: Value, key: Value) -> Result<Value, Error> {
        if self.vm.host_depth > 0 {
            self.ensure_active()?;
            let vm = &mut self.vm;
            return vm
                .reentrant_op(|vm| vm.get_table(object, key))
                .map_err(|e| to_error(Some(vm), e));
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.run_with_budget(budget, limit, true, |vm| vm.get_table(object, key))
            .0
    }

    /// Writes `object[key] = value` honoring `__newindex` metamethods under the active call and tick fuel budgets.
    pub fn set_index(&mut self, object: Value, key: Value, value: Value) -> Result<(), Error> {
        if self.vm.host_depth > 0 {
            self.ensure_active()?;
            let vm = &mut self.vm;
            return vm
                .reentrant_op(|vm| vm.set_table(object, key, value))
                .map_err(|e| to_error(Some(vm), e));
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.run_with_budget(budget, limit, true, |vm| vm.set_table(object, key, value))
            .0
    }

    /// Evaluates `#value` under the active call and tick fuel budgets. Following Lua 5.1, strings and tables always
    /// use their raw length, while userdata honors `__len` metamethods.
    pub fn len(&mut self, value: Value) -> Result<Value, Error> {
        if self.vm.host_depth > 0 {
            self.ensure_active()?;
            let vm = &mut self.vm;
            return vm
                .reentrant_op(|vm| vm.len(value))
                .map_err(|e| to_error(Some(vm), e));
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.run_with_budget(budget, limit, true, |vm| vm.len(value))
            .0
    }

    /// Writes `table[key] = value` without metamethods or script fuel accounting (for trusted host root maintenance).
    pub fn raw_set_unmetered(
        &mut self,
        table: TableId,
        key: Value,
        value: Value,
    ) -> Result<(), Error> {
        self.host_op(|vm| vm.raw_set(table, key, value))
    }

    /// Reads `table[key]` without metamethods or script fuel accounting (for trusted host root maintenance).
    pub fn raw_get_unmetered(&mut self, table: TableId, key: Value) -> Result<Value, Error> {
        self.host_op(|vm| vm.raw_get(table, key))
    }

    /// Creates an empty table (outside script fuel during top-level setup; metered inside callbacks).
    pub fn new_table(&mut self) -> Result<TableId, Error> {
        self.new_table_with_capacity(0, 0)
    }

    /// Creates a pre-sized empty table (outside script fuel during top-level setup; metered inside callbacks).
    pub fn new_table_with_capacity(&mut self, array: usize, hash: usize) -> Result<TableId, Error> {
        self.setup_or_metered(|vm| vm.new_table_with_capacity(array, hash))
    }

    /// Sets or clears a table's metatable (outside script fuel at top level; metered inside callbacks).
    pub fn set_metatable(
        &mut self,
        table: TableId,
        metatable: Option<TableId>,
    ) -> Result<(), Error> {
        self.setup_or_metered(|vm| vm.set_metatable(table, metatable))
    }

    /// Clears all keys in `table` (outside script fuel at top level; metered inside callbacks).
    pub fn clear_table(&mut self, table: TableId) -> Result<(), Error> {
        self.setup_or_metered(|vm| vm.clear_table(table))
    }

    /// Creates a coroutine thread (outside script fuel at top level; metered inside callbacks).
    pub fn create_thread(&mut self, function: Value) -> Result<ThreadId, Error> {
        self.setup_or_metered(|vm| vm.create_thread(function))
    }

    /// Creates a typed userdata with explicit retained-byte accounting (unmetered at top level; metered in callbacks).
    pub fn userdata_typed<T: Send + 'static>(
        &mut self,
        data: T,
        metatable: Option<TableId>,
        retained_bytes: usize,
    ) -> Result<Value, Error> {
        self.setup_or_metered(|vm| vm.userdata(data, metatable, retained_bytes))
    }

    /// Runs a host operation on the [`Vm`] under an explicit fuel budget and limit, returning its result and the fuel
    /// spent (including on error), and deducting the spent fuel from the tick budget.
    pub fn with_budget<T>(
        &mut self,
        budget: u64,
        limit: Limit,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> (Result<T, Error>, u64) {
        self.run_with_budget(budget, limit, true, f)
    }

    /// Runs a host operation on the [`Vm`] under the current call and tick fuel budgets, deducting spent fuel.
    pub fn with_call_budget<T>(
        &mut self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> (Result<T, Error>, u64) {
        if self.vm.host_depth > 0 {
            if let Err(error) = self.ensure_active() {
                return (Err(error), 0);
            }
            let vm = &mut self.vm;
            let before = vm.heap.fuel.left;
            let result = vm.reentrant_op(f).map_err(|e| to_error(Some(vm), e));
            let spent = before.saturating_sub(vm.heap.fuel.left);
            return (result, spent);
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.run_with_budget(budget, limit, true, f)
    }

    /// Runs a trusted setup operation outside script fuel accounting (memory and string limits still apply).
    pub fn with_host_op<T>(
        &mut self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, Error> {
        self.host_op(f)
    }

    /// Protected call with an optional Lua error handler, returning the raw error value on failure.
    pub fn pcall_with_handler(
        &mut self,
        function: Value,
        args: &[Value],
        handler: Value,
    ) -> (Result<PcallOutcome, Error>, u64) {
        if self.vm.host_depth > 0 {
            if let Err(error) = self.ensure_active() {
                return (Err(error), 0);
            }
            let vm = &mut self.vm;
            let before = vm.heap.fuel.left;
            let result = vm
                .pcall_with_handler(function, args, handler)
                .map_err(|e| to_error(Some(vm), e));
            let spent = before.saturating_sub(vm.heap.fuel.left);
            return (result, spent);
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.run_with_budget(budget, limit, true, |vm| {
            vm.pcall_with_handler(function, args, handler)
        })
    }

    /// Resumes coroutine `thread` under the active call and tick fuel budgets.
    pub fn resume_thread(
        &mut self,
        thread: ThreadId,
        func: Option<Value>,
        args: &[Value],
    ) -> (Result<ResumeOutcome, Error>, u64) {
        if self.vm.host_depth > 0 {
            if let Err(error) = self.ensure_active() {
                return (Err(error), 0);
            }
            let vm = &mut self.vm;
            let before = vm.heap.fuel.left;
            let result = vm
                .reentrant_op(|vm| vm.resume_thread(thread, func, args))
                .map_err(|e| to_error(Some(vm), e));
            let spent = before.saturating_sub(vm.heap.fuel.left);
            return (result, spent);
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.run_with_budget(budget, limit, true, |vm| {
            vm.resume_thread(thread, func, args)
        })
    }

    /// Loads and runs a chunk.
    pub fn exec(&mut self, chunk: &str, source: &[u8]) -> Result<Vec<Value>, Error> {
        let function = self.load(chunk, source)?;
        self.call(function, &[])
    }

    /// Keeps a value alive across calls until [`unpin`](Self::unpin).
    pub fn pin(&mut self, value: Value) -> Result<(), Error> {
        // Setup, like `load`, is outside script execution; a result can be rooted after the call spent its fuel.
        self.setup_or_metered(|vm| vm.pin(value))
    }

    /// Releases one matching pin; false if it was not pinned. Root storage and scans are bounded.
    pub fn unpin(&mut self, value: Value) -> Result<bool, Error> {
        self.setup_or_metered(|vm| vm.unpin(value))
    }

    /// A string value created outside script fuel during setup, or under the active budget inside a callback.
    pub fn string(&mut self, bytes: &[u8]) -> Result<Value, Error> {
        self.setup_or_metered(|vm| vm.new_string(bytes))
    }

    /// A string value's bytes.
    #[must_use]
    pub fn bytes(&self, value: Value) -> Option<&[u8]> {
        self.vm.bytes(value)
    }

    /// The globals table.
    #[must_use]
    pub fn globals(&self) -> TableId {
        self.vm.to_table_id(self.vm.globals)
    }

    /// `globals[name]`, without metamethods.
    pub fn global(&mut self, name: &str) -> Result<Value, Error> {
        self.setup_or_metered(|vm| vm.raw_get_field(vm.globals(), name.as_bytes()))
    }

    /// `globals[name] = value`, without metamethods.
    pub fn set_global(&mut self, name: &str, value: Value) -> Result<(), Error> {
        self.setup_or_metered(|vm| vm.raw_set_field(vm.globals(), name.as_bytes(), value))
    }

    /// Sets a Lua function's environment table behind the collector's write barrier.
    /// Rejects stale/foreign handles, non-function values, and native functions.
    pub fn set_env(&mut self, function: Value, env: TableId) -> Result<(), Error> {
        self.setup_or_metered(|vm| {
            vm.charge_fuel(1)?;
            vm.validate(function)?;
            vm.validate(Value::Table(env))?;
            let Value::Function(id) = function else {
                return Err(vm.error("Lua function expected"));
            };
            if !vm.set_function_env(id.to_local(), env.to_local()) {
                return Err(vm.error("cannot change environment of native function"));
            }
            Ok(())
        })
    }

    /// A Lua function's environment table, or `None` for native functions, non-function values,
    /// stale/foreign handles, or a retired interpreter.
    #[must_use]
    pub fn env(&self, function: Value) -> Option<TableId> {
        if self.vm.retired {
            return None;
        }
        match function {
            Value::Function(id) => {
                match self.vm.heap.functions.try_get(id.0, self.vm.heap.phase)? {
                    Function::Lua { env, .. } => Some(self.vm.to_table_id(*env)),
                    Function::Native { .. } => None,
                }
            }
            _ => None,
        }
    }

    /// A function value calling the host.
    pub fn function(&mut self, name: &'static str, f: HostFunction) -> Result<Value, Error> {
        self.setup_or_metered(|vm| vm.new_function(name, f))
    }

    /// A userdata value carrying host data, with a metatable (its methods and operators) or none.
    ///
    /// Charges the inline payload size (`size_of_val(data.as_ref())`) against [`Limits::memory`]; use
    /// [`Lua::userdata_typed`] when the payload owns additional heap allocations that must also be accounted for.
    pub fn userdata(
        &mut self,
        data: Box<dyn std::any::Any + Send>,
        metatable: Option<TableId>,
    ) -> Result<Value, Error> {
        self.setup_or_metered(|vm| {
            vm.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
            let meta_local = vm.validate_opt_table(metatable)?;
            let id = vm.heap.new_userdata(data, meta_local)?;
            Ok(vm.to_value(SlotVal::userdata(id)))
        })
    }

    /// The host data of a userdata value, if it is one of type `T`.
    #[must_use]
    pub fn userdata_ref<T: 'static>(&self, value: Value) -> Option<&T> {
        self.vm.userdata_ref(value)
    }

    /// Mutably borrows typed host data; wrong types and collected handles return None.
    /// Mutation must stay within the object's declared retained allocation, as for [`Vm::userdata_mut`].
    #[must_use]
    pub fn userdata_mut<T: 'static>(&mut self, value: Value) -> Option<&mut T> {
        self.vm.userdata_mut(value)
    }

    /// Total tracked bytes currently held by the interpreter (live/unswept objects, stacks, intern table,
    /// auxiliary buffers, plus retained empty arena slots and page directories). Empty arena pages are
    /// reclaimed back to the allocator on collection; partially occupied pages remain counted here so hosts
    /// budgeting multiple interpreters see retained storage honestly.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.vm.heap.total_memory()
    }

    /// Runs a whole collection now, outside any call's fuel for mark/sweep at top level (or under the active budget
    /// inside a callback), and sets the threshold of the next one from what is alive. Any pending userdata `__gc`
    /// finalizers run deterministically in reverse creation order under the active call and tick fuel budgets.
    /// A host that builds a large heap with host calls (they run no instruction, so the collector gets no point to
    /// start at) calls it once after its setup: otherwise the first metered call starts the collection and pays for
    /// tracing the whole heap.
    pub fn collect(&mut self) -> Result<(), Error> {
        if self.vm.host_depth > 0 {
            self.ensure_active()?;
            let vm = &mut self.vm;
            return vm
                .reentrant_op(Vm::gc_collect)
                .map_err(|e| to_error(Some(vm), e));
        }
        self.host_op(Vm::gc_collect_without_finalizers)?;
        if !self.vm.heap.finalizers.is_empty() {
            let (budget, limit) = self.prepare_call_fuel();
            self.run_with_budget(budget, limit, true, Vm::run_pending_finalizers)
                .0?;
        }
        Ok(())
    }

    /// Runs any currently queued userdata `__gc` finalizers in reverse creation order under the active call and
    /// tick fuel budgets.
    pub fn run_finalizers(&mut self) -> Result<(), Error> {
        if self.vm.host_depth > 0 {
            self.ensure_active()?;
            let vm = &mut self.vm;
            return vm
                .reentrant_op(Vm::run_pending_finalizers)
                .map_err(|e| to_error(Some(vm), e));
        }
        if self.vm.heap.finalizers.is_empty() {
            return self.ensure_active();
        }
        let (budget, limit) = self.prepare_call_fuel();
        self.run_with_budget(budget, limit, true, Vm::run_pending_finalizers)
            .0
    }

    /// Explicitly runs `__gc` finalizers for all remaining unfinalized userdata (and any pending finalizers)
    /// in strict reverse creation order, matching Lua 5.1 `lua_close` semantics under bounded fuel
    /// (`Limits::fuel_per_call`). Runtime errors inside individual finalizers are caught and ignored so all
    /// remaining finalizers still execute; hitting a hard limit (`FuelPerCall` or `Memory`) stops teardown cleanly.
    ///
    /// Dropping [`Lua`] without calling `close` still drops every userdata's Rust payload (`Box<dyn Any>`) safely
    /// without invoking Lua/host `__gc` callbacks during `Drop`.
    pub fn close(&mut self) -> Result<(), Error> {
        self.ensure_active()?;
        if self.vm.host_depth > 0 {
            return Err(Error::Runtime {
                message: "cannot close interpreter inside an active host callback".to_owned(),
                traceback: Vec::new(),
            });
        }
        // Abort marking without separating dead-only finalizers (preserving strict reverse creation order),
        // or finish any active sweep so no arena holds condemned objects before close finalizers run.
        match self.vm.heap.phase {
            crate::heap::Phase::Idle => {}
            crate::heap::Phase::Marking => self.vm.abort_marking_for_close(),
            crate::heap::Phase::Sweeping => {
                match self.host_op(|vm| vm.unwind_scope(Vm::gc_complete)) {
                    Ok(()) | Err(Error::Limit(Limit::Memory)) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        let budget = self.vm.limits.fuel_per_call;
        self.run_with_budget(budget, Limit::FuelPerCall, false, Vm::close_finalizers)
            .0
    }

    /// A test mode of the collector: collect far more often than needed, so that a value the collector fails to see
    /// shows up at once. For tests and fuzzing; it makes everything much slower.
    #[doc(hidden)]
    pub fn set_gc_stress(&mut self, stress: crate::vm::GcStress) {
        self.vm.gc_stress = stress;
        self.vm.gc_threshold = self.vm.next_runway(self.vm.heap.memory);
    }

    fn ensure_active(&self) -> Result<(), Error> {
        if self.vm.retired {
            Err(Error::Runtime {
                message: luagee_core::RETIRED_MESSAGE.to_owned(),
                traceback: Vec::new(),
            })
        } else {
            Ok(())
        }
    }

    /// A trusted top-level setup borrow with fresh per-call fuel, independent of the last script call.
    /// Setup never spends tick fuel and cannot execute Lua through `Vm::call`; use `Lua::call` for execution.
    /// Callbacks receive their active VM directly and share the executing call's budget.
    pub fn vm(&mut self) -> &mut Vm {
        if self.vm.host_depth == 0 {
            self.vm.heap.fuel.left = if self.vm.retired {
                0
            } else {
                self.vm.limits.fuel_per_call
            };
            self.vm.heap.fuel.limit = Limit::FuelPerCall;
        }
        &mut self.vm
    }
}

/// The host's view of an error: the message as text.
fn to_error(vm: Option<&Vm>, error: LuaError) -> Error {
    if vm.is_some_and(|vm| vm.retired) {
        return Error::Runtime {
            message: luagee_core::RETIRED_MESSAGE.to_owned(),
            traceback: Vec::new(),
        };
    }
    match error {
        LuaError::Limit(limit) => Error::Limit(limit),
        LuaError::Runtime(thrown) => {
            let Thrown {
                value, traceback, ..
            } = *thrown;
            let message = match (vm, value) {
                (Some(vm), Value::String(s)) => text(vm, s.to_local()),
                (Some(_), Value::Number(n)) => crate::number::format(n),
                (_, Value::Nil) => "nil".to_owned(),
                (_, other) => format!("(error object is a {} value)", other.type_name()),
            };
            Error::Runtime {
                message,
                traceback: traceback.lines(),
            }
        }
    }
}

fn text(vm: &Vm, s: LocalHandle) -> String {
    String::from_utf8_lossy(vm.heap.string(s)).into_owned()
}
