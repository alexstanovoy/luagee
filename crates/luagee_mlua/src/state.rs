//! Shared safe reentrant VM state, O(1) registry slot pinning, and app_data storage.

use std::any::TypeId;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;

use luagee::HostFunction;
use luagee::Keys;
use luagee::Limits;
use luagee::TableId;

use crate::AnyUserData;
use crate::Error;
use crate::Function;
use crate::Lua;
use crate::LuaString;
use crate::MultiValue;
use crate::Result;
use crate::Table;
use crate::Thread;
use crate::Value;
use crate::conversion::exact_integer_number;
use crate::data::DataSlot;
use crate::error::CallbackErrors;
use crate::sync::Condvar;
use crate::sync::ThreadId;
use crate::sync::Weak;
use crate::sync::current_thread_id;

/// Deterministic default keys used by [`Lua::new`] and [`Lua::new_with_limits`].
pub(crate) const DEFAULT_KEYS: Keys = Keys {
    hash: [0x6c75_6167_6565_5f31, 0x6d6c_7561_5f6b_6579],
    random: 0x243f_6a88_85a3_08d3,
};

struct SlotAllocator {
    next: u32,
    free: Vec<u32>,
}

impl SlotAllocator {
    fn new() -> Self {
        Self {
            next: 1,
            free: Vec::new(),
        }
    }
}

struct VmState {
    lua: Option<luagee::Lua>,
    owner: Option<ThreadId>,
    depth: usize,
}

struct ConversionBudget {
    owner: ThreadId,
    used: usize,
    limit: usize,
    depth: usize,
}

/// Shared interior state of a [`Lua`] instance.
///
/// A checkout grants the current thread exclusive use of the VM until the outermost guard drops.
/// During a Rust callback, `Vm::with_owned` lends the VM back to its owner for nested checkouts.
pub(crate) struct LuaInner {
    weak_self: Weak<Self>,
    vm: Mutex<VmState>,
    available: Condvar,
    #[cfg(all(test, not(target_family = "wasm")))]
    wait_observer: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    pub(crate) limits: Limits,
    pub(crate) registry_table: TableId,
    pub(crate) globals_table: TableId,
    slots: Mutex<SlotAllocator>,
    pending_free: Mutex<Vec<u32>>,
    pub(crate) app_data: Mutex<BTreeMap<TypeId, Arc<DataSlot>>>,
    userdata_metas: Mutex<BTreeMap<TypeId, Option<TableId>>>,
    pub(crate) any_userdata_meta: TableId,
    pub(crate) callback_errors: CallbackErrors,
    conversion_budgets: Mutex<Vec<ConversionBudget>>,
}

/// Refcounted pinned handle to a GC-managed object inside `luagee`.
pub(crate) struct HandleRef {
    inner: Weak<LuaInner>,
    pub(crate) value: luagee::Value,
    /// 1-based slot in `registry_table`, or `0` for permanently rooted objects (globals) or already-removed keys.
    slot: AtomicU32,
}

impl HandleRef {
    fn new(inner: &LuaInner, value: luagee::Value, slot: u32) -> Self {
        Self {
            inner: inner.weak_self.clone(),
            value,
            slot: AtomicU32::new(slot),
        }
    }

    pub(crate) fn inner(&self) -> Result<Arc<LuaInner>> {
        self.inner
            .upgrade()
            .ok_or_else(|| Error::runtime("Lua state has been dropped"))
    }

    pub(crate) fn lua(&self) -> Result<Lua> {
        self.inner().map(Lua::from_inner)
    }

    pub(crate) fn belongs_to(&self, inner: &LuaInner) -> bool {
        self.inner.ptr_eq(&inner.weak_self)
    }

    pub(crate) fn equals(&self, other: &Self) -> bool {
        self.inner.ptr_eq(&other.inner) && self.value == other.value
    }

    pub(crate) fn metatable(&self) -> Result<Option<Table>> {
        let inner = self.inner()?;
        inner.with_lua(|lua| {
            lua.vm_ref()
                .get_metatable(self.value)
                .map(|id| inner.table_handle(lua, id))
                .transpose()
        })
    }

