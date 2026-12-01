//! Handle types: `LuaString`, `Table`, `Function`, `Thread`, `RegistryKey`, and `AppData` guards.

use std::any::Any;
use std::any::TypeId;
use std::borrow::Cow;
use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::marker::PhantomData;
use std::ops::Deref;
use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;

use luagee::ResumeOutcome;
use luagee::TableId;
use luagee::ThreadId;
use luagee::ThreadStatusKind;

use crate::Error;
use crate::FromLua;
use crate::FromLuaMulti;
use crate::IntoLua;
use crate::IntoLuaMulti;
use crate::Lua;
use crate::MultiValue;
use crate::Result;
use crate::Value;
use crate::state::AppDataMap;
use crate::state::HandleRef;

// --- LuaString -----------------------------------------------------------------------------------

/// Handle to an interned Lua byte string (zero-copy access to immutable shared bytes).
#[derive(Clone)]
pub struct LuaString {
    handle: Arc<HandleRef>,
    bytes: Arc<[u8]>,
}

impl LuaString {
    pub(crate) fn from_parts(handle: Arc<HandleRef>, bytes: Arc<[u8]>) -> Self {
        Self { handle, bytes }
    }

    pub(crate) fn handle(&self) -> &HandleRef {
        &self.handle
    }

    /// Returns the raw byte slice of this Lua string.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns a UTF-8 `&str` view if the bytes are valid UTF-8.
    pub fn to_str(&self) -> Result<&str> {
        std::str::from_utf8(&self.bytes).map_err(|e| {
            Error::from_lua_conversion("string", "&str", Some(format!("invalid UTF-8: {e}")))
        })
    }

    /// Returns a lossy UTF-8 string view.
    #[must_use]
    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.bytes)
    }

    /// Returns the byte length of the string.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns `true` if the string has zero bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl AsRef<[u8]> for LuaString {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for LuaString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(&self.bytes))
    }
}

impl fmt::Display for LuaString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_lossy())
    }
}

impl PartialEq for LuaString {
    fn eq(&self, other: &Self) -> bool {
        *self.bytes == *other.bytes
    }
}

impl Eq for LuaString {}

impl PartialEq<[u8]> for LuaString {
    fn eq(&self, other: &[u8]) -> bool {
        &*self.bytes == other
    }
}

impl PartialEq<&[u8]> for LuaString {
    fn eq(&self, other: &&[u8]) -> bool {
        &*self.bytes == *other
    }
}

impl PartialEq<str> for LuaString {
    fn eq(&self, other: &str) -> bool {
        &*self.bytes == other.as_bytes()
    }
}

impl PartialEq<&str> for LuaString {
    fn eq(&self, other: &&str) -> bool {
        &*self.bytes == other.as_bytes()
    }
}

impl PartialEq<String> for LuaString {
    fn eq(&self, other: &String) -> bool {
        &*self.bytes == other.as_bytes()
    }
}

impl Hash for LuaString {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bytes.hash(state);
    }
}

// --- Table ---------------------------------------------------------------------------------------

/// Handle to a Lua table.
#[derive(Clone)]
pub struct Table {
    handle: Arc<HandleRef>,
}

impl Table {
    pub(crate) fn from_handle(handle: Arc<HandleRef>) -> Self {
        Self { handle }
    }

    pub(crate) fn handle(&self) -> &HandleRef {
        &self.handle
    }

    pub(crate) fn table_id(&self) -> TableId {
        match self.handle.value {
            luagee::Value::Table(id) => id,
            _ => unreachable!("Table handle always wraps luagee::Value::Table"),
        }
    }

    fn lua_handle(&self) -> Lua {
        Lua::from_inner(Arc::clone(&self.handle.inner))
    }

