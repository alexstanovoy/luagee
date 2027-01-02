//! Operations for embedding callbacks. Allocation never runs script code or collects; reentry through `call` can.

use std::sync::Arc;

use crate::heap::{Function, LuaUpvalues, NativeFn, Phase};
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{DebugInfo, PcallOutcome, ResumeOutcome, ThreadStatus, ThreadStatusKind};
use crate::{
    Args, FuncId, HostFunction, Keys, Limit, Limits, LuaError, RootId, TableId, ThreadId, Value, Vm,
};

impl Args {
    /// The number of arguments, including explicit nils. Argument indexes start at zero.
    #[must_use]
    pub fn len(self) -> usize {
        self.count
    }

    /// Whether the callback was called without arguments.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.count == 0
    }
}

impl Vm {
    /// Whether a host callback is currently executing on this VM.
    #[must_use]
    pub fn in_callback(&self) -> bool {
        self.host_depth > 0
    }

    /// The bytes of a string value, or None for a collected handle. Values belong to this interpreter.
    #[must_use]
    pub fn bytes(&self, value: Value) -> Option<&[u8]> {
        if self.retired {
            return None;
        }
        match value {
            Value::String(string) => self
                .heap
                .strings
                .try_get(string.0, self.heap.phase)
                .map(|string| string.bytes.as_ref()),
            _ => None,
        }
    }

    /// The shared immutable byte storage of a string value, or None for a non-string or collected handle.
    #[must_use]
    pub fn string_bytes_arc(&self, value: Value) -> Option<Arc<[u8]>> {
        if self.retired {
            return None;
        }
        match value {
            Value::String(string) => self
                .heap
                .strings
                .try_get(string.0, self.heap.phase)
                .map(|string| string.bytes.clone()),
            _ => None,
        }
    }

    /// An empty table. Pin it before calling back into Lua if Lua cannot otherwise reach it.
    pub fn new_table(&mut self) -> Result<TableId, LuaError> {
        self.new_table_with_capacity(0, 0)
    }