    pub(crate) fn take_slot(&self) -> u32 {
        self.slot.swap(0, Ordering::Relaxed)
    }

    pub(crate) fn has_slot(&self) -> bool {
        self.slot.load(Ordering::Relaxed) != 0
    }
}

impl Drop for HandleRef {
    fn drop(&mut self) {
        let slot = self.take_slot();
        if slot == 0 {
            return;
        }
        if let Some(inner) = self.inner.upgrade() {
            inner.queue_free(slot);
        }
    }
}

/// Reserves the VM for its thread and optionally holds the VM during an operation.
struct VmGuard<'a> {
    inner: &'a LuaInner,
    lua: Option<luagee::Lua>,
}

impl VmGuard<'_> {
    fn lua_mut(&mut self) -> &mut luagee::Lua {
        self.lua.as_mut().expect("checked-out Lua is present")
    }
}

impl Drop for VmGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.inner.vm.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lua) = self.lua.take() {
            debug_assert!(state.lua.is_none());
            state.lua = Some(lua);
        }
        state.depth -= 1;
        if state.depth == 0 {
            state.owner = None;
            self.inner.available.notify_all();
        }
    }
}

/// RAII guard that checks an active callback's `luagee::Lua` back into `LuaInner::vm`
/// so nested Rust code and captured handles can use it freely.
struct CheckinGuard<'a> {
    inner: &'a LuaInner,
    active: bool,
}

impl<'a> CheckinGuard<'a> {
    fn install(inner: &'a LuaInner, lua: luagee::Lua) -> Self {
        {
            let mut state = inner.vm.lock().unwrap_or_else(|e| e.into_inner());
            debug_assert!(state.owner == Some(current_thread_id()));
            debug_assert!(state.lua.is_none());
            state.lua = Some(lua);
        }
        Self {
            inner,
            active: true,
        }
    }

    fn take_back(mut self) -> luagee::Lua {
        self.active = false;
        let mut state = self.inner.vm.lock().unwrap_or_else(|e| e.into_inner());
        state.lua.take().expect("callback's VM was checked in")
    }
}

impl Drop for CheckinGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            // Unwinding out of a Rust callback: remove the checked-in Lua so the outer
            // VM guard will install the retired shell cleanly.
            let lua = self
                .inner
                .vm
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .lua
                .take();
            drop(lua);
        }
    }
}

/// A failed or panicking builder must leave the type available for another attempt.
struct MetatableBuild<'a> {
    inner: &'a LuaInner,
    type_id: TypeId,
    committed: bool,
}

impl Drop for MetatableBuild<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.inner
                .userdata_metas
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.type_id);
        }
    }
}

impl LuaInner {
    pub(crate) fn new(limits: Limits, keys: Keys) -> Result<Arc<Self>> {
        let mut lua = luagee::Lua::new(limits, keys)?;
        let globals_table = lua.globals();
        let registry_table = lua.new_table()?;
        lua.pin(luagee::Value::Table(registry_table))?;
        let any_userdata_meta = lua.new_table()?;
        let mt_key = lua.string(b"__metatable")?;
        lua.raw_set_unmetered(any_userdata_meta, mt_key, luagee::Value::Boolean(false))?;
        lua.pin(luagee::Value::Table(any_userdata_meta))?;
        let callback_errors = CallbackErrors::new(&mut lua)?;
        lua.collect()?;
        Ok(Arc::new_cyclic(|weak_self| Self {
            weak_self: weak_self.clone(),
            vm: Mutex::new(VmState {
                lua: Some(lua),
                owner: None,
                depth: 0,
            }),
            available: Condvar::new(),
            #[cfg(all(test, not(target_family = "wasm")))]
            wait_observer: Mutex::new(None),
            limits,
            registry_table,
            globals_table,
            slots: Mutex::new(SlotAllocator::new()),
            pending_free: Mutex::new(Vec::new()),
            app_data: Mutex::new(BTreeMap::new()),
            userdata_metas: Mutex::new(BTreeMap::new()),
            any_userdata_meta,
            callback_errors,
            conversion_budgets: Mutex::new(Vec::new()),
        }))
    }