    /// Reads `self[key]`, invoking `__index` metamethods if present.
    pub fn get<K: IntoLua, V: FromLua>(&self, key: K) -> Result<V> {
        let lua_handle = self.lua_handle();
        let key_val = key.into_lua(&lua_handle)?;
        let raw_key = self.handle.inner.to_luagee_value(&key_val)?;
        let table_val = self.handle.value;
        let id = self.table_id();
        let out = self.handle.inner.with_lua_reentrant(|lua| {
            let raw = if !lua.in_callback() && lua.vm_ref().get_metatable(table_val).is_none() {
                lua.raw_get_unmetered(id, raw_key)?
            } else {
                lua.index(table_val, raw_key)?
            };
            self.handle.inner.from_luagee_value(lua, raw)
        })?;
        V::from_lua(out, &lua_handle)
    }

    /// Writes `self[key] = value`, invoking `__newindex` metamethods if present.
    pub fn set<K: IntoLua, V: IntoLua>(&self, key: K, value: V) -> Result<()> {
        let lua_handle = self.lua_handle();
        let key_val = key.into_lua(&lua_handle)?;
        let val_val = value.into_lua(&lua_handle)?;
        let raw_key = self.handle.inner.to_luagee_value(&key_val)?;
        let raw_val = self.handle.inner.to_luagee_value(&val_val)?;
        let table_val = self.handle.value;
        let id = self.table_id();
        self.handle.inner.with_lua_reentrant(|lua| {
            if !lua.in_callback() && lua.vm_ref().get_metatable(table_val).is_none() {
                lua.raw_set_unmetered(id, raw_key, raw_val)?;
            } else {
                lua.set_index(table_val, raw_key, raw_val)?;
            }
            Ok(())
        })
    }

    /// Reads `self[key]` without invoking metamethods.
    pub fn raw_get<K: IntoLua, V: FromLua>(&self, key: K) -> Result<V> {
        let lua_handle = self.lua_handle();
        let key_val = key.into_lua(&lua_handle)?;
        let raw_key = self.handle.inner.to_luagee_value(&key_val)?;
        let id = self.table_id();
        let out = self.handle.inner.with_lua(|lua| {
            let raw = if lua.in_callback() {
                lua.vm()
                    .raw_get(id, raw_key)
                    .map_err(|e| Error::from_lua_error(lua.vm_ref(), e))?
            } else {
                lua.raw_get_unmetered(id, raw_key)?
            };
            self.handle.inner.from_luagee_value(lua, raw)
        })?;
        V::from_lua(out, &lua_handle)
    }

    /// Writes `self[key] = value` without invoking metamethods.
    pub fn raw_set<K: IntoLua, V: IntoLua>(&self, key: K, value: V) -> Result<()> {
        let lua_handle = self.lua_handle();
        let key_val = key.into_lua(&lua_handle)?;
        let val_val = value.into_lua(&lua_handle)?;
        let raw_key = self.handle.inner.to_luagee_value(&key_val)?;
        let raw_val = self.handle.inner.to_luagee_value(&val_val)?;
        let id = self.table_id();
        self.handle.inner.with_lua(|lua| {
            if lua.in_callback() {
                lua.vm()
                    .raw_set(id, raw_key, raw_val)
                    .map_err(|e| Error::from_lua_error(lua.vm_ref(), e))
            } else {
                lua.raw_set_unmetered(id, raw_key, raw_val)?;
                Ok(())
            }
        })
    }

    /// Returns the raw border length `#self` without invoking metamethods.
    #[must_use]
    pub fn raw_len(&self) -> usize {
        let id = self.table_id();
        self.handle
            .inner
            .with_lua(|lua| Ok(lua.vm_ref().table_len(id).unwrap_or(0)))
            .unwrap_or(0)
    }

    /// Returns `#self` as an `i64`.
    pub fn len(&self) -> Result<i64> {
        let table_val = self.handle.value;
        let lua_handle = self.lua_handle();
        let len_val = self.handle.inner.with_lua_reentrant(|lua| {
            let raw = lua.len(table_val)?;
            self.handle.inner.from_luagee_value(lua, raw)
        })?;
        i64::from_lua(len_val, &lua_handle)
    }

    /// Appends `value` at index `self.len()? + 1`.
    pub fn push<V: IntoLua>(&self, value: V) -> Result<()> {
        let next = self.len()? + 1;
        self.set(next, value)
    }

