//! Typed Rust userdata (`UserData`, `AnyUserData`, `UserDataMethods`, `UserDataFields`, `MetaMethod`).

use std::any::Any;
use std::any::TypeId;
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;
use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
use std::sync::TryLockError;

use luagee::TableId;

use crate::Error;
use crate::FromLua;
use crate::FromLuaMulti;
use crate::Function;
use crate::IntoLua;
use crate::IntoLuaMulti;
use crate::Lua;
use crate::MultiValue;
use crate::Result;
use crate::Table;
use crate::Value;
use crate::state::HandleRef;

/// Standard Lua 5.1 metamethods supported on [`UserData`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MetaMethod {
    /// `__add` (`a + b`)
    Add,
    /// `__sub` (`a - b`)
    Sub,
    /// `__mul` (`a * b`)
    Mul,
    /// `__div` (`a / b`)
    Div,
    /// `__mod` (`a % b`)
    Mod,
    /// `__pow` (`a ^ b`)
    Pow,
    /// `__unm` (`-a`)
    Unm,
    /// `__concat` (`a .. b`)
    Concat,
    /// `__len` (`#a`)
    Len,
    /// `__eq` (`a == b`)
    Eq,
    /// `__lt` (`a < b`)
    Lt,
    /// `__le` (`a <= b`)
    Le,
    /// `__index` (`a[k]`)
    Index,
    /// `__newindex` (`a[k] = v`)
    NewIndex,
    /// `__call` (`a(...)`)
    Call,
    /// `__tostring` (`tostring(a)`)
    ToString,
    /// `__gc` (userdata garbage-collection finalizer)
    Gc,
}

impl MetaMethod {
    /// Returns the Lua metamethod field name (e.g. `"__add"`, `"__tostring"`, `"__gc"`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            MetaMethod::Add => "__add",
            MetaMethod::Sub => "__sub",
            MetaMethod::Mul => "__mul",
            MetaMethod::Div => "__div",
            MetaMethod::Mod => "__mod",
            MetaMethod::Pow => "__pow",
            MetaMethod::Unm => "__unm",
            MetaMethod::Concat => "__concat",
            MetaMethod::Len => "__len",
            MetaMethod::Eq => "__eq",
            MetaMethod::Lt => "__lt",
            MetaMethod::Le => "__le",
            MetaMethod::Index => "__index",
            MetaMethod::NewIndex => "__newindex",
            MetaMethod::Call => "__call",
            MetaMethod::ToString => "__tostring",
            MetaMethod::Gc => "__gc",
        }
    }
}

impl From<MetaMethod> for &'static str {
    fn from(meta: MetaMethod) -> Self {
        meta.name()
    }
}

impl AsRef<str> for MetaMethod {
    fn as_ref(&self) -> &str {
        self.name()
    }
}

impl fmt::Display for MetaMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Handle to a Rust userdata value managed by Lua.
#[derive(Clone)]
pub struct AnyUserData {
    handle: Arc<HandleRef>,
    payload: Arc<dyn Any + Send + Sync>,
}

impl AnyUserData {
    pub(crate) fn from_parts(handle: Arc<HandleRef>, payload: Arc<dyn Any + Send + Sync>) -> Self {
        Self { handle, payload }
    }

    pub(crate) fn handle(&self) -> &HandleRef {
        &self.handle
    }

