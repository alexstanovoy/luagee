//! `FromLua`, `IntoLua`, `FromLuaMulti`, and `IntoLuaMulti` conversion traits and implementations.

use std::borrow::Cow;
use std::collections::BTreeMap;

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
use crate::Variadic;

/// Converts a single Lua [`Value`] into a Rust type.
pub trait FromLua: Sized {
    /// Performs the conversion from a Lua value.
    fn from_lua(value: Value, lua: &Lua) -> Result<Self>;
}

/// Converts a Rust type into a single Lua [`Value`].
pub trait IntoLua {
    /// Performs the conversion into a Lua value.
    fn into_lua(self, lua: &Lua) -> Result<Value>;
}

/// Converts a sequence of Lua values ([`MultiValue`]) into a Rust type (used for callback args and eval results).
pub trait FromLuaMulti: Sized {
    /// Performs the conversion from multiple Lua values.
    fn from_lua_multi(values: MultiValue, lua: &Lua) -> Result<Self>;
}

/// Converts a Rust type into a sequence of Lua values ([`MultiValue`]) (used for call args and callback returns).
pub trait IntoLuaMulti {
    /// Performs the conversion into multiple Lua values.
    fn into_lua_multi(self, lua: &Lua) -> Result<MultiValue>;
}

/// Exact `f64` -> `i64` conversion without float arithmetic (handles `-0.0`, `NaN`, `±inf`, and `+2^63`).
pub(crate) fn f64_to_i64_exact(n: f64) -> Option<i64> {
    if !n.is_finite() {
        return None;
    }
    const MIN_F64: f64 = -9_223_372_036_854_775_808.0; // -2^63 (exact in binary64)
    const MAX_EXCL_F64: f64 = 9_223_372_036_854_775_808.0; // +2^63 (exact in binary64)
    if !(MIN_F64..MAX_EXCL_F64).contains(&n) {
        return None;
    }
    let i = n as i64;
    if (i as f64) == n { Some(i) } else { None }
}

/// Exact `f64` -> `u64` conversion without float arithmetic (handles `NaN`, `±inf`, negative values, and `+2^64`).
pub(crate) fn f64_to_u64_exact(n: f64) -> Option<u64> {
    if !n.is_finite() {
        return None;
    }
    const MAX_EXCL_F64: f64 = 18_446_744_073_709_551_616.0; // +2^64 (exact in binary64)
    if !(0.0..MAX_EXCL_F64).contains(&n) {
        return None;
    }
    let u = n as u64;
    if (u as f64) == n { Some(u) } else { None }
}

// --- Value & handle identity conversions ---------------------------------------------------------

impl FromLua for Value {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        Ok(value)
    }
}

impl IntoLua for Value {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(self)
    }
}

impl FromLua for bool {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        Ok(value.is_truthy())
    }
}

impl IntoLua for bool {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::Boolean(self))
    }
}

impl FromLua for LuaString {
    fn from_lua(value: Value, lua: &Lua) -> Result<Self> {
        match value {
            Value::String(s) => Ok(s),
            Value::Integer(i) => lua.create_string(i.to_string()),
            Value::Number(n) => lua.create_string(luagee::number::format(n)),
            other => Err(Error::from_lua_conversion(
                other.type_name(),
                "LuaString",
                None,
            )),
        }
    }
}

impl IntoLua for LuaString {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::String(self))
    }
}

impl FromLua for String {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        match value {
            Value::String(s) => s.to_str().map(str::to_owned),
            Value::Integer(i) => Ok(i.to_string()),
            Value::Number(n) => Ok(luagee::number::format(n)),
            other => Err(Error::from_lua_conversion(
                other.type_name(),
                "String",
                None,
            )),
        }
    }
}

impl IntoLua for String {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_string(self.as_bytes()).map(Value::String)
    }
}

impl IntoLua for &str {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_string(self.as_bytes()).map(Value::String)
    }
}

impl IntoLua for &String {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_string(self.as_bytes()).map(Value::String)
    }
}

impl IntoLua for Cow<'_, str> {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_string(self.as_bytes()).map(Value::String)
    }
}

impl IntoLua for &[u8] {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_string(self).map(Value::String)
    }
}