    /// Removes every key from `table`, keeping its storage, under the active fuel budget.
    pub fn clear_table(&mut self, table: TableId) -> Result<(), LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        let local = table.to_local();
        let slots = self.heap.table(local).slots();
        self.charge_fuel(slots as u64 / crate::vm::VALUES_PER_FUEL as u64)?;
        self.heap.tables.get_mut(local).clear();
        self.heap.weak_modes_dirty |= self.heap.phase == Phase::Marking;
        Ok(())
    }

    /// A host function value created under the active fuel and memory limits.
    pub fn new_function(&mut self, name: &'static str, f: HostFunction) -> Result<Value, LuaError> {
        self.function_with_upvalues(name, f, &[])
    }

    /// A table lookup without metamethods. Collected handles raise Lua errors; handles belong to this interpreter.
    pub fn raw_get(&mut self, table: TableId, key: Value) -> Result<Value, LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        self.validate(key)?;
        let slot = self
            .heap
            .raw_get(table.to_local(), SlotVal::from_validated(key));
        Ok(self.to_value(slot))
    }

    /// A table write without metamethods, behind the collector's barrier. Nil and NaN keys raise Lua errors.
    /// Pays for lookup, copying, migration and rebuilding, including compaction without capacity growth.
    pub fn raw_set(&mut self, table: TableId, key: Value, value: Value) -> Result<(), LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        self.validate(key)?;
        self.validate(value)?;
        self.raw_set_checked(
            table.to_local(),
            SlotVal::from_validated(key),
            SlotVal::from_validated(value),
        )?;
        Ok(())
    }

    /// The next key-value pair in `table` after `key` (`Value::Nil` for the first), without metamethods.
    /// Pays 1 fuel for the step plus 1 fuel per skipped empty slot before scanning past the remaining budget.
    pub fn raw_next(
        &mut self,
        table: TableId,
        key: Value,
    ) -> Result<Option<(Value, Value)>, LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        self.validate(key)?;
        Ok(self
            .table_next(table.to_local(), SlotVal::from_validated(key), true)?
            .map(|(k, v)| (self.to_value(k), self.to_value(v))))
    }

    /// A string-keyed table lookup without metamethods, equivalent in fuel and behavior to
    /// [`new_string`](Self::new_string) followed by [`raw_get`](Self::raw_get).
    pub fn raw_get_field(&mut self, table: TableId, key: &[u8]) -> Result<Value, LuaError> {
        let key = self.new_string_slot(key)?;
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        let slot = self.heap.raw_get(table.to_local(), key);
        Ok(self.to_value(slot))
    }

    /// A string-keyed table write without metamethods, behind the collector's barrier, equivalent in fuel and
    /// behavior to [`new_string`](Self::new_string) followed by [`raw_set`](Self::raw_set).
    pub fn raw_set_field(
        &mut self,
        table: TableId,
        key: &[u8],
        value: Value,
    ) -> Result<(), LuaError> {
        let key = self.new_string_slot(key)?;
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        self.validate(value)?;
        self.raw_set_checked(table.to_local(), key, SlotVal::from_validated(value))?;
        Ok(())
    }

    /// Creates a fresh Lua function sharing the compiled prototype of an upvalue-free Lua function `func`,
    /// bound to the interpreter's current globals table as its environment.
    /// Rejects stale/foreign handles, non-Lua functions, and closures with captured upvalues.
    pub fn instantiate_chunk(&mut self, func: Value) -> Result<Value, LuaError> {
        self.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
        self.validate(func)?;
        let Value::Function(id) = func else {
            return Err(self.error("Lua chunk function expected"));
        };
        let func_local = id.to_local();
        let proto = match self.heap.functions.get(func_local) {
            Function::Lua {
                proto, upvalues, ..
            } if upvalues.is_empty() => proto.clone(),
            Function::Lua { .. } => {
                return Err(self.error("cannot instantiate closure with upvalues"));
            }
            Function::Native { .. } => {
                return Err(self.error("cannot instantiate native function"));
            }
        };
        let env = self.thread_env(self.current);
        let new_id = self.heap.new_lua_function(0, |_| Function::Lua {
            proto,
            upvalues: LuaUpvalues::Empty,
            env,
        })?;
        // Ensure the source chunk's prototype constants stay traced if the template becomes unreachable mid-marking.
        self.heap.barrier(SlotVal::function(func_local));
        Ok(self.to_value(SlotVal::function(new_id)))
    }

    /// Sets a table's metatable behind the collector's barrier. The host can replace a protected metatable.
    /// Use a non-nil `__metatable` field to hide a private metatable from scripts.
    pub fn set_metatable(
        &mut self,
        table: TableId,
        metatable: Option<TableId>,
    ) -> Result<(), LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        let meta_local = self.validate_opt_table(metatable)?;
        self.heap.set_metatable(table.to_local(), meta_local);
        Ok(())
    }

    /// An opaque, typed host object. Its inline size and `retained_bytes` count against memory, including after GC.
    /// `retained_bytes` must cover allocations owned by `data` beyond its inline size (for example a Vec's capacity).
    /// Host code must bound such allocations before constructing `data`; callbacks are trusted Rust code.
    /// A payload's embedded Lua handles are not traced: pin them separately, as for handles captured by callbacks.
    pub fn userdata<T: Send + 'static>(
        &mut self,
        data: T,
        metatable: Option<TableId>,
        retained_bytes: usize,
    ) -> Result<Value, LuaError> {
        self.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
        let meta_local = self.validate_opt_table(metatable)?;
        let bytes = std::mem::size_of::<T>()
            .checked_add(retained_bytes)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        let id = self
            .heap
            .new_userdata_charged(Box::new(data), meta_local, bytes)?;
        Ok(self.to_value(SlotVal::userdata(id)))
    }

    /// Reads an opaque object by its Rust type, independent of any script-visible metatable.
    /// A table with a copied metatable cannot impersonate an object. Collected handles return None.
    #[must_use]
    pub fn userdata_ref<T: 'static>(&self, value: Value) -> Option<&T> {
        if self.retired {
            return None;
        }
        match value {
            Value::Userdata(id) => self
                .heap
                .userdata
                .try_get(id.0, self.heap.phase)?
                .data
                .downcast_ref(),
            _ => None,
        }
    }

    /// Mutably borrows typed host data; wrong types and collected handles return None.
    /// The borrow prevents reentry through this VM until it ends. Mutation must stay within the payload's
    /// declared retained allocation; handles stored in the payload still need independent roots.
    #[must_use]
    pub fn userdata_mut<T: 'static>(&mut self, value: Value) -> Option<&mut T> {
        if self.retired {
            return None;
        }
        match value {
            Value::Userdata(id) => self
                .heap
                .userdata
                .try_get_mut(id.0, self.heap.phase)?
                .data
                .downcast_mut(),
            _ => None,
        }
    }

    /// Keeps a live value reachable until one matching `unpin`. Duplicate pins are independent.
    /// Pin callback captures, temporary values and nested results before reentering Lua. Storage is memory charged.
    pub fn pin(&mut self, value: Value) -> Result<(), LuaError> {
        self.charge_fuel(1)?;
        self.validate(value)?;
        crate::vm::push_root_vec(
            &mut self.heap,
            &mut self.pinned,
            SlotVal::from_validated(value),
            true,
        )?;
        Ok(())
    }

    /// Releases one matching root; false if absent. The scan pays fuel, but cleanup still happens if fuel ran out.
    pub fn unpin(&mut self, value: Value) -> Result<bool, LuaError> {
        let charged = self.charge_fuel(1 + self.pinned.len() as u64 / 8);
        let owner = self.owner;
        let found = self.pinned.iter().rposition(|&v| {
            let v = self.heap.to_value(v, owner);
            v == value
                || matches!((v, value), (Value::Number(a), Value::Number(b)) if a.is_nan() && b.is_nan())
        });
        if let Some(index) = found {
            self.pinned.swap_remove(index);
        }
        charged.map(|()| found.is_some())
    }

    /// Calls Lua from a callback under its current fuel, tick and native recursion bounds; no budget is refilled.
    /// Failed calls restore the caller's stack and frames, so a callback may handle a runtime error and continue.
    /// Only callable inside a host callback; top-level callers use [`Lua::call`](crate::Lua::call) for tick accounting.
    /// Propagate [`LuaError::Limit`] unchanged. Results and runtime error values stay rooted until this callback ends.
    /// Pin any value retained beyond the callback. Expired [`Args`] cannot read another callback's frame.
    pub fn call(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, LuaError> {
        self.with_metered_lua_fuel(|vm| {
            vm.charge_fuel(0)?;
            if vm.host_depth == 0 {
                return Err(vm.error(
                    "Vm::call requires an active host callback; use Lua::call at top level",
                ));
            }
            vm.unwind_scope(|vm| vm.call_callback(function, args))
        })
    }

    pub(crate) fn reentrant_op<T>(
        &mut self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        self.unwind_scope(|vm| {
            let slot = vm.stack.len();
            let depth = vm.frames.len();
            let cont_depth = vm.conts.len();
            let top = vm.top;
            let call_site = vm.call_site;
            let handling = vm.handling.take();
            let result = f(vm);
            vm.handling = handling;
            let result = result.map_err(|error| vm.locate(error, None));
            vm.yielding = false;
            vm.call_site = call_site;
            vm.frames.truncate(depth);
            if result.is_err() {
                vm.unwind_conts_on_error(cont_depth);
            } else {
                vm.truncate_conts(cont_depth);
            }
            vm.top = top;
            vm.stack.truncate(slot);
            result
        })
    }

    pub(crate) fn invoke_host_args(
        &mut self,
        slot: usize,
        function: Value,
        args: &[Value],
    ) -> Result<usize, LuaError> {
        #[cfg(feature = "profile")]
        let profile_target = if self.unmetered_depth == 0
            && self.host_depth == 0
            && self.frames.is_empty()
            && self.conts.is_empty()
        {
            let before_fuel = self.heap.fuel.left;
            let before_attr = self.fuel_profile.attributed;
            let id = self.lua_value_profile_id(function);
            Some((id, before_fuel, before_attr))
        } else {
            None
        };
        let result = self.invoke_host_args_inner(slot, function, args);
        #[cfg(feature = "profile")]
        if let Some((id, before_fuel, before_attr)) = profile_target {
            self.record_unattributed_id(id, before_fuel, before_attr);
        }
        result
    }

    #[inline(always)]
    fn invoke_host_args_inner(
        &mut self,
        slot: usize,
        function: Value,
        args: &[Value],
    ) -> Result<usize, LuaError> {
        self.charge_fuel(1 + args.len() as u64 / crate::vm::VALUES_PER_FUEL as u64)?;
        self.validate(function)?;
        for &value in args {
            self.validate(value)?;
        }
        let needed = self.stack.len() + 1 + args.len();
        if needed > self.stack.capacity() {
            self.push_host_args_slow(function, args)?;
        } else {
            self.stack.push(SlotVal::from_validated(function));
            for &value in args {
                self.stack.push(SlotVal::from_validated(value));
            }
        }
        self.call_value(slot, args.len())
    }

    #[cold]
    #[inline(never)]
    fn push_host_args_slow(&mut self, function: Value, args: &[Value]) -> Result<(), LuaError> {
        let mut slots = Vec::with_capacity(1 + args.len());
        slots.push(SlotVal::from_validated(function));
        for &value in args {
            slots.push(SlotVal::from_validated(value));
        }
        self.push_slot_vec(slots)
    }

    pub(crate) fn validate_opt_table(
        &mut self,
        table: Option<TableId>,
    ) -> Result<Option<LocalHandle>, LuaError> {
        match table {
            Some(table) => {
                self.validate(Value::Table(table))?;
                Ok(Some(table.to_local()))
            }
            None => Ok(None),
        }
    }

    fn call_callback(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, LuaError> {
        let slot = self.stack.len();
        let depth = self.frames.len();
        let cont_depth = self.conts.len();
        let top = self.top;
        // The host may catch an error, and sees its text, as a protected call does.
        let handling = self.handling.take();
        let result = (|| {
            let count = self.invoke_host_args(slot, function, args)?;
            if self.yielding {
                self.yielding = false;
                return Err(self.error(crate::vm::YIELD_BOUNDARY_ERROR));
            }
            self.charge_fuel(1 + count as u64 / 8)?;
            let owner = self.owner;
            Ok(self.stack[slot..slot + count]
                .iter()
                .map(|&v| self.heap.to_value(v, owner))
                .collect())
        })();
        self.handling = handling;
        let result = result.map_err(|error| self.locate(error, None));
        self.yielding = false;
        self.frames.truncate(depth);
        if result.is_err() {
            self.unwind_conts_on_error(cont_depth);
        } else {
            self.truncate_conts(cont_depth);
        }
        self.top = top;
        if result.is_err() {
            self.stack.truncate(slot);
        }
        if let Err(LuaError::Runtime(thrown)) = &result {
            self.push(SlotVal::from_validated(thrown.value))?;
        }
        // Successful results stay on the stack as temporary roots until call_native returns.
        result
    }

    pub(crate) fn args_are_live(&self, args: Args) -> bool {
        args.owner == self.owner
            && args.serial != 0
            && args.serial == self.active_serial
            && args
                .base
                .checked_add(args.count)
                .is_some_and(|end| end <= self.stack.len())
    }

    pub(crate) fn check_args(&mut self, args: Args) -> Result<(), LuaError> {
        if self.args_are_live(args) {
            Ok(())
        } else {
            Err(self.error("expired callback arguments"))
        }
    }

    /// Rejects collected, condemned (unmarked during sweeping), or reused handles before they enter a script's stack or heap.
    pub(crate) fn validate(&mut self, value: Value) -> Result<(), LuaError> {
        let phase = self.heap.phase;
        let live = match value {
            Value::Nil | Value::Boolean(_) | Value::Number(_) => true,
            Value::String(id) => self.heap.strings.try_get(id.0, phase).is_some(),
            Value::Table(id) => self.heap.tables.try_get(id.0, phase).is_some(),
            Value::Function(id) => self.heap.functions.try_get(id.0, phase).is_some(),
            Value::Userdata(id) => self.heap.userdata.try_get(id.0, phase).is_some(),
            Value::Thread(id) => self.heap.threads.try_get(id.0, phase).is_some(),
        };
        if live {
            Ok(())
        } else {
            Err(self.error("stale interpreter handle"))
        }
    }

    // --- extended host embedding API (used by C-API and advanced embedders) ----------------------------------

    /// Current interpreter limits.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Updates interpreter limits after validation, adjusting memory cap, GC threshold, and tick fuel.
    pub fn set_limits(&mut self, limits: Limits) -> Result<(), LuaError> {
        if let Err(err) = limits.validate() {
            return Err(self.error(format!("invalid limits: {err}")));
        }
        self.limits = limits;
        self.heap.cap = limits.memory;
        self.heap.ceiling_dirty = self.heap.total_memory() > self.heap.ceiling();
        if self.heap.phase == Phase::Idle && !self.gc_requested {
            self.gc_threshold = self.next_runway(self.heap.memory);
        }
        self.tick_fuel = limits.fuel_per_tick;
        let call_cap = limits.fuel_per_call.min(limits.fuel_per_tick);
        if self.host_depth == 0 {
            self.heap.fuel.left = call_cap;
        } else {
            self.heap.fuel.left = self.heap.fuel.left.min(call_cap);
        }
        Ok(())
    }

    /// Replaces the table/string SipHash key and reseeds `math.random` in place.
    pub fn set_keys(&mut self, keys: Keys) {
        self.random.seed(keys.random);
        self.heap.rekey(keys.hash);
    }

    /// Total tracked bytes currently held by the interpreter (live/unswept objects plus retained arena storage).
    #[must_use]
    pub fn memory(&self) -> usize {
        self.heap.total_memory()
    }

    /// Fuel remaining in the current call budget.
    #[must_use]
    pub fn fuel_left(&self) -> u64 {
        self.heap.fuel.left
    }

    /// Fuel remaining in the current tick budget.
    #[must_use]
    pub fn tick_fuel_left(&self) -> u64 {
        self.tick_fuel
    }

    /// Cumulative fuel attributed to each executed Lua function on this VM, as
    /// `(source, line, last_line, fuel)`.
    ///
    /// `source` is the chunk's source name with any leading `@` stripped (truncated at a UTF-8
    /// boundary if longer than 1,024 bytes), `line` is the 1-based definition line (`0` for
    /// top-level chunks), and `last_line` is the 1-based closing line (or the chunk's last line).
    /// Entries survive prototype garbage collection, exclude functions with zero attributed fuel,
    /// and are sorted deterministically by `fuel` descending with ties broken by
    /// `(source, line, last_line)` ascending.
    ///
    /// Fuel spent outside any Lua function (for example, host-triggered [`crate::Lua::collect`]
    /// finalizer entry charges or direct host calls to native functions) is excluded from
    /// per-function attribution. Profile metadata is bounded to prevent unbounded memory growth
    /// under dynamic chunk churn; once the metadata cap is reached, newly encountered functions
    /// are omitted without misattributing their fuel to tracked callers.
    #[cfg(feature = "profile")]
    #[must_use]
    pub fn fuel_by_function(&self) -> Vec<(String, u32, u32, u64)> {
        self.fuel_profile.snapshot()
    }

    /// Resets all accumulated per-function fuel counters on this VM to zero.
    ///
    /// Call between top-level host calls; calling during a host callback leaves the enclosing
    /// instruction's in-flight fuel attributed to its caller when that instruction completes.
    #[cfg(feature = "profile")]
    pub fn reset_fuel_profile(&mut self) {
        self.fuel_profile.reset();
    }

    /// Whether the interpreter was retired after an uncaught host panic.
    #[must_use]
    pub fn is_retired(&self) -> bool {
        self.retired
    }

    /// The current globals table.
    #[must_use]
    pub fn globals(&self) -> TableId {
        self.to_table_id(self.globals)
    }

    /// Replaces the globals table behind the GC write barrier.
    pub fn set_globals(&mut self, table: TableId) -> Result<(), LuaError> {
        self.validate(Value::Table(table))?;
        let local = table.to_local();
        self.heap.barrier(SlotVal::table(local));
        self.globals = local;
        Ok(())
    }

    // --- O(1) indexed root slots -----------------------------------------------------------------------------

    /// Keeps a value reachable through an O(1) GC root charged against the memory cap.
    pub fn alloc_root(&mut self, value: Value) -> Result<RootId, LuaError> {
        self.check_active()?;
        self.validate(value)?;
        let local = self
            .root_slots
            .alloc(&mut self.heap, SlotVal::from_validated(value))?;
        Ok(RootId {
            owner: self.owner,
            local,
        })
    }

    /// Overwrites a live root from this interpreter behind the GC write barrier.
    pub fn set_root(&mut self, id: RootId, value: Value) -> Result<(), LuaError> {
        self.check_active()?;
        self.validate(value)?;
        if id.owner != self.owner {
            return Err(self.error("invalid root slot"));
        }
        let Some(entry) = self.root_slots.get_mut(id.local) else {
            return Err(self.error("invalid root slot"));
        };
        let slot = SlotVal::from_validated(value);
        self.heap.barrier(slot);
        *entry = slot;
        Ok(())
    }

    /// Releases a root in O(1). A freed or foreign ID is ignored.
    pub fn free_root(&mut self, id: RootId) {
        if id.owner == self.owner {
            self.root_slots.free(id.local);
        }
    }

    // --- selective standard library openers ------------------------------------------------------------------

    /// Opens base globals (`_G`, `print`, `pcall`, `pairs`, ...) without `package`/`require`.
    pub fn open_base(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_base_only(self).map(|id| self.to_table_id(id))
    }

    /// Opens `package`, `module`, and `require`.
    pub fn open_package(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_package(self).map(|id| self.to_table_id(id))
    }

    /// Opens the `table` standard library.
    pub fn open_table(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_table(self).map(|id| self.to_table_id(id))
    }

    /// Opens the `string` standard library and installs the string metatable.
    pub fn open_string(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_string(self).map(|id| self.to_table_id(id))
    }

    /// Opens the `math` standard library.
    pub fn open_math(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_math(self).map(|id| self.to_table_id(id))
    }

    /// Opens the sandboxed `debug` library (`traceback`, `getinfo`).
    pub fn open_debug(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_debug(self).map(|id| self.to_table_id(id))
    }

    /// Opens the LuaJIT `bit` library.
    pub fn open_bit(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_bit(self).map(|id| self.to_table_id(id))
    }

    /// Opens the `coroutine` standard library.
    pub fn open_coroutine(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_coroutine(self).map(|id| self.to_table_id(id))
    }

    /// Opens the Lua 5.3 `utf8` standard library.
    pub fn open_utf8(&mut self) -> Result<TableId, LuaError> {
        crate::stdlib::open_utf8(self).map(|id| self.to_table_id(id))
    }

    // --- tables, metamethods, comparisons, concatenation -----------------------------------------------------

    /// Creates an empty table pre-sized for `array` sequential entries and `hash` hash entries.
    pub fn new_table_with_capacity(
        &mut self,
        array: usize,
        hash: usize,
    ) -> Result<TableId, LuaError> {
        let id = self.allocate_table(array, hash)?;
        Ok(self.to_table_id(id))
    }

    /// Metamethod-aware `object[key]` (`__index`).
    pub fn get_table(&mut self, object: Value, key: Value) -> Result<Value, LuaError> {
        self.with_metered_lua_fuel(|vm| {
            vm.reentrant_op(|vm| {
                vm.charge_fuel(1)?;
                vm.validate(object)?;
                vm.validate(key)?;
                let slot = vm.index(
                    SlotVal::from_validated(object),
                    SlotVal::from_validated(key),
                )?;
                Ok(vm.to_value(slot))
            })
        })
    }

    /// Metamethod-aware `object[key] = value` (`__newindex`).
    pub fn set_table(&mut self, object: Value, key: Value, value: Value) -> Result<(), LuaError> {
        self.with_metered_lua_fuel(|vm| {
            vm.reentrant_op(|vm| {
                vm.charge_fuel(1)?;
                vm.validate(object)?;
                vm.validate(key)?;
                vm.validate(value)?;
                vm.set_index(
                    SlotVal::from_validated(object),
                    SlotVal::from_validated(key),
                    SlotVal::from_validated(value),
                )?;
                Ok(())
            })
        })
    }

    /// Evaluates `#value`. Following Lua 5.1, strings and tables always use their raw length, while userdata honors
    /// `__len` metamethods.
    pub fn len(&mut self, value: Value) -> Result<Value, LuaError> {
        let length = |vm: &mut Vm| {
            vm.charge_fuel(1)?;
            vm.validate(value)?;
            let slot = vm.length(SlotVal::from_validated(value))?;
            Ok(vm.to_value(slot))
        };
        // In Lua 5.1 strings and tables always use their raw length, including tables with __len.
        match value {
            Value::String(_) | Value::Table(_) => length(self),
            _ => self.with_metered_lua_fuel(|vm| vm.reentrant_op(length)),
        }
    }

    /// Integer-keyed raw table read `table[index]` without metamethods.
    pub fn raw_get_i(&mut self, table: TableId, index: i64) -> Result<Value, LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        let slot = self
            .heap
            .tables
            .get(table.to_local())
            .get_int(index, &self.heap.hasher);
        Ok(self.to_value(slot))
    }

    /// Integer-keyed raw table write `table[index] = value` without metamethods.
    pub fn raw_set_i(&mut self, table: TableId, index: i64, value: Value) -> Result<(), LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        self.validate(value)?;
        self.raw_set_checked(
            table.to_local(),
            SlotVal::number(index as f64),
            SlotVal::from_validated(value),
        )?;
        Ok(())
    }

    /// Raw equality (`rawequal`), without metamethods.
    #[must_use]
    pub fn values_raw_equal(&self, a: Value, b: Value) -> bool {
        a == b
    }

    /// Metamethod-aware equality (`==`, calling `__eq`).
    pub fn values_equal(&mut self, a: Value, b: Value) -> Result<bool, LuaError> {
        self.with_metered_lua_fuel(|vm| {
            vm.reentrant_op(|vm| {
                vm.charge_fuel(1)?;
                vm.validate(a)?;
                vm.validate(b)?;
                vm.equal(SlotVal::from_validated(a), SlotVal::from_validated(b))
            })
        })
    }

    /// Metamethod-aware less-than (`<`, calling `__lt`).
    pub fn values_less_than(&mut self, a: Value, b: Value) -> Result<bool, LuaError> {
        self.with_metered_lua_fuel(|vm| {
            vm.reentrant_op(|vm| {
                vm.charge_fuel(1)?;
                vm.validate(a)?;
                vm.validate(b)?;
                vm.less_than(SlotVal::from_validated(a), SlotVal::from_validated(b))
            })
        })
    }

    /// Metamethod-aware concatenation (`..`, right-to-left) of `values`.
    pub fn concat_values(&mut self, values: &[Value]) -> Result<Value, LuaError> {
        if values.is_empty() {
            return self.new_string(b"");
        }
        if values.len() == 1 {
            self.validate(values[0])?;
            return Ok(values[0]);
        }
        self.with_metered_lua_fuel(|vm| {
            vm.reentrant_op(|vm| {
                for &v in values {
                    vm.validate(v)?;
                }
                let first = vm.stack.len();
                for &v in values {
                    vm.push(SlotVal::from_validated(v))?;
                }
                let last = vm.stack.len() - 1;
                let mut culprit = None;
                let slot = vm.concat(first, last, &mut culprit)?;
                Ok(vm.to_value(slot))
            })
        })
    }

    /// The raw border length (`#t`) of a live table, or `None` if stale/collected.
    #[must_use]
    pub fn table_len(&self, table: TableId) -> Option<usize> {
        if self.retired {
            return None;
        }
        self.heap
            .tables
            .try_get(table.0, self.heap.phase)
            .map(crate::table::Table::border)
    }

    /// A deterministic non-zero identity tag for a live GC object (`Table`, `Function`, `Userdata`, `Thread`, `String`).
    #[must_use]
    pub fn value_identity(&self, value: Value) -> Option<u64> {
        if self.retired {
            return None;
        }
        let phase = self.heap.phase;
        let (tag, local) = match value {
            Value::String(id) => (
                1u64,
                self.heap.strings.try_get(id.0, phase).map(|_| id.0.local)?,
            ),
            Value::Table(id) => (
                2u64,
                self.heap.tables.try_get(id.0, phase).map(|_| id.0.local)?,
            ),
            Value::Function(id) => (
                3u64,
                self.heap
                    .functions
                    .try_get(id.0, phase)
                    .map(|_| id.0.local)?,
            ),
            Value::Userdata(id) => (
                4u64,
                self.heap
                    .userdata
                    .try_get(id.0, phase)
                    .map(|_| id.0.local)?,
            ),
            Value::Thread(id) => (
                5u64,
                self.heap.threads.try_get(id.0, phase).map(|_| id.0.local)?,
            ),
            _ => return None,
        };
        // Mix kind tag in high nibble with generation/index in lower bits; always nonzero.
        Some((tag << 60) ^ local)
    }

    // --- metatables & environments ---------------------------------------------------------------------------

    /// Raw metatable of a value (ignoring `__metatable`), or `None`.
    #[must_use]
    pub fn get_metatable(&self, value: Value) -> Option<TableId> {
        if self.retired {
            return None;
        }
        let phase = self.heap.phase;
        let mt = match value {
            Value::Table(id) => self.heap.tables.try_get(id.0, phase)?.metatable?,
            Value::Userdata(id) => self.heap.userdata.try_get(id.0, phase)?.metatable?,
            Value::String(id) => {
                self.heap.strings.try_get(id.0, phase)?;
                self.string_meta?
            }
            _ => return None,
        };
        Some(self.to_table_id(mt))
    }

    /// Sets the raw metatable of a table, userdata, or string behind the GC barrier.
    /// Returns `Ok(true)` if updated, or `Ok(false)` for value types that do not carry a metatable here.
    pub fn set_value_metatable(
        &mut self,
        value: Value,
        metatable: Option<TableId>,
    ) -> Result<bool, LuaError> {
        self.charge_fuel(1)?;
        self.validate(value)?;
        let meta_local = self.validate_opt_table(metatable)?;
        match value {
            Value::Table(id) => {
                self.heap.set_metatable(id.to_local(), meta_local);
                Ok(true)
            }
            Value::Userdata(id) => {
                self.heap.set_userdata_metatable(id.to_local(), meta_local);
                Ok(true)
            }
            Value::String(_) => {
                if let Some(mt) = meta_local {
                    self.heap.barrier(SlotVal::table(mt));
                }
                self.string_meta = meta_local;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Environment table of a Lua function, native function (the active thread's environment), userdata, or thread.
    /// Returns `None` for other value types, stale/foreign handles, or a retired interpreter.
    #[must_use]
    pub fn get_fenv(&self, value: Value) -> Option<TableId> {
        if self.retired {
            return None;
        }
        let phase = self.heap.phase;
        match value {
            Value::Function(id) => match self.heap.functions.try_get(id.0, phase)? {
                Function::Lua { env, .. } => Some(self.to_table_id(*env)),
                Function::Native { .. } => Some(self.to_table_id(self.thread_env(self.current))),
            },
            Value::Userdata(id) => {
                let ud = self.heap.userdata.try_get(id.0, phase)?;
                Some(self.to_table_id(ud.env.unwrap_or(self.globals)))
            }
            Value::Thread(id) => {
                let thread = self.heap.threads.try_get(id.0, phase)?;
                let env = if id.to_local() == self.main {
                    self.globals
                } else {
                    thread.env.unwrap_or(self.globals)
                };
                Some(self.to_table_id(env))
            }
            _ => None,
        }
    }

    /// Sets the environment table of a Lua function, userdata, or thread behind the GC barrier.
    /// Returns `Ok(true)` if updated, or `Ok(false)` for native functions or unsupported value types.
    pub fn set_fenv(&mut self, value: Value, env: TableId) -> Result<bool, LuaError> {
        self.charge_fuel(1)?;
        self.validate(value)?;
        self.validate(Value::Table(env))?;
        let env_local = env.to_local();
        match value {
            Value::Function(id) => Ok(self.set_function_env(id.to_local(), env_local)),
            Value::Userdata(id) => {
                self.heap.set_userdata_env(id.to_local(), env_local);
                Ok(true)
            }
            Value::Thread(id) => {
                self.set_thread_env(id.to_local(), env_local);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    // --- closures, upvalues, debug introspection -------------------------------------------------------------

    /// Creates a host function closure with GC-traced `upvalues`.
    pub fn function_with_upvalues(
        &mut self,
        _name: &'static str,
        f: HostFunction,
        upvalues: &[Value],
    ) -> Result<Value, LuaError> {
        self.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
        let mut slots = Vec::with_capacity(upvalues.len());
        for &v in upvalues {
            self.validate(v)?;
            slots.push(SlotVal::from_validated(v));
        }
        let function = Function::Native {
            function: NativeFn::Host(f),
            upvalues: slots.into_boxed_slice(),
        };
        let id = self.heap.new_function(function)?;
        Ok(self.to_value(SlotVal::function(id)))
    }

    /// Whether `value` is a live native (host or builtin) function.
    #[must_use]
    pub fn is_native_function(&self, value: Value) -> bool {
        if self.retired {
            return false;
        }
        matches!(
            value,
            Value::Function(id)
                if matches!(
                    self.heap.functions.try_get(id.0, self.heap.phase),
                    Some(Function::Native { .. })
                )
        )
    }

    /// Whether a function handle is still live on the heap.
    #[must_use]
    pub fn is_function_live(&self, id: FuncId) -> bool {
        !self.retired && self.heap.functions.try_get(id.0, self.heap.phase).is_some()
    }

    /// The currently running native function's handle, given its live `Args`.
    #[must_use]
    pub fn active_function(&self, args: Args) -> Option<FuncId> {
        if !self.args_are_live(args) || args.base == 0 {
            return None;
        }
        self.stack
            .get(args.base - 1)
            .copied()
            .and_then(SlotVal::as_function)
            .map(|id| self.to_func_id(id))
    }

    /// Number of upvalues attached to a live Lua or native function.
    #[must_use]
    pub fn num_upvalues(&self, func: Value) -> usize {
        if self.retired {
            return 0;
        }
        let Value::Function(id) = func else {
            return 0;
        };
        match self.heap.functions.try_get(id.0, self.heap.phase) {
            Some(Function::Lua { upvalues, .. }) => upvalues.len(),
            Some(Function::Native { upvalues, .. }) => upvalues.len(),
            None => 0,
        }
    }

    /// Reads 0-based upvalue `index` of a Lua or native function, returning `(name, value)`.
    #[must_use]
    pub fn get_upvalue(&self, func: Value, index: usize) -> Option<(String, Value)> {
        if self.retired {
            return None;
        }
        let Value::Function(id) = func else {
            return None;
        };
        match self.heap.functions.try_get(id.0, self.heap.phase)? {
            Function::Lua {
                proto, upvalues, ..
            } => {
                let Some(cell) = upvalues.get(index)?.as_cell() else {
                    unreachable!("a captured local lives in a cell");
                };
                let name = proto
                    .upvalue_names
                    .get(index)
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                Some((name, self.to_value(*self.heap.cells.get(cell))))
            }
            Function::Native { upvalues, .. } => {
                let val = *upvalues.get(index)?;
                Some((String::new(), self.to_value(val)))
            }
        }
    }

    /// Writes 0-based upvalue `index` of a Lua or native function behind the GC write barrier,
    /// returning its name if the index was in range.
    pub fn set_upvalue(
        &mut self,
        func: Value,
        index: usize,
        value: Value,
    ) -> Result<Option<String>, LuaError> {
        self.validate(func)?;
        self.validate(value)?;
        let Value::Function(id) = func else {
            return Ok(None);
        };
        let local = id.to_local();
        let slot = SlotVal::from_validated(value);
        match self.heap.functions.get(local) {
            Function::Lua {
                proto, upvalues, ..
            } => {
                let Some(cell) = upvalues.get(index).copied().and_then(SlotVal::as_cell) else {
                    return Ok(None);
                };
                let name = proto
                    .upvalue_names
                    .get(index)
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                self.heap.set_cell(cell, slot);
                self.frame_cache_epoch = self.frame_cache_epoch.wrapping_add(1);
                Ok(Some(name))
            }
            Function::Native { .. } => {
                if self.heap.set_native_upvalue(local, index, slot) {
                    Ok(Some(String::new()))
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// Source location prefix (`"chunk:line: "`) at call-stack `level` above the running native, as `luaL_where`.
    #[must_use]
    pub fn where_prefix(&self, level: i64) -> Vec<u8> {
        self.native_where(level)
    }

    /// Number of active Lua call frames on the current thread.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Debug metadata for the Lua frame at 0-based `level` from the top (`0` is the innermost Lua frame).
    #[must_use]
    pub fn debug_info_at(&self, level: usize) -> Option<DebugInfo> {
        if self.retired {
            return None;
        }
        let frame = self.frames.iter().rev().nth(level)?;
        let proto = self.frame_proto(frame.function);
        let line = proto
            .lines
            .get(frame.pc.saturating_sub(1))
            .copied()
            .map_or(-1, |l| l as i32);
        let source = String::from_utf8_lossy(self.heap.string(proto.source)).into_owned();
        let short_src = proto.chunk.to_string();
        let what = if proto.line == 0 { "main" } else { "Lua" };
        let nups = match self.heap.functions.get(frame.function) {
            Function::Lua { upvalues, .. } => upvalues.len(),
            Function::Native { upvalues, .. } => upvalues.len(),
        };
        Some(DebugInfo {
            what,
            source,
            short_src,
            linedefined: proto.line as i32,
            lastlinedefined: proto.end_line as i32,
            currentline: line,
            nups,
            func: Some(self.to_value(SlotVal::function(frame.function))),
        })
    }

    /// Debug metadata for a function value.
    #[must_use]
    pub fn debug_info_of(&self, func: Value) -> Option<DebugInfo> {
        if self.retired {
            return None;
        }
        let Value::Function(id) = func else {
            return None;
        };
        match self.heap.functions.try_get(id.0, self.heap.phase)? {
            Function::Lua {
                proto, upvalues, ..
            } => {
                let source = String::from_utf8_lossy(self.heap.string(proto.source)).into_owned();
                Some(DebugInfo {
                    what: if proto.line == 0 { "main" } else { "Lua" },
                    source,
                    short_src: proto.chunk.to_string(),
                    linedefined: proto.line as i32,
                    lastlinedefined: proto.end_line as i32,
                    currentline: -1,
                    nups: upvalues.len(),
                    func: Some(func),
                })
            }
            Function::Native { upvalues, .. } => Some(DebugInfo {
                what: "C",
                source: "=[C]".to_owned(),
                short_src: "[C]".to_owned(),
                linedefined: -1,
                lastlinedefined: -1,
                currentline: -1,
                nups: upvalues.len(),
                func: Some(func),
            }),
        }
    }

    // --- loading, protected calls, coroutines, GC ------------------------------------------------------------

    /// Compiles source text using Lua 5.1 chunk-name conventions (`@file`, `=name`, or string).
    /// Returns `Ok(Ok(func))` on success, `Ok(Err(syntax_message))` on syntax/bytecode error, or `Err(LuaError::Limit)`.
    pub fn load_chunk(
        &mut self,
        chunk_name: &str,
        source: &[u8],
    ) -> Result<Result<Value, String>, LuaError> {
        self.check_active()?;
        if chunk_name.len() > self.limits.string_length {
            return Err(self.string_overflow());
        }
        let (saved_scripts, saved_modules) = (self.scripts_loaded, self.modules_loaded);
        let attempt = |vm: &mut Vm| {
            let chunk = crate::stdlib::chunk_id(chunk_name.as_bytes());
            let name = vm.heap.intern(chunk_name.as_bytes())?;
            crate::stdlib::compile_source(vm, source, name, &chunk, 0)
        };
        let compiled = match attempt(self) {
            Err(LuaError::Limit(Limit::Memory)) if self.host_depth == 0 => {
                self.scripts_loaded = saved_scripts;
                self.modules_loaded = saved_modules;
                self.unwind_scope(Vm::collect_without_finalizers)?;
                attempt(self)?
            }
            other => other?,
        };
        Ok(compiled
            .map(|slot| self.to_value(slot))
            .map_err(|(_, message)| message))
    }

    /// Protected call with optional error handler `handler` (`Value::Nil` for none), usable from host callbacks.
    /// Restores the VM stack on return so repeated calls inside a callback do not grow the VM stack.
    pub fn pcall_with_handler(
        &mut self,
        function: Value,
        args: &[Value],
        handler: Value,
    ) -> Result<PcallOutcome, LuaError> {
        self.with_metered_lua_fuel(|vm| {
            vm.reentrant_op(|vm| {
                vm.charge_fuel(0)?;
                vm.validate(handler)?;
                let handler_slot = SlotVal::from_validated(handler);
                let slot = vm.stack.len();
                let outcome = vm.protect_with_checked(handler_slot, |vm| {
                    let count = vm.invoke_host_args(slot, function, args)?;
                    if vm.yielding {
                        vm.yielding = false;
                        return Err(vm.error(crate::vm::YIELD_BOUNDARY_ERROR));
                    }
                    if vm.gc_requested || vm.heap.total_memory() > vm.heap.cap {
                        vm.tidy_between_calls()?;
                    }
                    let owner = vm.owner;
                    let results: Vec<Value> = vm.stack[slot..slot + count]
                        .iter()
                        .map(|&v| vm.heap.to_value(v, owner))
                        .collect();
                    vm.stack.truncate(slot);
                    Ok(results)
                })?;
                let owner = vm.owner;
                Ok(match outcome {
                    Ok(results) => PcallOutcome::Ok(results),
                    Err((val, false)) => PcallOutcome::Err(vm.heap.to_value(val, owner)),
                    Err((val, true)) => PcallOutcome::HandlerErr(vm.heap.to_value(val, owner)),
                })
            })
        })
    }

    /// Creates a fresh coroutine with an empty stack (for `lua_newthread`).
    pub fn new_empty_thread(&mut self) -> Result<ThreadId, LuaError> {
        self.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
        let id = self.new_empty_thread_local()?;
        let env = self.thread_env(self.current);
        self.set_thread_env(id, env);
        Ok(self.to_thread_id(id))
    }

    /// Creates a suspended coroutine thread pre-loaded with `function`.
    pub fn create_thread(&mut self, function: Value) -> Result<ThreadId, LuaError> {
        self.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
        self.validate(function)?;
        let Value::Function(_) = function else {
            return Err(self.error("Lua function expected"));
        };
        let id = self.new_thread(SlotVal::from_validated(function))?;
        let env = self.thread_env(self.current);
        self.set_thread_env(id, env);
        Ok(self.to_thread_id(id))
    }

    /// The main thread handle.
    #[must_use]
    pub fn main_thread(&self) -> ThreadId {
        self.to_thread_id(self.main)
    }

    /// The currently executing thread handle.
    #[must_use]
    pub fn current_thread(&self) -> ThreadId {
        self.to_thread_id(self.current)
    }

    /// Whether a thread handle is still live on the heap.
    #[must_use]
    pub fn is_thread_live(&self, id: ThreadId) -> bool {
        !self.retired && self.heap.threads.try_get(id.0, self.heap.phase).is_some()
    }

    /// Current status of a live coroutine thread.
    #[must_use]
    pub fn thread_status(&self, id: ThreadId) -> Option<ThreadStatusKind> {
        if self.retired {
            return None;
        }
        let thread = self.heap.threads.try_get(id.0, self.heap.phase)?;
        Some(match thread.status {
            ThreadStatus::Fresh => ThreadStatusKind::Fresh,
            ThreadStatus::Suspended => ThreadStatusKind::Suspended,
            ThreadStatus::Running => ThreadStatusKind::Running,
            ThreadStatus::Normal => ThreadStatusKind::Normal,
            ThreadStatus::Dead => {
                if thread.errored {
                    ThreadStatusKind::Error
                } else {
                    ThreadStatusKind::Dead
                }
            }
        })
    }

    /// Whether the currently executing host callback can legally yield.
    #[must_use]
    pub fn is_yieldable(&self) -> bool {
        !self.retired
            && self.current != self.main
            && self.native_depth == self.heap.threads.get(self.current).depth + 1
    }

    /// Marks the active coroutine as yielding with `values` and pushes them as native results.
    pub fn yield_results(&mut self, values: &[Value]) -> Result<usize, LuaError> {
        if self.current == self.main {
            return Err(self.error("attempt to yield from outside a coroutine"));
        }
        let depth = self.heap.threads.get(self.current).depth;
        if self.native_depth != depth + 1 {
            return Err(self.error(crate::vm::YIELD_BOUNDARY_ERROR));
        }
        let count = self.results(values)?;
        self.yielding = true;
        Ok(count)
    }

    /// Resumes coroutine `thread` (supplying `func` when `Fresh` and stack-empty) with `args`.
    pub fn resume_thread(
        &mut self,
        thread: ThreadId,
        func: Option<Value>,
        args: &[Value],
    ) -> Result<ResumeOutcome, LuaError> {
        self.with_metered_lua_fuel(|vm| {
            #[cfg(feature = "profile")]
            let profile_target = if vm.unmetered_depth == 0
                && vm.host_depth == 0
                && vm.frames.is_empty()
                && vm.conts.is_empty()
            {
                let before_fuel = vm.heap.fuel.left;
                let before_attr = vm.fuel_profile.attributed;
                let id = vm.thread_profile_id(thread, func);
                Some((id, before_fuel, before_attr))
            } else {
                None
            };
            let result = vm.resume_thread_inner(thread, func, args);
            #[cfg(feature = "profile")]
            if let Some((id, before_fuel, before_attr)) = profile_target {
                vm.record_unattributed_id(id, before_fuel, before_attr);
            }
            result
        })
    }

    #[inline(always)]
    fn resume_thread_inner(
        &mut self,
        thread: ThreadId,
        func: Option<Value>,
        args: &[Value],
    ) -> Result<ResumeOutcome, LuaError> {
        self.charge_fuel(1 + args.len() as u64 / crate::vm::VALUES_PER_FUEL as u64)?;
        self.validate(Value::Thread(thread))?;
        let func_slot = match func {
            Some(f) => {
                self.validate(f)?;
                Some(SlotVal::from_validated(f))
            }
            None => None,
        };
        let mut arg_slots = Vec::with_capacity(args.len());
        for &a in args {
            self.validate(a)?;
            arg_slots.push(SlotVal::from_validated(a));
        }
        self.unwind_scope(|vm| {
            let outcome = vm.resume_host(thread.to_local(), func_slot, arg_slots)?;
            if let ResumeOutcome::Yielded(vals) | ResumeOutcome::Returned(vals) = &outcome {
                vm.charge_fuel(vals.len() as u64 / crate::vm::VALUES_PER_FUEL as u64)?;
            }
            Ok(outcome)
        })
    }

    /// Runs a full garbage collection cycle, including all pending userdata `__gc` finalizers.
    pub fn gc_collect(&mut self) -> Result<(), LuaError> {
        self.check_active()?;
        self.reentrant_op(Vm::collect)
    }

    /// Runs a full mark-and-sweep cycle without executing pending userdata `__gc` finalizers.
    /// Useful for OOM recovery during host setup or separating unmetered mark/sweep from metered finalizers.
    pub fn gc_collect_without_finalizers(&mut self) -> Result<(), LuaError> {
        self.check_active()?;
        self.unwind_scope(Vm::collect_without_finalizers)
    }

    /// Whether any userdata `__gc` finalizers are currently queued and waiting to run.
    #[must_use]
    pub fn has_pending_finalizers(&self) -> bool {
        !self.heap.finalizers.is_empty()
    }

    /// Whether the collector is idle between cycles with queued `__gc` finalizers awaiting execution.
    #[must_use]
    pub fn has_idle_pending_finalizers(&self) -> bool {
        self.heap.phase == Phase::Idle && !self.heap.finalizers.is_empty()
    }

    /// Executes all currently queued userdata `__gc` finalizers in reverse creation order under active limits.
    pub fn run_pending_finalizers(&mut self) -> Result<(), LuaError> {
        self.check_active()?;
        self.reentrant_op(Vm::run_finalizers)
    }

    /// Executes at most one currently queued userdata `__gc` finalizer; returns `true` when the queue is empty.
    pub fn run_one_pending_finalizer(&mut self) -> Result<bool, LuaError> {
        self.check_active()?;
        self.reentrant_op(Vm::run_one_finalizer)
    }

    /// Advances incremental garbage collection by `budget` units (or runs one pending finalizer after sweep);
    /// returns `true` when a cycle finishes with no pending finalizers left.
    pub fn gc_step(&mut self, budget: usize) -> Result<bool, LuaError> {
        self.check_active()?;
        self.reentrant_op(|vm| {
            if vm.heap.phase == Phase::Idle && !vm.heap.finalizers.is_empty() {
                return vm.run_one_finalizer();
            }
            if vm.heap.phase == Phase::Idle {
                vm.gc_start()?;
            }
            vm.gc_advance(budget.max(1))?;
            Ok(vm.heap.phase == Phase::Idle && vm.heap.finalizers.is_empty())
        })
    }

    /// Advances incremental mark/sweep by `budget` units without running pending finalizers;
    /// returns `true` when the mark/sweep phase reaches `Idle`.
    pub fn gc_step_without_finalizers(&mut self, budget: usize) -> Result<bool, LuaError> {
        self.check_active()?;
        self.unwind_scope(|vm| {
            if vm.heap.phase == Phase::Idle {
                vm.gc_start()?;
            }
            vm.gc_advance(budget.max(1))?;
            Ok(vm.heap.phase == Phase::Idle)
        })
    }
}