    /// Returns `true` if this userdata holds a value of Rust type `T`.
    #[must_use]
    pub fn is<T: 'static>(&self) -> bool {
        self.payload.is::<RwLock<Option<T>>>()
    }

    /// Immutably borrows the inner value of type `T`.
    ///
    /// Multiple shared borrows may coexist (enabling operations like `v + v` or `v == v`).
    /// Returns [`Error::UserDataTypeMismatch`], [`Error::UserDataBorrowError`], or
    /// [`Error::UserDataDestructed`] on mismatch, conflicting mutable borrow, or taken value.
    pub fn borrow<T: 'static>(&self) -> Result<UserDataRef<'_, T>> {
        let lock = self
            .payload
            .downcast_ref::<RwLock<Option<T>>>()
            .ok_or(Error::UserDataTypeMismatch)?;
        let guard = match lock.try_read() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return Err(Error::UserDataBorrowError),
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
        };
        if guard.is_none() {
            return Err(Error::UserDataDestructed);
        }
        Ok(UserDataRef { guard })
    }

    /// Mutably borrows the inner value of type `T`.
    ///
    /// Never blocks or deadlocks: returns [`Error::UserDataBorrowMutError`] if already borrowed.
    pub fn borrow_mut<T: 'static>(&self) -> Result<UserDataRefMut<'_, T>> {
        let lock = self
            .payload
            .downcast_ref::<RwLock<Option<T>>>()
            .ok_or(Error::UserDataTypeMismatch)?;
        let guard = match lock.try_write() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return Err(Error::UserDataBorrowMutError),
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
        };
        if guard.is_none() {
            return Err(Error::UserDataDestructed);
        }
        Ok(UserDataRefMut { guard })
    }

    /// Moves the inner value of type `T` out of this userdata, leaving it destructed.
    pub fn take<T: 'static>(&self) -> Result<T> {
        let lock = self
            .payload
            .downcast_ref::<RwLock<Option<T>>>()
            .ok_or(Error::UserDataTypeMismatch)?;
        let mut guard = match lock.try_write() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return Err(Error::UserDataBorrowMutError),
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
        };
        guard.take().ok_or(Error::UserDataDestructed)
    }

    /// Returns this userdata's metatable, if any.
    #[must_use]
    pub fn metatable(&self) -> Option<Table> {
        let ud_val = self.handle.value;
        self.handle
            .inner
            .with_lua(|lua| {
                let Some(mt) = lua.vm_ref().get_metatable(ud_val) else {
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

    /// Returns `true` if both handles refer to the exact same underlying Lua userdata object.
    #[must_use]
    pub fn equals(&self, other: &AnyUserData) -> bool {
        Arc::ptr_eq(&self.handle.inner, &other.handle.inner)
            && self.handle.value == other.handle.value
    }
}

impl PartialEq for AnyUserData {
    fn eq(&self, other: &Self) -> bool {
        self.equals(other)
    }
}

impl fmt::Debug for AnyUserData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AnyUserData")
            .field(&self.handle.value)
            .finish()
    }
}

/// Shared borrow guard for a [`UserData`] value.
pub struct UserDataRef<'a, T> {
    guard: RwLockReadGuard<'a, Option<T>>,
}

impl<T> Deref for UserDataRef<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.guard
            .as_ref()
            .expect("UserDataRef verified non-destructed on construction")
    }
}

impl<T: fmt::Debug> fmt::Debug for UserDataRef<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Exclusive mutable borrow guard for a [`UserData`] value.
pub struct UserDataRefMut<'a, T> {
    guard: RwLockWriteGuard<'a, Option<T>>,
}

impl<T> Deref for UserDataRefMut<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.guard
            .as_ref()
            .expect("UserDataRefMut verified non-destructed on construction")
    }
}

impl<T> DerefMut for UserDataRefMut<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard
            .as_mut()
            .expect("UserDataRefMut verified non-destructed on construction")
    }
}

impl<T: fmt::Debug> fmt::Debug for UserDataRefMut<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Trait implemented by Rust types exposed to Lua via [`Lua::create_userdata`].
pub trait UserData: Sized + Send + Sync + 'static {
    /// Registers static fields, property getters/setters, and meta fields.
    fn add_fields<F: UserDataFields<Self>>(_fields: &mut F) {}

    /// Registers methods, functions, and metamethods.
    fn add_methods<M: UserDataMethods<Self>>(_methods: &mut M) {}
}

/// Registrar for fields and property getters/setters on a [`UserData`] type `T`.
pub trait UserDataFields<T> {
    /// Registers a static field value accessible as `ud.<name>`.
    fn add_field<V: IntoLua + 'static>(&mut self, name: impl ToString, value: V);

    /// Registers a dynamic getter method `|lua, this: &T| -> Result<R>` for `ud.<name>`.
    fn add_field_method_get<M, R>(&mut self, name: impl ToString, method: M)
    where
        M: Fn(&Lua, &T) -> Result<R> + Send + Sync + 'static,
        R: IntoLua;