    /// Removes and returns the element at index `self.len()?` (or `nil` if empty).
    pub fn pop<V: FromLua>(&self) -> Result<V> {
        let lua_handle = self.lua_handle();
        let len = self.len()?;
        if len <= 0 {
            return V::from_lua(Value::Nil, &lua_handle);
        }
        let value = self.get::<i64, Value>(len)?;
        self.set(len, Value::Nil)?;
        V::from_lua(value, &lua_handle)
    }

    /// Returns `true` if `self[key]` is non-nil (honoring `__index`).
    pub fn contains_key<K: IntoLua>(&self, key: K) -> Result<bool> {
        Ok(!self.get::<K, Value>(key)?.is_nil())
    }

    /// Deterministic insertion-order iterator over all key-value pairs in this table.
    pub fn pairs<K: FromLua, V: FromLua>(&self) -> TablePairs<'_, K, V> {
        TablePairs {
            table: self,
            key: Some(Value::Nil),
            _marker: PhantomData,
        }
    }

    /// Iterator over sequential integer keys `1, 2, ...` until the first `nil` value.
    pub fn sequence_values<V: FromLua>(&self) -> TableSequence<'_, V> {
        TableSequence {
            table: self,
            index: 1,
            done: false,
            _marker: PhantomData,
        }
    }

    /// Calls `f(k, v)` for every key-value pair in deterministic insertion order.
    pub fn for_each<K: FromLua, V: FromLua>(
        &self,
        mut f: impl FnMut(K, V) -> Result<()>,
    ) -> Result<()> {
        for pair in self.pairs::<K, V>() {
            let (k, v) = pair?;
            f(k, v)?;
        }
        Ok(())
    }

    /// Sets or clears this table's metatable.
    pub fn set_metatable(&self, metatable: Option<Table>) -> Result<()> {
        let id = self.table_id();
        let mt_id = match metatable {
            Some(mt) => {
                if !Arc::ptr_eq(&mt.handle.inner, &self.handle.inner) {
                    return Err(Error::RuntimeError(
                        "metatable belongs to a different Lua state".to_owned(),
                    ));
                }
                Some(mt.table_id())
            }
            None => None,
        };
        self.handle.inner.with_lua(|lua| {
            lua.set_metatable(id, mt_id)?;
            Ok(())
        })
    }

    /// Returns this table's metatable, if any.
    #[must_use]
    pub fn metatable(&self) -> Option<Table> {
        let table_val = self.handle.value;
        self.handle
            .inner
            .with_lua(|lua| {
                let Some(mt) = lua.vm_ref().get_metatable(table_val) else {
                    return Ok(None);
                };
                let val = self
                    .handle
                    .inner
                    .from_luagee_value(lua, luagee::Value::Table(mt))?;
                Ok(match val {
                    Value::Table(t) => Some(t),
                    _ => None,
                })
            })
            .ok()
            .flatten()
    }

    /// Removes all keys from this table while keeping its allocated storage.
    pub fn clear(&self) -> Result<()> {
        let id = self.table_id();
        self.handle.inner.with_lua(|lua| {
            lua.clear_table(id)?;
            Ok(())
        })
    }

    /// Returns `true` if this table has no live entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let id = self.table_id();
        self.handle
            .inner
            .with_lua(|lua| {
                let next = if lua.in_callback() {
                    lua.vm()
                        .raw_next(id, luagee::Value::Nil)
                        .map_err(|e| Error::from_lua_error(lua.vm_ref(), e))?
                } else {
                    lua.with_host_op(|vm| vm.raw_next(id, luagee::Value::Nil))?
                };
                Ok(next.is_none())
            })
            .unwrap_or(true)
    }

    /// Returns `true` if both handles refer to the exact same underlying Lua table.
    #[must_use]
    pub fn equals(&self, other: &Table) -> bool {
        Arc::ptr_eq(&self.handle.inner, &other.handle.inner)
            && self.handle.value == other.handle.value
    }
}

impl PartialEq for Table {
    fn eq(&self, other: &Self) -> bool {
        self.equals(other)
    }
}

impl fmt::Debug for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Table").field(&self.table_id()).finish()
    }
}

