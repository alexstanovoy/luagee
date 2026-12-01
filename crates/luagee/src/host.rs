//! Operations for embedding callbacks. Allocation never runs script code or collects; reentry through `call` can.

use std::rc::Rc;

use crate::heap::Function;
use crate::value::{LocalHandle, SlotVal};
use crate::{Args, Limit, LuaError, TableId, Value, Vm};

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

    /// An empty table. Pin it before calling back into Lua if Lua cannot otherwise reach it.
    pub fn new_table(&mut self) -> Result<TableId, LuaError> {
        self.charge_fuel(crate::vm::ALLOCATION_FUEL)?;
        let id = self.allocate_table(0, 0)?;
        Ok(self.to_table_id(id))
    }

    /// A table lookup without metamethods. Collected handles raise Lua errors; handles belong to this interpreter.
    pub fn raw_get(&mut self, table: TableId, key: Value) -> Result<Value, LuaError> {
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        self.validate(key)?;
        let slot = self
            .heap
            .raw_get(table.0.to_local(), SlotVal::from_validated(key));
        Ok(self.to_value(slot))
    }

    /// A table write without metamethods, behind the collector's barrier. Nil and NaN keys raise Lua errors.
    /// Pays for lookup, copying, migration and rebuilding, including compaction without capacity growth.
    pub fn raw_set(&mut self, table: TableId, key: Value, value: Value) -> Result<(), LuaError> {
        self.validate(Value::Table(table))?;
        self.validate(key)?;
        self.validate(value)?;
        self.raw_set_checked(
            table.0.to_local(),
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
            .table_next(table.0.to_local(), SlotVal::from_validated(key), true)?
            .map(|(k, v)| (self.to_value(k), self.to_value(v))))
    }

    /// A string-keyed table lookup without metamethods, equivalent in fuel and behavior to
    /// [`new_string`](Self::new_string) followed by [`raw_get`](Self::raw_get).
    pub fn raw_get_field(&mut self, table: TableId, key: &[u8]) -> Result<Value, LuaError> {
        let key = self.new_string_slot(key)?;
        self.charge_fuel(1)?;
        self.validate(Value::Table(table))?;
        let slot = self.heap.raw_get(table.0.to_local(), key);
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
        self.validate(Value::Table(table))?;
        self.validate(value)?;
        self.raw_set_checked(table.0.to_local(), key, SlotVal::from_validated(value))?;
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
        let func_local = id.0.to_local();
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
        let env = self.globals;
        let new_id = self.heap.new_lua_function(0, || Function::Lua {
            proto,
            upvalues: Rc::from([]),
            env,
        })?;
        // Ensure the source chunk's prototype constants stay traced if the template becomes unreachable mid-marking.
        self.heap.barrier(SlotVal::Function(func_local));
        Ok(self.to_value(SlotVal::Function(new_id)))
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
        self.heap.set_metatable(table.0.to_local(), meta_local);
        Ok(())
    }

    /// An opaque, typed host object. Its inline size and `retained_bytes` count against memory, including after GC.
    /// `retained_bytes` must cover allocations owned by `data` beyond its inline size (for example a Vec's capacity).
    /// Host code must bound such allocations before constructing `data`; callbacks are trusted Rust code.
    /// A payload's embedded Lua handles are not traced: pin them separately, as for handles captured by callbacks.
    pub fn userdata<T: 'static>(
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
        Ok(self.to_value(SlotVal::Userdata(id)))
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
            let v = v.to_value(owner);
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
    /// Only callable inside a host callback; top-level callers use `Lua::call` for tick accounting.
    /// Propagate `LuaError::Limit` unchanged. Results and runtime error values stay rooted until this callback ends.
    /// Pin any value retained beyond the callback. Expired `Args` cannot read another callback's frame.
    pub fn call(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, LuaError> {
        self.charge_fuel(0)?;
        if self.host_depth == 0 {
            return Err(
                self.error("Vm::call requires an active host callback; use Lua::call at top level")
            );
        }
        self.unwind_scope(|vm| vm.call_callback(function, args))
    }

    pub(crate) fn invoke_host_args(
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
        self.push(SlotVal::from_validated(function))?;
        for &value in args {
            self.push(SlotVal::from_validated(value))?;
        }
        self.call_value(slot, args.len())
    }

    pub(crate) fn validate_opt_table(
        &mut self,
        table: Option<TableId>,
    ) -> Result<Option<LocalHandle>, LuaError> {
        match table {
            Some(table) => {
                self.validate(Value::Table(table))?;
                Ok(Some(table.0.to_local()))
            }
            None => Ok(None),
        }
    }

    fn call_callback(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, LuaError> {
        let slot = self.stack.len();
        let depth = self.frames.len();
        let top = self.top;
        let result = (|| {
            let count = self.invoke_host_args(slot, function, args)?;
            self.charge_fuel(1 + count as u64 / 8)?;
            let owner = self.owner;
            Ok(self.stack[slot..slot + count]
                .iter()
                .map(|&v| v.to_value(owner))
                .collect())
        })();
        let result = result.map_err(|error| self.locate(error, None));
        self.frames.truncate(depth);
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
            Value::Thread(id) => self.threads.try_get(id.0, phase).is_some(),
            Value::Cell(id) => self.heap.cells.try_get(id.0, phase).is_some(),
        };
        if live {
            Ok(())
        } else {
            Err(self.error("stale interpreter handle"))
        }
    }
}