impl FromLua for Table {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        match value {
            Value::Table(t) => Ok(t),
            other => Err(Error::from_lua_conversion(other.type_name(), "Table", None)),
        }
    }
}

impl IntoLua for Table {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::Table(self))
    }
}

impl FromLua for Function {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        match value {
            Value::Function(f) => Ok(f),
            other => Err(Error::from_lua_conversion(
                other.type_name(),
                "Function",
                None,
            )),
        }
    }
}

impl IntoLua for Function {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::Function(self))
    }
}

impl FromLua for Thread {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        match value {
            Value::Thread(t) => Ok(t),
            other => Err(Error::from_lua_conversion(
                other.type_name(),
                "Thread",
                None,
            )),
        }
    }
}

impl IntoLua for Thread {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::Thread(self))
    }
}

impl FromLua for AnyUserData {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        match value {
            Value::UserData(ud) => Ok(ud),
            other => Err(Error::from_lua_conversion(
                other.type_name(),
                "AnyUserData",
                None,
            )),
        }
    }
}

impl IntoLua for AnyUserData {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::UserData(self))
    }
}

// --- Numeric conversions -------------------------------------------------------------------------

fn value_to_i64(value: &Value, target: &'static str) -> Result<i64> {
    match value {
        Value::Integer(i) => Ok(*i),
        Value::Number(n) => f64_to_i64_exact(*n).ok_or_else(|| {
            Error::from_lua_conversion(
                "number",
                target,
                Some("number is not an exact integer in range".to_owned()),
            )
        }),
        Value::String(s) => {
            if let Ok(text) = s.to_str() {
                if let Ok(i) = text.trim().parse::<i64>() {
                    return Ok(i);
                }
            }
            if let Some(n) = luagee::number::parse(s.as_bytes()) {
                if let Some(i) = f64_to_i64_exact(n) {
                    return Ok(i);
                }
            }
            Err(Error::from_lua_conversion(
                "string",
                target,
                Some("failed to parse string as integer".to_owned()),
            ))
        }
        other => Err(Error::from_lua_conversion(other.type_name(), target, None)),
    }
}

fn value_to_u64(value: &Value, target: &'static str) -> Result<u64> {
    match value {
        Value::Integer(i) => u64::try_from(*i).map_err(|_| {
            Error::from_lua_conversion("integer", target, Some("out of range".to_owned()))
        }),
        Value::Number(n) => f64_to_u64_exact(*n).ok_or_else(|| {
            Error::from_lua_conversion(
                "number",
                target,
                Some("number is not an exact unsigned integer in range".to_owned()),
            )
        }),
        Value::String(s) => {
            if let Ok(text) = s.to_str() {
                if let Ok(u) = text.trim().parse::<u64>() {
                    return Ok(u);
                }
            }
            if let Some(n) = luagee::number::parse(s.as_bytes()) {
                if let Some(u) = f64_to_u64_exact(n) {
                    return Ok(u);
                }
            }
            Err(Error::from_lua_conversion(
                "string",
                target,
                Some("failed to parse string as integer".to_owned()),
            ))
        }
        other => Err(Error::from_lua_conversion(other.type_name(), target, None)),
    }
}

macro_rules! impl_signed_int {
    ($($ty:ty),* $(,)?) => {
        $(
            impl FromLua for $ty {
                fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
                    let i = value_to_i64(&value, stringify!($ty))?;
                    <$ty>::try_from(i).map_err(|_| {
                        Error::from_lua_conversion(
                            value.type_name(),
                            stringify!($ty),
                            Some("integer out of range".to_owned()),
                        )
                    })
                }
            }

            impl IntoLua for $ty {
                fn into_lua(self, _lua: &Lua) -> Result<Value> {
                    Ok(Value::Integer(i64::from(self)))
                }
            }
        )*
    };
}

impl_signed_int!(i8, i16, i32, i64);

impl FromLua for isize {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        let i = value_to_i64(&value, "isize")?;
        isize::try_from(i).map_err(|_| {
            Error::from_lua_conversion(
                value.type_name(),
                "isize",
                Some("integer out of range".to_owned()),
            )
        })
    }
}

impl IntoLua for isize {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::Integer(self as i64))
    }
}

impl FromLua for i128 {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        let i = value_to_i64(&value, "i128")?;
        Ok(i128::from(i))
    }
}