/// Deterministic insertion-order iterator returned by [`Table::pairs`].
pub struct TablePairs<'a, K, V> {
    table: &'a Table,
    key: Option<Value>,
    _marker: PhantomData<(K, V)>,
}

impl<K: FromLua, V: FromLua> Iterator for TablePairs<'_, K, V> {
    type Item = Result<(K, V)>;

    fn next(&mut self) -> Option<Self::Item> {
        let current_key = self.key.take()?;
        let lua_handle = self.table.lua_handle();
        let raw_key = match self.table.handle.inner.to_luagee_value(&current_key) {
            Ok(k) => k,
            Err(e) => return Some(Err(e)),
        };
        let id = self.table.table_id();
        let stepped = self.table.handle.inner.with_lua(|lua| {
            let next_pair = if lua.in_callback() {
                lua.vm()
                    .raw_next(id, raw_key)
                    .map_err(|e| Error::from_lua_error(lua.vm_ref(), e))?
            } else {
                lua.with_host_op(|vm| vm.raw_next(id, raw_key))?
            };
            match next_pair {
                Some((rk, rv)) => {
                    let k = self.table.handle.inner.from_luagee_value(lua, rk)?;
                    let v = self.table.handle.inner.from_luagee_value(lua, rv)?;
                    Ok(Some((k, v)))
                }
                None => Ok(None),
            }
        });
        match stepped {
            Ok(Some((k_val, v_val))) => {
                self.key = Some(k_val.clone());
                match (
                    K::from_lua(k_val, &lua_handle),
                    V::from_lua(v_val, &lua_handle),
                ) {
                    (Ok(k), Ok(v)) => Some(Ok((k, v))),
                    (Err(e), _) | (_, Err(e)) => Some(Err(e)),
                }
            }
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        }
    }
}

/// Sequence iterator returned by [`Table::sequence_values`].
pub struct TableSequence<'a, V> {
    table: &'a Table,
    index: i64,
    done: bool,
    _marker: PhantomData<V>,
}

impl<V: FromLua> Iterator for TableSequence<'_, V> {
    type Item = Result<V>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let idx = self.index;
        self.index += 1;
        match self.table.get::<i64, Value>(idx) {
            Ok(Value::Nil) => {
                self.done = true;
                None
            }
            Ok(val) => {
                let lua_handle = self.table.lua_handle();
                Some(V::from_lua(val, &lua_handle))
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

// --- Function ------------------------------------------------------------------------------------

/// Handle to a Lua or Rust function.
#[derive(Clone)]
pub struct Function {
    handle: Arc<HandleRef>,
}

impl Function {
    pub(crate) fn from_handle(handle: Arc<HandleRef>) -> Self {
        Self { handle }
    }

    pub(crate) fn handle(&self) -> &HandleRef {
        &self.handle
    }

    fn lua_handle(&self) -> Lua {
        Lua::from_inner(Arc::clone(&self.handle.inner))
    }

    /// Calls this function with `args` and converts the return values to `R`.
    pub fn call<R: FromLuaMulti>(&self, args: impl IntoLuaMulti) -> Result<R> {
        let lua_handle = self.lua_handle();
        let mv = args.into_lua_multi(&lua_handle)?;
        let mut raw_args = Vec::with_capacity(mv.len());
        for v in &mv {
            raw_args.push(self.handle.inner.to_luagee_value(v)?);
        }
        let func_val = self.handle.value;
        let results = self.handle.inner.with_lua_reentrant(|lua| {
            let raw_out = lua.call(func_val, &raw_args)?;
            let mut out = MultiValue::with_capacity(raw_out.len());
            for raw in raw_out {
                out.push_back(self.handle.inner.from_luagee_value(lua, raw)?);
            }
            Ok(out)
        })?;
        R::from_lua_multi(results, &lua_handle)
    }

    /// Returns this Lua function's environment table, or `None` for native/Rust functions.
    #[must_use]
    pub fn environment(&self) -> Option<Table> {
        let func_val = self.handle.value;
        self.handle
            .inner
            .with_lua(|lua| {
                let Some(env) = lua.env(func_val) else {
                    return Ok(None);
                };
                let val = self
                    .handle
                    .inner
                    .from_luagee_value(lua, luagee::Value::Table(env))?;
                Ok(match val {
                    Value::Table(t) => Some(t),
                    _ => None,
                })
            })
            .ok()
            .flatten()
    }

    /// Sets this Lua function's environment table. Returns `Ok(true)` for Lua functions and
    /// `Ok(false)` for native/Rust functions.
    pub fn set_environment(&self, table: Table) -> Result<bool> {
        if !Arc::ptr_eq(&table.handle.inner, &self.handle.inner) {
            return Err(Error::RuntimeError(
                "environment table belongs to a different Lua state".to_owned(),
            ));
        }
        let func_val = self.handle.value;
        let env_id = table.table_id();
        self.handle.inner.with_lua(|lua| {
            if lua.in_callback() {
                lua.vm()
                    .set_fenv(func_val, env_id)
                    .map_err(|e| Error::from_lua_error(lua.vm_ref(), e))
            } else {
                Ok(lua.with_host_op(|vm| vm.set_fenv(func_val, env_id))?)
            }
        })
    }
}

impl PartialEq for Function {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.handle.inner, &other.handle.inner)
            && self.handle.value == other.handle.value
    }
}