    /// Registers a dynamic setter method `|lua, this: &mut T, val: A| -> Result<()>` for `ud.<name> = val`.
    fn add_field_method_set<M, A>(&mut self, name: impl ToString, method: M)
    where
        M: FnMut(&Lua, &mut T, A) -> Result<()> + Send + 'static,
        A: FromLua;

    /// Registers a dynamic getter function receiving `AnyUserData` for `ud.<name>`.
    fn add_field_function_get<F, R>(&mut self, name: impl ToString, function: F)
    where
        F: Fn(&Lua, AnyUserData) -> Result<R> + Send + Sync + 'static,
        R: IntoLua;

    /// Registers a dynamic setter function receiving `(AnyUserData, A)` for `ud.<name> = val`.
    fn add_field_function_set<F, A>(&mut self, name: impl ToString, function: F)
    where
        F: FnMut(&Lua, AnyUserData, A) -> Result<()> + Send + 'static,
        A: FromLua;

    /// Registers a static metatable field (e.g. `MetaMethod::ToString` or custom value).
    fn add_meta_field<V: IntoLua + 'static>(&mut self, meta: impl Into<MetaMethod>, value: V);

    /// Registers a metatable field produced lazily using `&Lua`.
    fn add_meta_field_with<F, R>(&mut self, meta: impl Into<MetaMethod>, f: F)
    where
        F: FnOnce(&Lua) -> Result<R> + 'static,
        R: IntoLua;
}