impl IntoLua for i128 {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        if let Ok(i) = i64::try_from(self) {
            Ok(Value::Integer(i))
        } else {
            Ok(Value::Number(self as f64))
        }
    }
}

macro_rules! impl_unsigned_small {
    ($($ty:ty),* $(,)?) => {
        $(
            impl FromLua for $ty {
                fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
                    let u = value_to_u64(&value, stringify!($ty))?;
                    <$ty>::try_from(u).map_err(|_| {
                        Error::from_lua_conversion(
                            value.type_name(),
                            stringify!($ty),
                            Some("integer out of range".to_owned()),
                        )
                    })
                }
            }

            impl IntoLua for $ty {
                fn into_lua(self, _lua: &Lua) -> Result<Value> {
                    Ok(Value::Integer(i64::from(self)))
                }
            }
        )*
    };
}

impl_unsigned_small!(u8, u16, u32);

impl FromLua for u64 {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        value_to_u64(&value, "u64")
    }
}

impl IntoLua for u64 {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        if let Ok(i) = i64::try_from(self) {
            Ok(Value::Integer(i))
        } else {
            Ok(Value::Number(self as f64))
        }
    }
}

impl FromLua for usize {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        let u = value_to_u64(&value, "usize")?;
        usize::try_from(u).map_err(|_| {
            Error::from_lua_conversion(
                value.type_name(),
                "usize",
                Some("integer out of range".to_owned()),
            )
        })
    }
}

impl IntoLua for usize {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        if let Ok(i) = i64::try_from(self) {
            Ok(Value::Integer(i))
        } else {
            Ok(Value::Number(self as f64))
        }
    }
}

impl FromLua for u128 {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        let u = value_to_u64(&value, "u128")?;
        Ok(u128::from(u))
    }
}

impl IntoLua for u128 {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        if let Ok(i) = i64::try_from(self) {
            Ok(Value::Integer(i))
        } else {
            Ok(Value::Number(self as f64))
        }
    }
}

impl FromLua for f64 {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        match value {
            Value::Number(n) => Ok(n),
            Value::Integer(i) => Ok(i as f64),
            Value::String(s) => luagee::number::parse(s.as_bytes()).ok_or_else(|| {
                Error::from_lua_conversion(
                    "string",
                    "f64",
                    Some("failed to parse string as number".to_owned()),
                )
            }),
            other => Err(Error::from_lua_conversion(other.type_name(), "f64", None)),
        }
    }
}

impl IntoLua for f64 {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::Number(self))
    }
}

impl FromLua for f32 {
    fn from_lua(value: Value, lua: &Lua) -> Result<Self> {
        let n = f64::from_lua(value, lua)?;
        Ok(n as f32)
    }
}

impl IntoLua for f32 {
    fn into_lua(self, _lua: &Lua) -> Result<Value> {
        Ok(Value::Number(f64::from(self)))
    }
}

// --- Containers ----------------------------------------------------------------------------------

impl<T: FromLua> FromLua for Option<T> {
    fn from_lua(value: Value, lua: &Lua) -> Result<Self> {
        match value {
            Value::Nil => Ok(None),
            other => T::from_lua(other, lua).map(Some),
        }
    }
}

impl<T: IntoLua> IntoLua for Option<T> {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        match self {
            Some(v) => v.into_lua(lua),
            None => Ok(Value::Nil),
        }
    }
}

impl<T: FromLua> FromLua for Vec<T> {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        let Value::Table(table) = value else {
            return Err(Error::from_lua_conversion(value.type_name(), "Vec", None));
        };
        table.sequence_values::<T>().collect()
    }
}

impl<T: IntoLua> IntoLua for Vec<T> {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_sequence_from(self).map(Value::Table)
    }
}

impl<T: IntoLua, const N: usize> IntoLua for [T; N] {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_sequence_from(self).map(Value::Table)
    }
}

impl<K: FromLua + Ord, V: FromLua> FromLua for BTreeMap<K, V> {
    fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
        let Value::Table(table) = value else {
            return Err(Error::from_lua_conversion(
                value.type_name(),
                "BTreeMap",
                None,
            ));
        };
        let mut map = BTreeMap::new();
        for pair in table.pairs::<K, V>() {
            let (k, v) = pair?;
            map.insert(k, v);
        }
        Ok(map)
    }
}