impl fmt::Debug for Function {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Function").field(&self.handle.value).finish()
    }
}

// --- Thread --------------------------------------------------------------------------------------

/// Execution status of a Lua coroutine [`Thread`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
    /// Fresh or yielded; ready to be resumed.
    Resumable,
    /// Currently running (or waiting on a child coroutine it resumed).
    Running,
    /// Finished normally.
    Finished,
    /// Terminated with an uncaught error or sandbox limit.
    Error,
}

/// Handle to a Lua coroutine thread.
#[derive(Clone)]
pub struct Thread {
    handle: Arc<HandleRef>,
}

impl Thread {
    pub(crate) fn from_handle(handle: Arc<HandleRef>) -> Self {
        Self { handle }
    }

    pub(crate) fn handle(&self) -> &HandleRef {
        &self.handle
    }

    fn thread_id(&self) -> ThreadId {
        match self.handle.value {
            luagee::Value::Thread(id) => id,
            _ => unreachable!("Thread handle always wraps luagee::Value::Thread"),
        }
    }

    fn lua_handle(&self) -> Lua {
        Lua::from_inner(Arc::clone(&self.handle.inner))
    }

    /// Resumes this coroutine with `args`, returning its yielded or returned values.
    pub fn resume<R: FromLuaMulti>(&self, args: impl IntoLuaMulti) -> Result<R> {
        let lua_handle = self.lua_handle();
        let mv = args.into_lua_multi(&lua_handle)?;
        let mut raw_args = Vec::with_capacity(mv.len());
        for v in &mv {
            raw_args.push(self.handle.inner.to_luagee_value(v)?);
        }
        let tid = self.thread_id();
        let results = self.handle.inner.with_lua_reentrant(|lua| {
            match lua.vm_ref().thread_status(tid) {
                Some(ThreadStatusKind::Fresh | ThreadStatusKind::Suspended) => {}
                _ => return Err(Error::CoroutineUnresumable),
            }
            match lua.resume_thread(tid, None, &raw_args).0? {
                ResumeOutcome::Yielded(raw_out) | ResumeOutcome::Returned(raw_out) => {
                    let mut out = MultiValue::with_capacity(raw_out.len());
                    for raw in raw_out {
                        out.push_back(self.handle.inner.from_luagee_value(lua, raw)?);
                    }
                    Ok(out)
                }
                ResumeOutcome::Error(err_val) => {
                    let msg = match err_val {
                        luagee::Value::String(_) => lua
                            .bytes(err_val)
                            .map(|b| String::from_utf8_lossy(b).into_owned())
                            .unwrap_or_else(|| "(error object is a string value)".to_owned()),
                        luagee::Value::Number(n) => luagee::number::format(n),
                        luagee::Value::Nil => "nil".to_owned(),
                        other => format!("(error object is a {} value)", other.type_name()),
                    };
                    Err(Error::RuntimeError(msg))
                }
            }
        })?;
        R::from_lua_multi(results, &lua_handle)
    }

