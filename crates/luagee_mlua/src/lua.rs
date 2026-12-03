//! Top-level `Lua` handle and `Chunk` builder.

use std::any::Any;
use std::any::TypeId;
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::TryLockError;

use luagee::GcStress;
use luagee::Keys;
use luagee::Limits;
use luagee::Loader;
use luagee::PrintSink;
use luagee::Vm;

use crate::AnyUserData;
use crate::AppDataRef;
use crate::AppDataRefMut;
use crate::Error;
use crate::FromLua;
use crate::FromLuaMulti;
use crate::Function;
use crate::IntoLua;
use crate::IntoLuaMulti;
use crate::LuaString;
use crate::MultiValue;
use crate::RegistryKey;
use crate::Result;
use crate::Table;
use crate::Thread;
use crate::UserData;
use crate::Value;
use crate::data::DataSlot;
use crate::error::with_callback_errors;
use crate::state::DEFAULT_KEYS;
use crate::state::LuaInner;
use crate::userdata::UserDataRegistry;

/// Safe, unconditionally `Send + Sync`, reentrant `mlua`-style handle to a `luagee` Lua 5.1 VM.
///
/// VM operations wait for the thread running Lua to finish. Rust functions and userdata
/// callbacks registered through this facade can reenter Lua on the same thread. Reentry from
/// host hooks such as a loader or print sink returns a busy error for fallible VM operations
/// and panics for infallible VM controls and queries.
///
/// Keep a `Lua` or one of its clones alive while working with values from the VM. Value
/// handles pin their objects for garbage collection and do not keep the interpreter alive.
#[derive(Clone)]
pub struct Lua {
    inner: Arc<LuaInner>,
}

impl Default for Lua {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Lua {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lua")
            .field("used_memory", &self.used_memory())
            .finish()
    }
}

impl Lua {
    /// Creates a new sandboxed Lua interpreter using [`Limits::DEFAULT`] and deterministic default keys.
    ///
    /// Because the default SipHash key is a fixed public constant, hosts running untrusted scripts should prefer
    /// [`Lua::new_with_keys`] or [`Lua::new_with_limits_and_keys`] with a secret host-generated [`Keys::hash`].
    #[must_use]
    pub fn new() -> Self {
        Self::new_with_limits_and_keys(Limits::DEFAULT, DEFAULT_KEYS)
            .expect("Limits::DEFAULT is always valid")
    }

    /// Creates a new sandboxed Lua interpreter with custom [`Limits`] and deterministic default keys.
    ///
    /// Hosts running untrusted scripts should prefer [`Lua::new_with_limits_and_keys`] with a secret host-generated
    /// [`Keys::hash`].
    pub fn new_with_limits(limits: Limits) -> Result<Self> {
        Self::new_with_limits_and_keys(limits, DEFAULT_KEYS)
    }

    /// Creates a new sandboxed Lua interpreter with [`Limits::DEFAULT`] and custom [`Keys`].
    pub fn new_with_keys(keys: Keys) -> Result<Self> {
        Self::new_with_limits_and_keys(Limits::DEFAULT, keys)
    }

    /// Creates a new sandboxed Lua interpreter with custom [`Limits`] and [`Keys`].
    pub fn new_with_limits_and_keys(limits: Limits, keys: Keys) -> Result<Self> {
        let inner = LuaInner::new(limits, keys)?;
        Ok(Self { inner })
    }

    pub(crate) fn from_inner(inner: Arc<LuaInner>) -> Self {
        Self { inner }
    }

    pub(crate) fn inner(&self) -> &Arc<LuaInner> {
        &self.inner
    }

