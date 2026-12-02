//! Shared safe reentrant VM state, O(1) registry slot pinning, and app_data storage.

use std::any::Any;
use std::any::TypeId;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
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

/// Deterministic default keys used by [`Lua::new`] and [`Lua::new_with_limits`].
pub(crate) const DEFAULT_KEYS: Keys = Keys {
    hash: [0x6c75_6167_6565_5f31, 0x6d6c_7561_5f6b_6579],
    random: 0x243f_6a88_85a3_08d3,
};

/// Opaque payload stored inside `luagee::Heap::userdata` so `AnyUserData` can borrow
/// `RwLock<Option<T>>` directly without holding the VM lock across callbacks.
pub(crate) struct UserdataEnvelope {
    pub(crate) payload: Arc<dyn Any + Send + Sync>,
}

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

pub(crate) type AppDataMap = BTreeMap<TypeId, Box<dyn Any + Send + Sync>>;

/// Shared interior state of a [`Lua`] instance.
///
/// Reentrancy works completely safely without `unsafe` or deadlocks:
/// - Non-reentrant operations (raw table access, allocations, memory queries) briefly lock `vm`.
/// - Reentrant operations (`call`, `__index`, `__newindex`, `__len`, `resume`, `collect`) check
///   `luagee::Lua` out of `vm` (replacing it with `None`) and unlock `vm` before running Lua.
/// - When Lua calls a host callback, the callback trampoline uses `luagee::Vm::with_owned` to
///   check the active `luagee::Lua` back into `vm` for the duration of the Rust callback, then
///   moves it back into `*vm` before returning to Lua.
pub(crate) struct LuaInner {
    vm: Mutex<Option<luagee::Lua>>,
    pub(crate) registry_table: TableId,
    pub(crate) globals_table: TableId,
    slots: Mutex<SlotAllocator>,
    pending_free: Mutex<Vec<u32>>,
    pub(crate) app_data: RwLock<AppDataMap>,
    userdata_metas: Mutex<BTreeMap<TypeId, TableId>>,
    pub(crate) any_userdata_meta: TableId,
}

/// Refcounted pinned handle to a GC-managed object inside `luagee`.
pub(crate) struct HandleRef {
    pub(crate) inner: Arc<LuaInner>,
    pub(crate) value: luagee::Value,
    /// 1-based slot in `registry_table`, or `0` for permanently rooted objects (globals) or already-removed keys.
    slot: AtomicU32,
}

impl HandleRef {
    pub(crate) fn new(inner: Arc<LuaInner>, value: luagee::Value, slot: u32) -> Self {
        Self {
            inner,
            value,
            slot: AtomicU32::new(slot),
        }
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
        if slot != 0 {
            self.inner.queue_free(slot);
        }
    }
}

/// RAII guard holding a checked-out `luagee::Lua` during a reentrant Lua operation.
struct CheckoutGuard<'a> {
    inner: &'a LuaInner,
    lua: Option<luagee::Lua>,
}

impl<'a> CheckoutGuard<'a> {
    fn new(inner: &'a LuaInner, lua: luagee::Lua) -> Self {
        Self {
            inner,
            lua: Some(lua),
        }
    }

    fn lua_mut(&mut self) -> &mut luagee::Lua {
        self.lua.as_mut().expect("checked-out Lua is present")
    }
}

impl Drop for CheckoutGuard<'_> {
    fn drop(&mut self) {
        if let Some(lua) = self.lua.take() {
            let mut slot = self.inner.vm.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(lua);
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
            let mut slot = inner.vm.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(lua);
        }
        Self {
            inner,
            active: true,
        }
    }

    fn take_back(mut self) -> Option<luagee::Lua> {
        self.active = false;
        let mut slot = self.inner.vm.lock().unwrap_or_else(|e| e.into_inner());
        slot.take()
    }
}