    /// Returns the current [`ThreadStatus`] of this coroutine.
    #[must_use]
    pub fn status(&self) -> ThreadStatus {
        let tid = self.thread_id();
        self.handle
            .inner
            .with_lua(|lua| {
                Ok(match lua.vm_ref().thread_status(tid) {
                    Some(ThreadStatusKind::Fresh | ThreadStatusKind::Suspended) => {
                        ThreadStatus::Resumable
                    }
                    Some(ThreadStatusKind::Running | ThreadStatusKind::Normal) => {
                        ThreadStatus::Running
                    }
                    Some(ThreadStatusKind::Dead) => ThreadStatus::Finished,
                    Some(ThreadStatusKind::Error) | None => ThreadStatus::Error,
                })
            })
            .unwrap_or(ThreadStatus::Error)
    }
}

impl PartialEq for Thread {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.handle.inner, &other.handle.inner)
            && self.handle.value == other.handle.value
    }
}

impl fmt::Debug for Thread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Thread").field(&self.thread_id()).finish()
    }
}

// --- RegistryKey ---------------------------------------------------------------------------------

/// Owned key pinning an arbitrary Lua value in the interpreter's internal registry.
///
/// Automatically unpins the value on [`Drop`] (or immediately via [`Lua::remove_registry_value`]).
pub struct RegistryKey {
    handle: Arc<HandleRef>,
}

impl RegistryKey {
    pub(crate) fn from_handle(handle: Arc<HandleRef>) -> Self {
        Self { handle }
    }

    pub(crate) fn handle(&self) -> &HandleRef {
        &self.handle
    }
}

impl fmt::Debug for RegistryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryKey")
            .field("active", &self.handle.has_slot())
            .finish()
    }
}

// --- AppData guards ------------------------------------------------------------------------------

/// Shared borrow guard for host application data stored via [`Lua::set_app_data`].
pub struct AppDataRef<'a, T: Any + 'static> {
    guard: RwLockReadGuard<'a, AppDataMap>,
    _marker: PhantomData<&'a T>,
}

impl<'a, T: Any + 'static> AppDataRef<'a, T> {
    pub(crate) fn new(guard: RwLockReadGuard<'a, AppDataMap>) -> Option<Self> {
        guard
            .get(&TypeId::of::<T>())
            .and_then(|v| v.downcast_ref::<T>())?;
        Some(Self {
            guard,
            _marker: PhantomData,
        })
    }
}

impl<T: Any + 'static> Deref for AppDataRef<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.guard
            .get(&TypeId::of::<T>())
            .and_then(|v| v.downcast_ref::<T>())
            .expect("app_data type verified on guard construction")
    }
}

impl<T: Any + fmt::Debug + 'static> fmt::Debug for AppDataRef<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Exclusive mutable borrow guard for host application data stored via [`Lua::set_app_data`].
pub struct AppDataRefMut<'a, T: Any + 'static> {
    guard: RwLockWriteGuard<'a, AppDataMap>,
    _marker: PhantomData<&'a mut T>,
}

impl<'a, T: Any + 'static> AppDataRefMut<'a, T> {
    pub(crate) fn new(guard: RwLockWriteGuard<'a, AppDataMap>) -> Option<Self> {
        guard
            .get(&TypeId::of::<T>())
            .and_then(|v| v.downcast_ref::<T>())?;
        Some(Self {
            guard,
            _marker: PhantomData,
        })
    }
}

impl<T: Any + 'static> Deref for AppDataRefMut<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.guard
            .get(&TypeId::of::<T>())
            .and_then(|v| v.downcast_ref::<T>())
            .expect("app_data type verified on guard construction")
    }
}

impl<T: Any + 'static> DerefMut for AppDataRefMut<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard
            .get_mut(&TypeId::of::<T>())
            .and_then(|v| v.downcast_mut::<T>())
            .expect("app_data type verified on guard construction")
    }
}

impl<T: Any + fmt::Debug + 'static> fmt::Debug for AppDataRefMut<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}