    /// Returns the sandbox [`Limits`] configured for this interpreter.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.with_vm(|lua| {
            if lua.vm_ref().is_retired() {
                self.inner.limits
            } else {
                lua.limits()
            }
        })
    }

    /// Refills the per-tick fuel budget ([`Limits::fuel_per_tick`]).
    pub fn begin_tick(&self) {
        self.with_vm(luagee::Lua::begin_tick);
    }

    /// Returns the remaining fuel in the current tick budget.
    #[must_use]
    pub fn tick_fuel_left(&self) -> u64 {
        self.with_vm(|lua| lua.tick_fuel_left())
    }

    /// Returns a handle to the Lua globals table (`_G`).
    #[must_use]
    pub fn globals(&self) -> Table {
        self.inner.globals_handle()
    }

    /// Prepares a Lua source chunk for compilation or execution.
    pub fn load<'a, S: AsChunk<'a>>(&'a self, chunk: S) -> Chunk<'a> {
        let name = chunk.name().map(str::to_owned);
        Chunk {
            lua: self,
            source: chunk.source(),
            name,
            env: None,
        }
    }

    /// Creates an empty Lua table.
    pub fn create_table(&self) -> Result<Table> {
        self.inner.with_lua(|lua| {
            let id = lua.new_table()?;
            let handle = self.inner.pin_value(lua, luagee::Value::Table(id))?;
            Ok(Table::from_handle(handle))
        })
    }

    /// Creates an empty Lua table pre-sized for `narr` array entries and `nrec` hash entries.
    pub fn create_table_with_capacity(&self, narr: usize, nrec: usize) -> Result<Table> {
        self.inner.with_lua(|lua| {
            let id = lua.new_table_with_capacity(narr, nrec)?;
            let handle = self.inner.pin_value(lua, luagee::Value::Table(id))?;
            Ok(Table::from_handle(handle))
        })
    }

    /// Creates a 1-based Lua sequence table from an iterator of values.
    pub fn create_sequence_from<T, I>(&self, iter: I) -> Result<Table>
    where
        T: IntoLua,
        I: IntoIterator<Item = T>,
    {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let table = self.create_table_with_capacity(lower, 0)?;
        for (i, item) in iter.enumerate() {
            table.raw_set((i + 1) as i64, item)?;
        }
        Ok(table)
    }

    /// Creates a Lua table populated from an iterator of `(key, value)` pairs.
    pub fn create_table_from<K, V, I>(&self, iter: I) -> Result<Table>
    where
        K: IntoLua,
        V: IntoLua,
        I: IntoIterator<Item = (K, V)>,
    {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let table = self.create_table_with_capacity(0, lower)?;
        for (k, v) in iter {
            table.raw_set(k, v)?;
        }
        Ok(table)
    }

    /// Interns a byte slice or string as a [`LuaString`].
    pub fn create_string(&self, s: impl AsRef<[u8]>) -> Result<LuaString> {
        let bytes = s.as_ref();
        self.inner.with_lua(|lua| {
            let val = lua.string(bytes)?;
            let shared = lua
                .string_bytes_arc(val)
                .ok_or_else(|| Error::RuntimeError("stale string handle".to_owned()))?;
            let handle = self.inner.pin_value(lua, val)?;
            Ok(LuaString::from_parts(handle, shared))
        })
    }

    pub(crate) fn create_raw_function<F>(&self, name: &'static str, func: F) -> Result<Function>
    where
        F: Fn(&Lua, MultiValue) -> Result<MultiValue> + Send + Sync + 'static,
    {
        let host = self.inner.wrap_callback(func);
        self.inner.with_lua(|lua| {
            let val = lua.function(name, host)?;
            let handle = self.inner.pin_value(lua, val)?;
            Ok(Function::from_handle(handle))
        })
    }

    /// Wraps a Rust `Fn(&Lua, A) -> Result<R>` closure as a callable Lua [`Function`].
    pub fn create_function<A, R, F>(&self, func: F) -> Result<Function>
    where
        A: FromLuaMulti,
        R: IntoLuaMulti,
        F: Fn(&Lua, A) -> Result<R> + Send + Sync + 'static,
    {
        self.create_raw_function("rust_fn", move |lua, args| {
            let parsed = A::from_lua_multi(args, lua)?;
            let res = func(lua, parsed)?;
            res.into_lua_multi(lua)
        })
    }

    /// Wraps a mutable Rust `FnMut(&Lua, A) -> Result<R>` closure as a callable Lua [`Function`].
    ///
    /// Recursive re-entry into the same `FnMut` closure returns a catchable runtime error rather than deadlocking.
    pub fn create_function_mut<A, R, F>(&self, func: F) -> Result<Function>
    where
        A: FromLuaMulti,
        R: IntoLuaMulti,
        F: FnMut(&Lua, A) -> Result<R> + Send + 'static,
    {
        let cell = Mutex::new(func);
        self.create_raw_function("rust_fn_mut", move |lua, args| {
            let parsed = A::from_lua_multi(args, lua)?;
            let res = {
                let mut guard = match cell.try_lock() {
                    Ok(g) => g,
                    Err(TryLockError::WouldBlock) => {
                        return Err(Error::RuntimeError(
                            "mutable callback called recursively".to_owned(),
                        ));
                    }
                    Err(TryLockError::Poisoned(p)) => p.into_inner(),
                };
                (*guard)(lua, parsed)?
            };
            res.into_lua_multi(lua)
        })
    }

    /// Creates a [`UserData`] value backed by `data`, with its type's methods, fields, and metamethods.
    pub fn create_userdata<T: UserData>(&self, data: T) -> Result<AnyUserData> {
        let meta = UserDataRegistry::<T>::build_metatable(self)?;
        let payload = Arc::new(DataSlot::new(data));
        let weak = Arc::downgrade(&payload);
        let retained = DataSlot::retained_bytes::<T>();
        self.inner.with_lua(|lua| {
            let val = lua.userdata_typed(payload, Some(meta), retained)?;
            let handle = self.inner.pin_value(lua, val)?;
            Ok(AnyUserData::from_parts(handle, Some(weak)))
        })
    }

    /// Creates an opaque [`AnyUserData`] for any `T: Send + Sync + 'static` without implementing [`UserData`].
    pub fn create_any_userdata<T: Send + Sync + 'static>(&self, data: T) -> Result<AnyUserData> {
        let payload = Arc::new(DataSlot::new(data));
        let weak = Arc::downgrade(&payload);
        let retained = DataSlot::retained_bytes::<T>();
        let meta = self.inner.any_userdata_meta;
        self.inner.with_lua(|lua| {
            let val = lua.userdata_typed(payload, Some(meta), retained)?;
            let handle = self.inner.pin_value(lua, val)?;
            Ok(AnyUserData::from_parts(handle, Some(weak)))
        })
    }

    /// Creates a new suspended Lua coroutine [`Thread`] that will execute `func`.
    pub fn create_thread(&self, func: Function) -> Result<Thread> {
        let value = Value::Function(func);
        let raw_fn = self.inner.to_luagee_value(&value)?;
        self.inner.with_lua(|lua| {
            let tid = lua.create_thread(raw_fn)?;
            let handle = self.inner.pin_value(lua, luagee::Value::Thread(tid))?;
            Ok(Thread::from_handle(handle))
        })
    }

    /// Stores a value in the internal registry and returns an owning [`RegistryKey`].
    pub fn create_registry_value<T: IntoLua>(&self, t: T) -> Result<RegistryKey> {
        let val = t.into_lua(self)?;
        let raw = self.inner.to_luagee_value(&val)?;
        self.inner.with_lua(|lua| {
            let handle = self.inner.pin_value(lua, raw)?;
            Ok(RegistryKey::from_handle(handle))
        })
    }

    /// Retrieves a value previously stored in the internal registry.
    pub fn registry_value<R: FromLua>(&self, key: &RegistryKey) -> Result<R> {
        if !key.handle().belongs_to(&self.inner) {
            key.handle().inner()?;
            return Err(Error::RuntimeError(
                "RegistryKey belongs to a different Lua state".to_owned(),
            ));
        }
        if !key.handle().has_slot() {
            return Err(Error::RuntimeError(
                "RegistryKey has already been removed".to_owned(),
            ));
        }
        let raw = key.handle().value;
        let val = self
            .inner
            .with_lua(|lua| self.inner.wrap_vm_value(lua, raw))?;
        R::from_lua(val, self)
    }

    /// Immediately removes a [`RegistryKey`] from the internal registry so its value can be collected.
    pub fn remove_registry_value(&self, key: RegistryKey) -> Result<()> {
        if !key.handle().belongs_to(&self.inner) {
            key.handle().inner()?;
            return Err(Error::RuntimeError(
                "RegistryKey belongs to a different Lua state".to_owned(),
            ));
        }
        // Leave the slot with the key until checkout succeeds so its Drop can queue the release.
        self.inner
            .with_lua(|lua| self.inner.free_slot_now(lua, key.handle().take_slot()))
    }

    /// Returns the memory currently accounted for by the `luagee` interpreter, in bytes.
    #[must_use]
    pub fn used_memory(&self) -> usize {
        self.with_vm(|lua| lua.memory())
    }

    /// Drains dropped handle pins and runs a full garbage collection cycle.
    pub fn gc_collect(&self) -> Result<()> {
        self.inner.with_lua(|lua| {
            if lua.in_callback() {
                return with_callback_errors(lua, Vm::gc_collect);
            }
            lua.with_host_op(Vm::gc_collect_without_finalizers)?;
            if lua.vm_ref().has_pending_finalizers() {
                with_callback_errors(lua, Vm::run_pending_finalizers)?;
            }
            Ok(())
        })
    }

    /// Runs finalizers for the remaining userdata in reverse creation order under the VM's
    /// close-time fuel budget. Call this from the host outside active Lua callbacks.
    pub fn close(&self) -> Result<()> {
        self.inner.with_lua(|lua| Ok(lua.close()?))
    }

    /// Configures deterministic GC stress testing mode (`Off`, `Incremental`, or `Full`).
    pub fn set_gc_stress(&self, stress: GcStress) {
        self.with_vm(|lua| lua.set_gc_stress(stress));
    }

    /// Inserts typed host application data, returning any previously stored value of type `T`.
    ///
    /// Panics if data of type `T` is currently borrowed.
    pub fn set_app_data<T: Any + Send + Sync>(&self, data: T) -> Option<T> {
        let data = Arc::new(DataSlot::new(data));
        let type_id = TypeId::of::<T>();
        let mut map = self
            .inner
            .app_data
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let previous = match map.get(&type_id) {
            Some(slot) => slot.take::<T>().unwrap_or_else(|_| {
                panic!("cannot call set_app_data while this app_data type is borrowed")
            }),
            None => None,
        };
        map.insert(type_id, data);
        previous
    }

    /// Immutably borrows host application data of type `T`, if present.
    ///
    /// Panics if data of type `T` is currently mutably borrowed.
    #[must_use]
    pub fn app_data_ref<T: Any>(&self) -> Option<AppDataRef<'_, T>> {
        let borrow = self
            .inner
            .app_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&TypeId::of::<T>())?
            .read();
        borrow
            .unwrap_or_else(|_| {
                panic!("cannot call app_data_ref while this app_data type is mutably borrowed")
            })
            .map(AppDataRef)
    }

    /// Mutably borrows host application data of type `T`, if present.
    ///
    /// Panics if data of type `T` is currently borrowed.
    #[must_use]
    pub fn app_data_mut<T: Any>(&self) -> Option<AppDataRefMut<'_, T>> {
        let borrow = self
            .inner
            .app_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&TypeId::of::<T>())?
            .write();
        borrow
            .unwrap_or_else(|_| {
                panic!("cannot call app_data_mut while this app_data type is borrowed")
            })
            .map(AppDataRefMut)
    }

    /// Removes and returns host application data of type `T`, if present.
    ///
    /// Panics if data of type `T` is currently borrowed.
    pub fn remove_app_data<T: Any>(&self) -> Option<T> {
        let type_id = TypeId::of::<T>();
        let mut map = self
            .inner
            .app_data
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let value = map.get(&type_id)?.take::<T>().unwrap_or_else(|_| {
            panic!("cannot call remove_app_data while this app_data type is borrowed")
        });
        map.remove(&type_id);
        value
    }

    /// Converts a Rust value into a [`Value`].
    pub fn pack<T: IntoLua>(&self, t: T) -> Result<Value> {
        t.into_lua(self)
    }

    /// Converts a Rust value or tuple into a [`MultiValue`].
    pub fn pack_multi<T: IntoLuaMulti>(&self, t: T) -> Result<MultiValue> {
        t.into_lua_multi(self)
    }

    /// Converts a [`Value`] into a Rust value `T`.
    pub fn unpack<T: FromLua>(&self, value: Value) -> Result<T> {
        T::from_lua(value, self)
    }

    /// Converts a [`MultiValue`] into a Rust value or tuple `T`.
    pub fn unpack_multi<T: FromLuaMulti>(&self, value: MultiValue) -> Result<T> {
        T::from_lua_multi(value, self)
    }

    /// Sets the module [`Loader`] used by Lua `require`, `loadfile`, and `dofile`.
    pub fn set_loader(&self, loader: impl Loader + 'static) {
        self.with_vm(|lua| lua.set_loader(loader));
    }

    /// Sets the host sink receiving output from Lua `print`.
    pub fn set_print(&self, sink: PrintSink) {
        self.with_vm(|lua| lua.set_print(sink));
    }

    fn with_vm<R>(&self, f: impl FnOnce(&mut luagee::Lua) -> R) -> R {
        self.inner
            .with_lua(|lua| Ok(f(lua)))
            .expect("VM access requires a reentrant host callback")
    }
}