impl Drop for CheckinGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            // Unwinding out of a Rust callback: remove the checked-in Lua so the outer
            // CheckoutGuard will install the retired shell cleanly.
            let mut slot = self.inner.vm.lock().unwrap_or_else(|e| e.into_inner());
            let _ = slot.take();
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
        lua.collect()?;
        Ok(Arc::new(Self {
            vm: Mutex::new(Some(lua)),
            registry_table,
            globals_table,
            slots: Mutex::new(SlotAllocator::new()),
            pending_free: Mutex::new(Vec::new()),
            app_data: RwLock::new(BTreeMap::new()),
            userdata_metas: Mutex::new(BTreeMap::new()),
            any_userdata_meta,
        }))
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

    /// Runs a non-reentrant operation that cannot invoke Lua code or host callbacks.
    pub(crate) fn with_lua<R>(&self, f: impl FnOnce(&mut luagee::Lua) -> Result<R>) -> Result<R> {
        let mut guard = self.vm.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lua) = guard.as_mut() else {
            return Err(Error::RuntimeError(
                "Lua state is currently busy on another thread".to_owned(),
            ));
        };
        self.drain_free(lua);
        f(lua)
    }

    /// Runs a potentially reentrant operation (`call`, `__index`, `__newindex`, `__len`, `resume`, `collect`).
    pub(crate) fn with_lua_reentrant<R>(
        &self,
        f: impl FnOnce(&mut luagee::Lua) -> Result<R>,
    ) -> Result<R> {
        let lua = {
            let mut guard = self.vm.lock().unwrap_or_else(|e| e.into_inner());
            let Some(mut lua) = guard.take() else {
                return Err(Error::RuntimeError(
                    "Lua state is currently busy on another thread".to_owned(),
                ));
            };
            self.drain_free(&mut lua);
            lua
        };
        let mut checkout = CheckoutGuard::new(self, lua);
        f(checkout.lua_mut())
    }

    pub(crate) fn pin_value(
        self: &Arc<Self>,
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
                Ok(Arc::new(HandleRef::new(Arc::clone(self), value, slot)))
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

    pub(crate) fn globals_handle(self: &Arc<Self>) -> Table {
        let handle = Arc::new(HandleRef::new(
            Arc::clone(self),
            luagee::Value::Table(self.globals_table),
            0,
        ));
        Table::from_handle(handle)
    }

    pub(crate) fn from_luagee_value(
        self: &Arc<Self>,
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
            luagee::Value::Table(id) => {
                if id == self.globals_table {
                    Ok(Value::Table(self.globals_handle()))
                } else {
                    let handle = self.pin_value(lua, value)?;
                    Ok(Value::Table(Table::from_handle(handle)))
                }
            }
            luagee::Value::Function(_) => {
                let handle = self.pin_value(lua, value)?;
                Ok(Value::Function(Function::from_handle(handle)))
            }
            luagee::Value::Thread(_) => {
                let handle = self.pin_value(lua, value)?;
                Ok(Value::Thread(Thread::from_handle(handle)))
            }
            luagee::Value::Userdata(_) => {
                let payload = lua
                    .userdata_ref::<UserdataEnvelope>(value)
                    .map(|env| Arc::clone(&env.payload))
                    .ok_or_else(|| {
                        Error::RuntimeError("unmanaged or stale userdata handle".to_owned())
                    })?;
                let handle = self.pin_value(lua, value)?;
                Ok(Value::UserData(AnyUserData::from_parts(handle, payload)))
            }
            luagee::Value::Cell(_) => {
                Err(Error::RuntimeError("unexpected internal cell".to_owned()))
            }
        }
    }

    pub(crate) fn to_luagee_value(self: &Arc<Self>, value: &Value) -> Result<luagee::Value> {
        let check_owner = |handle: &HandleRef| -> Result<luagee::Value> {
            if !Arc::ptr_eq(&handle.inner, self) {
                return Err(Error::RuntimeError(
                    "value belongs to a different Lua state".to_owned(),
                ));
            }
            Ok(handle.value)
        };
        match value {
            Value::Nil => Ok(luagee::Value::Nil),
            Value::Boolean(b) => Ok(luagee::Value::Boolean(*b)),
            Value::Integer(i) => Ok(luagee::Value::Number(*i as f64)),
            Value::Number(n) => Ok(luagee::Value::Number(*n)),
            Value::String(s) => check_owner(s.handle()),
            Value::Table(t) => check_owner(t.handle()),
            Value::Function(f) => check_owner(f.handle()),
            Value::Thread(th) => check_owner(th.handle()),
            Value::UserData(ud) => check_owner(ud.handle()),
            Value::Error(err) => Err((**err).clone()),
        }
    }

    pub(crate) fn cached_userdata_meta(&self, type_id: TypeId) -> Option<TableId> {
        let map = self
            .userdata_metas
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(&type_id).copied()
    }

    pub(crate) fn cache_userdata_meta(&self, type_id: TypeId, meta: TableId) {
        let mut map = self
            .userdata_metas
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.insert(type_id, meta);
    }

    /// Wraps a Rust callback into a `luagee::HostFunction` with safe deadlock-free reentrancy.
    pub(crate) fn wrap_callback<F>(self: &Arc<Self>, callback: F) -> HostFunction
    where
        F: Fn(&Lua, MultiValue) -> Result<MultiValue> + Send + Sync + 'static,
    {
        let weak_inner = Arc::downgrade(self);
        Arc::new(move |vm, args| {
            let Some(inner) = weak_inner.upgrade() else {
                return Err(vm.error("Lua state has been dropped"));
            };
            let raw_args: Vec<luagee::Value> = (0..args.len()).map(|i| vm.arg(args, i)).collect();
            let outcome = vm.with_owned(|mut owned_lua| {
                let mut mv = MultiValue::with_capacity(raw_args.len());
                for raw in raw_args {
                    match inner.from_luagee_value(&mut owned_lua, raw) {
                        Ok(val) => mv.push_back(val),
                        Err(err) => return (Some(owned_lua), Err(err)),
                    }
                }
                let checkin = CheckinGuard::install(&inner, owned_lua);
                let lua_handle = Lua::from_inner(Arc::clone(&inner));
                let result = callback(&lua_handle, mv);
                let Some(mut owned_lua) = checkin.take_back() else {
                    return (
                        None,
                        Err(Error::RuntimeError(
                            "Lua state was not restored after callback".to_owned(),
                        )),
                    );
                };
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
                Err(err) => Err(err.into_lua_error(vm)),
            }
        })
    }
}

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
        let raw = vm.as_mut().unwrap();
        let value =
            raw.raw_get_unmetered(inner.registry_table, luagee::Value::Number(slot.into()))?;
        assert_eq!(value, luagee::Value::Nil);
        Ok(())
    }

    #[test]
    fn dropping_checkin_guard_releases_the_loaned_vm_before_checkout_ends() -> Result<()> {
        let lua = Lua::new();
        let inner = lua.inner();
        inner.with_lua_reentrant(|raw| {
            raw.vm().with_owned(|owned| {
                let checkin = CheckinGuard::install(inner, owned);
                assert!(inner.vm.lock().unwrap().is_some());
                drop(checkin);
                assert!(inner.vm.lock().unwrap().is_none());
                (None, Ok(()))
            })
        })
    }
}