impl<K: IntoLua, V: IntoLua> IntoLua for BTreeMap<K, V> {
    fn into_lua(self, lua: &Lua) -> Result<Value> {
        lua.create_table_from(self).map(Value::Table)
    }
}

// --- MultiValue conversions ----------------------------------------------------------------------

impl FromLuaMulti for () {
    fn from_lua_multi(_values: MultiValue, _lua: &Lua) -> Result<Self> {
        Ok(())
    }
}

impl IntoLuaMulti for () {
    fn into_lua_multi(self, _lua: &Lua) -> Result<MultiValue> {
        Ok(MultiValue::new())
    }
}

impl FromLuaMulti for MultiValue {
    fn from_lua_multi(values: MultiValue, _lua: &Lua) -> Result<Self> {
        Ok(values)
    }
}

impl IntoLuaMulti for MultiValue {
    fn into_lua_multi(self, _lua: &Lua) -> Result<MultiValue> {
        Ok(self)
    }
}

impl<T: FromLua> FromLuaMulti for T {
    fn from_lua_multi(mut values: MultiValue, lua: &Lua) -> Result<Self> {
        T::from_lua(values.pop_front().unwrap_or(Value::Nil), lua)
    }
}

impl<T: IntoLua> IntoLuaMulti for T {
    fn into_lua_multi(self, lua: &Lua) -> Result<MultiValue> {
        let mut mv = MultiValue::with_capacity(1);
        mv.push_back(self.into_lua(lua)?);
        Ok(mv)
    }
}

impl<T: FromLua> FromLuaMulti for Variadic<T> {
    fn from_lua_multi(values: MultiValue, lua: &Lua) -> Result<Self> {
        let mut out = Vec::with_capacity(values.len());
        for v in values {
            out.push(T::from_lua(v, lua)?);
        }
        Ok(Variadic::from_vec(out))
    }
}

impl<T: IntoLua> IntoLuaMulti for Variadic<T> {
    fn into_lua_multi(self, lua: &Lua) -> Result<MultiValue> {
        let mut mv = MultiValue::with_capacity(self.len());
        for item in self {
            mv.push_back(item.into_lua(lua)?);
        }
        Ok(mv)
    }
}

// Tuple impls allowing the last element to be `FromLuaMulti` / `IntoLuaMulti` (e.g. `(String, Variadic<Value>)`).
macro_rules! impl_tuple {
    ($($head:ident),* ; $last:ident) => {
        impl<$($head: FromLua,)* $last: FromLuaMulti> FromLuaMulti for ($($head,)* $last,) {
            #[allow(non_snake_case, unused_mut)]
            fn from_lua_multi(mut values: MultiValue, lua: &Lua) -> Result<Self> {
                $(
                    let $head = $head::from_lua(values.pop_front().unwrap_or(Value::Nil), lua)?;
                )*
                let $last = $last::from_lua_multi(values, lua)?;
                Ok(($($head,)* $last,))
            }
        }

        impl<$($head: IntoLua,)* $last: IntoLuaMulti> IntoLuaMulti for ($($head,)* $last,) {
            #[allow(non_snake_case)]
            fn into_lua_multi(self, lua: &Lua) -> Result<MultiValue> {
                let ($($head,)* $last,) = self;
                let mut mv = MultiValue::new();
                $(
                    mv.push_back($head.into_lua(lua)?);
                )*
                for v in $last.into_lua_multi(lua)? {
                    mv.push_back(v);
                }
                Ok(mv)
            }
        }
    };
}

impl_tuple!(; A);
impl_tuple!(A; B);
impl_tuple!(A, B; C);
impl_tuple!(A, B, C; D);
impl_tuple!(A, B, C, D; E);
impl_tuple!(A, B, C, D, E; F);
impl_tuple!(A, B, C, D, E, F; G);
impl_tuple!(A, B, C, D, E, F, G; H);
impl_tuple!(A, B, C, D, E, F, G, H; I);
impl_tuple!(A, B, C, D, E, F, G, H, I; J);
impl_tuple!(A, B, C, D, E, F, G, H, I, J; K);
impl_tuple!(A, B, C, D, E, F, G, H, I, J, K; L);