/// Source text passed to [`Lua::load`].
pub trait AsChunk<'a> {
    /// Returns the Lua source bytes.
    fn source(self) -> Cow<'a, [u8]>;

    /// Optional default chunk name.
    fn name(&self) -> Option<&str> {
        None
    }
}

impl<'a> AsChunk<'a> for &'a str {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Borrowed(self.as_bytes())
    }
}

impl<'a> AsChunk<'a> for String {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Owned(self.into_bytes())
    }
}

impl<'a> AsChunk<'a> for &'a String {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Borrowed(self.as_bytes())
    }
}

impl<'a> AsChunk<'a> for &'a [u8] {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Borrowed(self)
    }
}

impl<'a> AsChunk<'a> for Vec<u8> {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Owned(self)
    }
}

impl<'a> AsChunk<'a> for &'a Vec<u8> {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Borrowed(self.as_slice())
    }
}

impl<'a, const N: usize> AsChunk<'a> for &'a [u8; N] {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Borrowed(self.as_slice())
    }
}

impl<'a, const N: usize> AsChunk<'a> for [u8; N] {
    fn source(self) -> Cow<'a, [u8]> {
        Cow::Owned(self.to_vec())
    }
}

/// Prepared Lua source chunk returned by [`Lua::load`].
pub struct Chunk<'a> {
    lua: &'a Lua,
    source: Cow<'a, [u8]>,
    name: Option<String>,
    env: Option<Table>,
}