    pub(crate) fn enter_conversion_budget(&self) -> ThreadId {
        let owner = current_thread_id();
        let mut budgets = self
            .conversion_budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(active) = budgets.iter_mut().rev().find(|b| b.owner == owner) {
            active.depth += 1;
        } else {
            budgets.push(ConversionBudget {
                owner,
                used: 0,
                limit: self.limits.memory,
                depth: 1,
            });
        }
        owner
    }

    pub(crate) fn leave_conversion_budget(&self, owner: ThreadId) {
        let mut budgets = self
            .conversion_budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = budgets.iter().rposition(|b| b.owner == owner) {
            budgets[idx].depth -= 1;
            if budgets[idx].depth == 0 {
                budgets.remove(idx);
            }
        }
    }

    pub(crate) fn charge_conversion_bytes(&self, bytes: usize) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let owner = current_thread_id();
        let mut budgets = self
            .conversion_budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(active) = budgets.iter_mut().rev().find(|b| b.owner == owner) {
            active.used = active.used.saturating_add(bytes);
            if active.used > active.limit {
                return Err(Error::Limit(luagee::Limit::Memory));
            }
            return Ok(());
        }
        if bytes > self.limits.memory {
            return Err(Error::Limit(luagee::Limit::Memory));
        }
        Ok(())
    }

    pub(crate) fn queue_free(&self, slot: u32) {
        let mut queue = self.pending_free.lock().unwrap_or_else(|e| e.into_inner());
        queue.push(slot);
    }

    /// Clears all queued dropped-handle slots in `registry_table` without spending script fuel.
    pub(crate) fn drain_free(&self, lua: &mut luagee::Lua) {
        let freed = {
            let mut queue = self.pending_free.lock().unwrap_or_else(|e| e.into_inner());
            if queue.is_empty() {
                return;
            }
            std::mem::take(&mut *queue)
        };
        let mut alloc = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        for slot in freed {
            if lua
                .raw_set_unmetered(
                    self.registry_table,
                    luagee::Value::Number(f64::from(slot)),
                    luagee::Value::Nil,
                )
                .is_ok()
            {
                alloc.free.push(slot);
            }
        }
    }

    /// Immediately unpins a single slot (used by `remove_registry_value`).
    pub(crate) fn free_slot_now(&self, lua: &mut luagee::Lua, slot: u32) -> Result<()> {
        if slot == 0 {
            return Ok(());
        }
        lua.raw_set_unmetered(
            self.registry_table,
            luagee::Value::Number(f64::from(slot)),
            luagee::Value::Nil,
        )?;
        let mut alloc = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        alloc.free.push(slot);
        Ok(())
    }

    /// Waits for exclusive use of the VM, or reenters on the thread already borrowing it.
    pub(crate) fn with_lua<R>(&self, f: impl FnOnce(&mut luagee::Lua) -> Result<R>) -> Result<R> {
        let mut checkout = self.acquire_vm(true)?;
        self.drain_free(checkout.lua_mut());
        f(checkout.lua_mut())
    }

    fn acquire_vm(&self, checkout: bool) -> Result<VmGuard<'_>> {
        let thread = current_thread_id();
        let mut state = self.vm.lock().unwrap_or_else(|e| e.into_inner());
        while state.owner.is_some_and(|owner| owner != thread) {
            #[cfg(all(test, not(target_family = "wasm")))]
            if let Some(observer) = &*self.wait_observer.lock().unwrap() {
                observer();
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        let lua = if checkout {
            Some(state.lua.take().ok_or_else(|| {
                Error::runtime("Lua state is currently busy in a host hook without reentrancy")
            })?)
        } else {
            None
        };
        state.owner = Some(thread);
        state.depth += 1;
        Ok(VmGuard { inner: self, lua })
    }

    pub(crate) fn pin_value(
        &self,
        lua: &mut luagee::Lua,
        value: luagee::Value,
    ) -> Result<Arc<HandleRef>> {
        self.drain_free(lua);
        let (slot, from_free) = {
            let mut alloc = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(reused) = alloc.free.pop() {
                (reused, true)
            } else {
                let fresh = alloc.next;
                if fresh == u32::MAX {
                    return Err(Error::MemoryError(
                        "registry handle table exhausted".to_owned(),
                    ));
                }
                (fresh, false)
            }
        };
        match lua.raw_set_unmetered(
            self.registry_table,
            luagee::Value::Number(f64::from(slot)),
            value,
        ) {
            Ok(()) => {
                if !from_free {
                    let mut alloc = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                    if alloc.next == slot {
                        alloc.next = slot + 1;
                    }
                }
                Ok(Arc::new(HandleRef::new(self, value, slot)))
            }
            Err(err) => {
                if from_free {
                    let mut alloc = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                    alloc.free.push(slot);
                }
                Err(Error::from_luagee(err))
            }
        }
    }

    pub(crate) fn globals_handle(&self) -> Table {
        let handle = Arc::new(HandleRef::new(
            self,
            luagee::Value::Table(self.globals_table),
            0,
        ));
        Table::from_handle(handle)
    }

    pub(crate) fn table_handle(&self, lua: &mut luagee::Lua, id: TableId) -> Result<Table> {
        if id == self.globals_table {
            return Ok(self.globals_handle());
        }
        self.pin_value(lua, luagee::Value::Table(id))
            .map(Table::from_handle)
    }

    pub(crate) fn wrap_vm_value(
        &self,
        lua: &mut luagee::Lua,
        value: luagee::Value,
    ) -> Result<Value> {
        match value {
            luagee::Value::Nil => Ok(Value::Nil),
            luagee::Value::Boolean(b) => Ok(Value::Boolean(b)),
            luagee::Value::Number(n) => Ok(Value::Number(n)),
            luagee::Value::String(_) => {
                let bytes = lua
                    .string_bytes_arc(value)
                    .ok_or_else(|| Error::RuntimeError("stale string handle".to_owned()))?;
                let handle = self.pin_value(lua, value)?;
                Ok(Value::String(LuaString::from_parts(handle, bytes)))
            }
            luagee::Value::Table(id) => self.table_handle(lua, id).map(Value::Table),
            luagee::Value::Function(_) => {
                let handle = self.pin_value(lua, value)?;
                Ok(Value::Function(Function::from_handle(handle)))
            }
            luagee::Value::Thread(_) => {
                let handle = self.pin_value(lua, value)?;
                Ok(Value::Thread(Thread::from_handle(handle)))
            }
            luagee::Value::Userdata(_) => {
                if let Some(error) = lua.userdata_ref::<Error>(value) {
                    return Ok(Value::Error(Box::new(error.clone())));
                }
                let payload = lua.userdata_ref::<Arc<DataSlot>>(value).map(Arc::downgrade);
                let handle = self.pin_value(lua, value)?;
                Ok(Value::UserData(AnyUserData::from_parts(handle, payload)))
            }
        }
    }

    pub(crate) fn to_luagee_value(&self, value: &Value) -> Result<luagee::Value> {
        let check_owner = |handle: &HandleRef| -> Result<luagee::Value> {
            if !handle.belongs_to(self) {
                handle.inner()?;
                return Err(Error::RuntimeError(
                    "value belongs to a different Lua state".to_owned(),
                ));
            }
            Ok(handle.value)
        };
        match value {
            Value::Nil => Ok(luagee::Value::Nil),
            Value::Boolean(b) => Ok(luagee::Value::Boolean(*b)),
            Value::Integer(i) => exact_integer_number(*i).map(luagee::Value::Number),
            Value::Number(n) => Ok(luagee::Value::Number(*n)),
            Value::String(s) => check_owner(s.handle()),
            Value::Table(t) => check_owner(t.handle()),
            Value::Function(f) => check_owner(f.handle()),
            Value::Thread(th) => check_owner(th.handle()),
            Value::UserData(ud) => check_owner(ud.handle()),
            Value::Error(err) => Err((**err).clone()),
        }
    }

    pub(crate) fn userdata_metatable(
        &self,
        type_id: TypeId,
        build: impl FnOnce() -> Result<TableId>,
    ) -> Result<TableId> {
        // Reserve VM ownership across the whole builder. Its host code can reenter Lua
        // without holding either the VM mutex or the cache mutex.
        let _owner = self.acquire_vm(false)?;
        {
            let mut metas = self
                .userdata_metas
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match metas.get(&type_id) {
                Some(Some(id)) => return Ok(*id),
                Some(None) => {
                    return Err(Error::runtime("recursive userdata metatable registration"));
                }
                None => {
                    metas.insert(type_id, None);
                }
            }
        }
        let mut registration = MetatableBuild {
            inner: self,
            type_id,
            committed: false,
        };
        let id = build()?;
        self.userdata_metas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(type_id, Some(id));
        registration.committed = true;
        Ok(id)
    }

    /// Wraps a Rust callback into a `luagee::HostFunction` with safe deadlock-free reentrancy.
    pub(crate) fn wrap_callback<F>(&self, callback: F) -> HostFunction
    where
        F: Fn(&Lua, MultiValue) -> Result<MultiValue> + Send + Sync + 'static,
    {
        let weak_inner = self.weak_self.clone();
        Arc::new(move |vm, args| {
            let Some(inner) = weak_inner.upgrade() else {
                return Err(vm.error("Lua state has been dropped"));
            };
            let raw_args: Vec<luagee::Value> = (0..args.len()).map(|i| vm.arg(args, i)).collect();
            let outcome = vm.with_owned(|mut owned_lua| {
                let mut mv = MultiValue::with_capacity(raw_args.len());
                for raw in raw_args {
                    match inner.wrap_vm_value(&mut owned_lua, raw) {
                        Ok(val) => mv.push_back(val),
                        Err(err) => return (Some(owned_lua), Err(err)),
                    }
                }
                let checkin = CheckinGuard::install(&inner, owned_lua);
                let lua_handle = Lua::from_inner(Arc::clone(&inner));
                let result = callback(&lua_handle, mv);
                let mut owned_lua = checkin.take_back();
                let returned = match result {
                    Ok(results) => {
                        let raw_results = results
                            .iter()
                            .map(|value| inner.to_luagee_value(value))
                            .collect::<Result<Vec<_>>>();
                        raw_results.map(|raw| owned_lua.vm().results(&raw))
                    }
                    Err(err) => Err(err),
                };
                // The result handles drop after their Lua values are on the stack. Release all dropped
                // callback pins now so a collection inside the same script can reclaim discarded values.
                inner.drain_free(&mut owned_lua);
                (Some(owned_lua), returned)
            });
            match outcome {
                Ok(returned) => returned,
                Err(err) => Err(err.into_lua_error(vm, inner.callback_errors.metatable)),
            }
        })
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[path = "state/tests.rs"]
mod concurrency_tests;

#[cfg(test)]
mod tests {
    use super::{CheckinGuard, Lua, Ordering, Result};

    #[test]
    fn registry_removal_clears_the_slot_before_returning() -> Result<()> {
        let lua = Lua::new();
        let key = lua.create_registry_value(42)?;
        let slot = key.handle().slot.load(Ordering::Relaxed);
        lua.remove_registry_value(key)?;

        // Inspect the VM directly because the next facade call would drain the dropped keys.
        let inner = lua.inner();
        let mut vm = inner.vm.lock().unwrap();
        let raw = vm.lua.as_mut().unwrap();
        let value =
            raw.raw_get_unmetered(inner.registry_table, luagee::Value::Number(slot.into()))?;
        assert_eq!(value, luagee::Value::Nil);
        Ok(())
    }

    #[test]
    fn dropping_checkin_guard_releases_the_loaned_vm_before_checkout_ends() -> Result<()> {
        let lua = Lua::new();
        let inner = lua.inner();
        inner.with_lua(|raw| {
            raw.vm().with_owned(|owned| {
                let checkin = CheckinGuard::install(inner, owned);
                assert!(inner.vm.lock().unwrap().lua.is_some());
                drop(checkin);
                assert!(inner.vm.lock().unwrap().lua.is_none());
                (None, Ok(()))
            })
        })
    }
}