/// Registrar for methods, functions, and metamethods on a [`UserData`] type `T`.
pub trait UserDataMethods<T> {
    /// Registers an immutable method `ud:name(...)`.
    fn add_method<M, A, R>(&mut self, name: impl ToString, method: M)
    where
        M: Fn(&Lua, &T, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;

    /// Registers a mutable method `ud:name(...)`.
    fn add_method_mut<M, A, R>(&mut self, name: impl ToString, method: M)
    where
        M: FnMut(&Lua, &mut T, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;

    /// Registers a plain function on the type's method table (`ud.name(...)` / `ud:name(...)`).
    fn add_function<F, A, R>(&mut self, name: impl ToString, function: F)
    where
        F: Fn(&Lua, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;

    /// Registers a mutable plain function on the type's method table.
    fn add_function_mut<F, A, R>(&mut self, name: impl ToString, function: F)
    where
        F: FnMut(&Lua, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;

    /// Registers an immutable metamethod receiving `(&Lua, &T, A)`.
    fn add_meta_method<M, A, R>(&mut self, meta: impl Into<MetaMethod>, method: M)
    where
        M: Fn(&Lua, &T, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;

    /// Registers a mutable metamethod receiving `(&Lua, &mut T, A)`.
    fn add_meta_method_mut<M, A, R>(&mut self, meta: impl Into<MetaMethod>, method: M)
    where
        M: FnMut(&Lua, &mut T, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;

    /// Registers a metamethod receiving raw arguments `(&Lua, A)` (useful for binary ops like `2 * vec`).
    fn add_meta_function<F, A, R>(&mut self, meta: impl Into<MetaMethod>, function: F)
    where
        F: Fn(&Lua, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;

    /// Registers a mutable metamethod receiving raw arguments `(&Lua, A)`.
    fn add_meta_function_mut<F, A, R>(&mut self, meta: impl Into<MetaMethod>, function: F)
    where
        F: FnMut(&Lua, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti;
}

type CallbackBox = Arc<dyn Fn(&Lua, MultiValue) -> Result<MultiValue> + Send + Sync>;
type FieldGetterBox = Arc<dyn Fn(&Lua, AnyUserData) -> Result<Value> + Send + Sync>;
type FieldSetterBox = Arc<dyn Fn(&Lua, AnyUserData, Value) -> Result<()> + Send + Sync>;
type ValueBuilderBox = Box<dyn FnOnce(&Lua) -> Result<Value>>;

pub(crate) struct UserDataRegistry<T> {
    fields: BTreeMap<String, ValueBuilderBox>,
    field_getters: BTreeMap<String, FieldGetterBox>,
    field_setters: BTreeMap<String, FieldSetterBox>,
    methods: BTreeMap<String, CallbackBox>,
    meta_fields: BTreeMap<MetaMethod, ValueBuilderBox>,
    meta_methods: BTreeMap<MetaMethod, CallbackBox>,
    _marker: PhantomData<T>,
}

impl<T: UserData> UserDataRegistry<T> {
    fn new() -> Self {
        Self {
            fields: BTreeMap::new(),
            field_getters: BTreeMap::new(),
            field_setters: BTreeMap::new(),
            methods: BTreeMap::new(),
            meta_fields: BTreeMap::new(),
            meta_methods: BTreeMap::new(),
            _marker: PhantomData,
        }
    }

    pub(crate) fn build_metatable(lua: &Lua) -> Result<TableId> {
        let type_id = TypeId::of::<T>();
        if let Some(existing) = lua.inner().cached_userdata_meta(type_id) {
            return Ok(existing);
        }

        let mut reg = Self::new();
        T::add_fields(&mut reg);
        T::add_methods(&mut reg);

        let mt = lua.create_table()?;
        mt.raw_set("__metatable", false)?;

        // Build methods + static fields lookup table.
        let methods_table = lua.create_table()?;
        for (name, builder) in reg.fields {
            let val = builder(lua)?;
            methods_table.raw_set(name, val)?;
        }
        for (name, cb) in reg.methods {
            let func = lua.create_raw_function("userdata_method", move |l, mv| cb(l, mv))?;
            methods_table.raw_set(name, func)?;
        }

        // Install meta fields and explicit metamethods (except Index/NewIndex handled below).
        let custom_index = reg.meta_methods.remove(&MetaMethod::Index);
        let custom_newindex = reg.meta_methods.remove(&MetaMethod::NewIndex);
        let custom_index_field = reg.meta_fields.remove(&MetaMethod::Index);
        let custom_newindex_field = reg.meta_fields.remove(&MetaMethod::NewIndex);

        for (meta, builder) in reg.meta_fields {
            let val = builder(lua)?;
            mt.raw_set(meta.name(), val)?;
        }
        for (meta, cb) in reg.meta_methods {
            let func = lua.create_raw_function(meta.name(), move |l, mv| cb(l, mv))?;
            mt.raw_set(meta.name(), func)?;
        }

        // Collect any auxiliary Lua values referenced by `__index`/`__newindex` closures so they can be
        // pinned inside `luagee` and captured only by `Copy` handle IDs (never `Arc<LuaInner>`, which would
        // form a reference cycle preventing the VM from being dropped).
        let mut extra_pins: Vec<luagee::Value> = Vec::new();
        let mut keep_alive: Vec<Value> = Vec::new();

        // Configure `__index`.
        if reg.field_getters.is_empty() && custom_index.is_none() && custom_index_field.is_none() {
            mt.raw_set("__index", methods_table)?;
        } else {
            let getters = Arc::new(reg.field_getters);
            let methods_id = methods_table.table_id();
            extra_pins.push(luagee::Value::Table(methods_id));
            keep_alive.push(Value::Table(methods_table));
            let fallback_raw = match custom_index_field {
                Some(builder) => {
                    let fb = builder(lua)?;
                    let raw = lua.inner().to_luagee_value(&fb)?;
                    extra_pins.push(raw);
                    keep_alive.push(fb);
                    Some(raw)
                }
                None => None,
            };
            let custom_index_fn = custom_index;
            let index_fn = lua.create_raw_function("__index", move |l, mut args| {
                let ud_val = args.pop_front().unwrap_or(Value::Nil);
                let key = args.pop_front().unwrap_or(Value::Nil);
                if let Value::String(ref key_str) = key {
                    if let Ok(key_name) = key_str.to_str() {
                        if let Some(getter) = getters.get(key_name) {
                            let ud = AnyUserData::from_lua(ud_val, l)?;
                            let out = getter(l, ud)?;
                            let mut mv = MultiValue::with_capacity(1);
                            mv.push_back(out);
                            return Ok(mv);
                        }
                    }
                }
                let raw_key = l.inner().to_luagee_value(&key)?;
                let method = l.inner().with_lua(|raw_lua| {
                    let raw = if raw_lua.in_callback() {
                        raw_lua
                            .vm()
                            .raw_get(methods_id, raw_key)
                            .map_err(|e| Error::from_lua_error(raw_lua.vm_ref(), e))?
                    } else {
                        raw_lua.raw_get_unmetered(methods_id, raw_key)?
                    };
                    l.inner().from_luagee_value(raw_lua, raw)
                })?;
                if !method.is_nil() {
                    let mut mv = MultiValue::with_capacity(1);
                    mv.push_back(method);
                    return Ok(mv);
                }
                if let Some(ref custom) = custom_index_fn {
                    let mut call_args = MultiValue::with_capacity(2);
                    call_args.push_back(ud_val);
                    call_args.push_back(key);
                    return custom(l, call_args);
                }
                if let Some(fb_raw) = fallback_raw {
                    let fallback = l
                        .inner()
                        .with_lua(|raw_lua| l.inner().from_luagee_value(raw_lua, fb_raw))?;
                    match fallback {
                        Value::Table(t) => {
                            let v: Value = t.get(key)?;
                            let mut mv = MultiValue::with_capacity(1);
                            mv.push_back(v);
                            return Ok(mv);
                        }
                        Value::Function(f) => {
                            return f.call::<MultiValue>((ud_val, key));
                        }
                        _ => {}
                    }
                }
                let mut mv = MultiValue::with_capacity(1);
                mv.push_back(Value::Nil);
                Ok(mv)
            })?;
            mt.raw_set("__index", index_fn)?;
        }

        // Configure `__newindex`.
        if !reg.field_setters.is_empty()
            || custom_newindex.is_some()
            || custom_newindex_field.is_some()
        {
            let setters = Arc::new(reg.field_setters);
            let fallback_raw = match custom_newindex_field {
                Some(builder) => {
                    let fb = builder(lua)?;
                    let raw = lua.inner().to_luagee_value(&fb)?;
                    extra_pins.push(raw);
                    keep_alive.push(fb);
                    Some(raw)
                }
                None => None,
            };
            let custom_newindex_fn = custom_newindex;
            let newindex_fn = lua.create_raw_function("__newindex", move |l, mut args| {
                let ud_val = args.pop_front().unwrap_or(Value::Nil);
                let key = args.pop_front().unwrap_or(Value::Nil);
                let val = args.pop_front().unwrap_or(Value::Nil);
                if let Value::String(ref key_str) = key {
                    if let Ok(key_name) = key_str.to_str() {
                        if let Some(setter) = setters.get(key_name) {
                            let ud = AnyUserData::from_lua(ud_val, l)?;
                            setter(l, ud, val)?;
                            return Ok(MultiValue::new());
                        }
                    }
                }
                if let Some(ref custom) = custom_newindex_fn {
                    let mut call_args = MultiValue::with_capacity(3);
                    call_args.push_back(ud_val);
                    call_args.push_back(key);
                    call_args.push_back(val);
                    return custom(l, call_args);
                }
                if let Some(fb_raw) = fallback_raw {
                    let fallback = l
                        .inner()
                        .with_lua(|raw_lua| l.inner().from_luagee_value(raw_lua, fb_raw))?;
                    match fallback {
                        Value::Table(t) => {
                            t.set(key, val)?;
                            return Ok(MultiValue::new());
                        }
                        Value::Function(f) => {
                            let _: () = f.call((ud_val, key, val))?;
                            return Ok(MultiValue::new());
                        }
                        _ => {}
                    }
                }
                Err(Error::RuntimeError(format!(
                    "attempt to set unknown userdata field '{key}'"
                )))
            })?;
            mt.raw_set("__newindex", newindex_fn)?;
        }

        let mt_id = mt.table_id();
        lua.inner().with_lua(|raw_lua| {
            raw_lua.pin(luagee::Value::Table(mt_id))?;
            for pin_val in &extra_pins {
                raw_lua.pin(*pin_val)?;
            }
            Ok(())
        })?;
        drop(keep_alive);
        lua.inner().cache_userdata_meta(type_id, mt_id);
        Ok(mt_id)
    }
}

fn wrap_method<T, M, A, R>(method: M) -> CallbackBox
where
    T: UserData,
    M: Fn(&Lua, &T, A) -> Result<R> + Send + Sync + 'static,
    A: FromLuaMulti,
    R: IntoLuaMulti,
{
    Arc::new(move |lua, mut args| {
        let this_val = args.pop_front().unwrap_or(Value::Nil);
        let ud = AnyUserData::from_lua(this_val, lua)?;
        let parsed = A::from_lua_multi(args, lua)?;
        let res = {
            let borrowed = ud.borrow::<T>()?;
            method(lua, &borrowed, parsed)?
        };
        res.into_lua_multi(lua)
    })
}

fn wrap_method_mut<T, M, A, R>(method: M) -> CallbackBox
where
    T: UserData,
    M: FnMut(&Lua, &mut T, A) -> Result<R> + Send + 'static,
    A: FromLuaMulti,
    R: IntoLuaMulti,
{
    let method = Mutex::new(method);
    Arc::new(move |lua, mut args| {
        let this_val = args.pop_front().unwrap_or(Value::Nil);
        let ud = AnyUserData::from_lua(this_val, lua)?;
        let parsed = A::from_lua_multi(args, lua)?;
        let res = {
            let mut borrowed = ud.borrow_mut::<T>()?;
            let mut guard = match method.try_lock() {
                Ok(g) => g,
                Err(TryLockError::WouldBlock) => {
                    return Err(Error::RuntimeError(
                        "mutable userdata method called recursively".to_owned(),
                    ));
                }
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
            };
            (*guard)(lua, &mut borrowed, parsed)?
        };
        res.into_lua_multi(lua)
    })
}

fn wrap_function<F, A, R>(function: F) -> CallbackBox
where
    F: Fn(&Lua, A) -> Result<R> + Send + Sync + 'static,
    A: FromLuaMulti,
    R: IntoLuaMulti,
{
    Arc::new(move |lua, args| {
        let parsed = A::from_lua_multi(args, lua)?;
        let res = function(lua, parsed)?;
        res.into_lua_multi(lua)
    })
}

fn wrap_function_mut<F, A, R>(function: F) -> CallbackBox
where
    F: FnMut(&Lua, A) -> Result<R> + Send + 'static,
    A: FromLuaMulti,
    R: IntoLuaMulti,
{
    let function = Mutex::new(function);
    Arc::new(move |lua, args| {
        let parsed = A::from_lua_multi(args, lua)?;
        let res = {
            let mut guard = match function.try_lock() {
                Ok(g) => g,
                Err(TryLockError::WouldBlock) => {
                    return Err(Error::RuntimeError(
                        "mutable userdata function called recursively".to_owned(),
                    ));
                }
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
            };
            (*guard)(lua, parsed)?
        };
        res.into_lua_multi(lua)
    })
}

impl<T: UserData> UserDataFields<T> for UserDataRegistry<T> {
    fn add_field<V: IntoLua + 'static>(&mut self, name: impl ToString, value: V) {
        self.fields
            .insert(name.to_string(), Box::new(move |lua| value.into_lua(lua)));
    }

    fn add_field_method_get<M, R>(&mut self, name: impl ToString, method: M)
    where
        M: Fn(&Lua, &T) -> Result<R> + Send + Sync + 'static,
        R: IntoLua,
    {
        self.field_getters.insert(
            name.to_string(),
            Arc::new(move |lua, ud| {
                let val = {
                    let borrowed = ud.borrow::<T>()?;
                    method(lua, &borrowed)?
                };
                val.into_lua(lua)
            }),
        );
    }

    fn add_field_method_set<M, A>(&mut self, name: impl ToString, method: M)
    where
        M: FnMut(&Lua, &mut T, A) -> Result<()> + Send + 'static,
        A: FromLua,
    {
        let method = Mutex::new(method);
        self.field_setters.insert(
            name.to_string(),
            Arc::new(move |lua, ud, value| {
                let parsed = A::from_lua(value, lua)?;
                let mut borrowed = ud.borrow_mut::<T>()?;
                let mut guard = match method.try_lock() {
                    Ok(g) => g,
                    Err(TryLockError::WouldBlock) => {
                        return Err(Error::RuntimeError(
                            "mutable field setter called recursively".to_owned(),
                        ));
                    }
                    Err(TryLockError::Poisoned(p)) => p.into_inner(),
                };
                (*guard)(lua, &mut borrowed, parsed)
            }),
        );
    }

    fn add_field_function_get<F, R>(&mut self, name: impl ToString, function: F)
    where
        F: Fn(&Lua, AnyUserData) -> Result<R> + Send + Sync + 'static,
        R: IntoLua,
    {
        self.field_getters.insert(
            name.to_string(),
            Arc::new(move |lua, ud| {
                let val = function(lua, ud)?;
                val.into_lua(lua)
            }),
        );
    }

    fn add_field_function_set<F, A>(&mut self, name: impl ToString, function: F)
    where
        F: FnMut(&Lua, AnyUserData, A) -> Result<()> + Send + 'static,
        A: FromLua,
    {
        let function = Mutex::new(function);
        self.field_setters.insert(
            name.to_string(),
            Arc::new(move |lua, ud, value| {
                let parsed = A::from_lua(value, lua)?;
                let mut guard = match function.try_lock() {
                    Ok(g) => g,
                    Err(TryLockError::WouldBlock) => {
                        return Err(Error::RuntimeError(
                            "mutable field setter called recursively".to_owned(),
                        ));
                    }
                    Err(TryLockError::Poisoned(p)) => p.into_inner(),
                };
                (*guard)(lua, ud, parsed)
            }),
        );
    }

    fn add_meta_field<V: IntoLua + 'static>(&mut self, meta: impl Into<MetaMethod>, value: V) {
        self.meta_fields
            .insert(meta.into(), Box::new(move |lua| value.into_lua(lua)));
    }

    fn add_meta_field_with<F, R>(&mut self, meta: impl Into<MetaMethod>, f: F)
    where
        F: FnOnce(&Lua) -> Result<R> + 'static,
        R: IntoLua,
    {
        self.meta_fields
            .insert(meta.into(), Box::new(move |lua| f(lua)?.into_lua(lua)));
    }
}

impl<T: UserData> UserDataMethods<T> for UserDataRegistry<T> {
    fn add_method<M, A, R>(&mut self, name: impl ToString, method: M)
    where
        M: Fn(&Lua, &T, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.methods.insert(name.to_string(), wrap_method(method));
    }

    fn add_method_mut<M, A, R>(&mut self, name: impl ToString, method: M)
    where
        M: FnMut(&Lua, &mut T, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.methods
            .insert(name.to_string(), wrap_method_mut(method));
    }

    fn add_function<F, A, R>(&mut self, name: impl ToString, function: F)
    where
        F: Fn(&Lua, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.methods
            .insert(name.to_string(), wrap_function(function));
    }

    fn add_function_mut<F, A, R>(&mut self, name: impl ToString, function: F)
    where
        F: FnMut(&Lua, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.methods
            .insert(name.to_string(), wrap_function_mut(function));
    }

    fn add_meta_method<M, A, R>(&mut self, meta: impl Into<MetaMethod>, method: M)
    where
        M: Fn(&Lua, &T, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.meta_methods.insert(meta.into(), wrap_method(method));
    }

    fn add_meta_method_mut<M, A, R>(&mut self, meta: impl Into<MetaMethod>, method: M)
    where
        M: FnMut(&Lua, &mut T, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.meta_methods
            .insert(meta.into(), wrap_method_mut(method));
    }

    fn add_meta_function<F, A, R>(&mut self, meta: impl Into<MetaMethod>, function: F)
    where
        F: Fn(&Lua, A) -> Result<R> + Send + Sync + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.meta_methods
            .insert(meta.into(), wrap_function(function));
    }

    fn add_meta_function_mut<F, A, R>(&mut self, meta: impl Into<MetaMethod>, function: F)
    where
        F: FnMut(&Lua, A) -> Result<R> + Send + 'static,
        A: FromLuaMulti,
        R: IntoLuaMulti,
    {
        self.meta_methods
            .insert(meta.into(), wrap_function_mut(function));
    }
}

// Keep `Function` import used for `add_meta_field` fallback typing.
const _: fn(&Function) = |_| {};