impl Chunk<'_> {
    /// Sets the chunk name reported in syntax errors and tracebacks. A leading `@` or `=`
    /// selects the Lua file-name or literal-name convention.
    #[must_use]
    pub fn set_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the Lua 5.1 environment table (`setfenv`) for the compiled chunk function.
    #[must_use]
    pub fn set_environment(mut self, env: Table) -> Self {
        self.env = Some(env);
        self
    }

    /// Compiles this chunk into a [`Function`] without executing it.
    pub fn into_function(self) -> Result<Function> {
        let name = self.name.as_deref().unwrap_or("chunk");
        let source = self.source.as_ref();
        let func = self.lua.inner().with_lua(|lua| {
            let val = if name.starts_with(['@', '=']) {
                let compiled = if lua.in_callback() {
                    let vm = lua.vm();
                    // Apply the name's allocation costs under the active callback budget.
                    vm.new_string(name.as_bytes())
                        .and_then(|_| vm.load_chunk(name, source))
                        .map_err(|err| Error::from_lua_error(vm, err))?
                } else {
                    lua.with_host_op(|vm| vm.load_chunk(name, source))?
                };
                compiled.map_err(Error::syntax)?
            } else {
                lua.load(name, source)?
            };
            let handle = self.lua.inner().pin_value(lua, val)?;
            Ok(Function::from_handle(handle))
        })?;
        if let Some(env) = self.env {
            func.set_environment(env)?;
        }
        Ok(func)
    }

    /// Compiles and executes this chunk, discarding its return values.
    pub fn exec(self) -> Result<()> {
        let func = self.into_function()?;
        func.call(())
    }

    /// Compiles and executes this chunk, converting its return values to `R`.
    pub fn eval<R: FromLuaMulti>(self) -> Result<R> {
        let func = self.into_function()?;
        func.call(())
    }
}
