//! `Value`, `MultiValue`, and `Variadic` types mirroring `mlua`.

use std::collections::VecDeque;
use std::collections::vec_deque;
use std::fmt;
use std::ops::Deref;
use std::ops::DerefMut;
use std::ops::Index;

use crate::AnyUserData;
use crate::Error;
use crate::Function;
use crate::LuaString;
use crate::Table;
use crate::Thread;
use crate::conversion::f64_to_i64_exact;

/// A dynamically typed Lua value.
#[derive(Clone, Debug, Default)]
pub enum Value {
    /// Lua `nil`.
    #[default]
    Nil,
    /// Lua boolean (`true` or `false`).
    Boolean(bool),
    /// 64-bit signed integer (converted to Lua 5.1 binary64 number on ingress).
    Integer(i64),
    /// Lua floating-point number (IEEE 754 binary64).
    Number(f64),
    /// Interned Lua byte string.
    String(LuaString),
    /// Lua table handle.
    Table(Table),
    /// Lua or Rust function handle.
    Function(Function),
    /// Lua coroutine thread handle.
    Thread(Thread),
    /// Lua userdata handle, optionally backed by typed Rust data.
    UserData(AnyUserData),
    /// Error value carried through Lua/Rust boundaries.
    Error(Box<Error>),
}

/// Alias constant for [`Value::Nil`].
#[allow(non_upper_case_globals)]
pub const Nil: Value = Value::Nil;

impl Value {
    /// Returns the Lua type name of this value.
    #[must_use]
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Boolean(_) => "boolean",
            Value::Integer(_) => "integer",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Table(_) => "table",
            Value::Function(_) => "function",
            Value::Thread(_) => "thread",
            Value::UserData(_) => "userdata",
            Value::Error(_) => "error",
        }
    }

    /// Returns `true` if this value is [`Value::Nil`].
    #[must_use]
    pub fn is_nil(&self) -> bool {
        matches!(self, Value::Nil)
    }

    /// Returns `true` if this value is truthy in Lua (everything except `nil` and `false`).
    #[must_use]
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Boolean(false))
    }

    /// Extracts a `bool` if this is [`Value::Boolean`].
    #[must_use]
    pub fn as_boolean(&self) -> Option<bool> {
        match *self {
            Value::Boolean(b) => Some(b),
            _ => None,
        }
    }

    /// Extracts an `i64` if this is [`Value::Integer`] or an exact integer [`Value::Number`].
    #[must_use]
    pub fn as_integer(&self) -> Option<i64> {
        match *self {
            Value::Integer(i) => Some(i),
            Value::Number(n) => f64_to_i64_exact(n),
            _ => None,
        }
    }

    /// Alias for [`Self::as_integer`].
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        self.as_integer()
    }

    /// Extracts an `i32` if representable.
    #[must_use]
    pub fn as_i32(&self) -> Option<i32> {
        self.as_integer().and_then(|i| i32::try_from(i).ok())
    }

    /// Extracts a `u32` if representable.
    #[must_use]
    pub fn as_u32(&self) -> Option<u32> {
        self.as_integer().and_then(|i| u32::try_from(i).ok())
    }

    /// Extracts a `u64` if representable.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Value::Integer(i) => u64::try_from(i).ok(),
            Value::Number(n) => crate::conversion::f64_to_u64_exact(n),
            _ => None,
        }
    }

    /// Extracts a `usize` if representable.
    #[must_use]
    pub fn as_usize(&self) -> Option<usize> {
        self.as_u64().and_then(|u| usize::try_from(u).ok())
    }

    /// Extracts an `f64` from [`Value::Number`] or [`Value::Integer`].
    #[must_use]
    pub fn as_number(&self) -> Option<f64> {
        match *self {
            Value::Number(n) => Some(n),
            Value::Integer(i) => Some(i as f64),
            _ => None,
        }
    }

    /// Alias for [`Self::as_number`].
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        self.as_number()
    }

    /// Returns a reference to the inner [`LuaString`].
    #[must_use]
    pub fn as_string(&self) -> Option<&LuaString> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the UTF-8 string slice if this is a valid UTF-8 [`Value::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        self.as_string().and_then(|s| s.to_str().ok())
    }

    /// Returns a reference to the inner [`Table`].
    #[must_use]
    pub fn as_table(&self) -> Option<&Table> {
        match self {
            Value::Table(t) => Some(t),
            _ => None,
        }
    }

    /// Returns a reference to the inner [`Function`].
    #[must_use]
    pub fn as_function(&self) -> Option<&Function> {
        match self {
            Value::Function(f) => Some(f),
            _ => None,
        }
    }

    /// Returns a reference to the inner [`Thread`].
    #[must_use]
    pub fn as_thread(&self) -> Option<&Thread> {
        match self {
            Value::Thread(t) => Some(t),
            _ => None,
        }
    }

    /// Returns a reference to the inner [`AnyUserData`].
    #[must_use]
    pub fn as_userdata(&self) -> Option<&AnyUserData> {
        match self {
            Value::UserData(ud) => Some(ud),
            _ => None,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Nil, Value::Nil) => true,
            (Value::Boolean(a), Value::Boolean(b)) => a == b,
            (Value::Integer(a), Value::Integer(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Integer(i), Value::Number(n)) | (Value::Number(n), Value::Integer(i)) => {
                f64_to_i64_exact(*n) == Some(*i)
            }
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Table(a), Value::Table(b)) => a == b,
            (Value::Function(a), Value::Function(b)) => a == b,
            (Value::Thread(a), Value::Thread(b)) => a == b,
            (Value::UserData(a), Value::UserData(b)) => a == b,
            _ => false,
        }
    }
}

/// Multiple Lua values passed to or returned from Lua functions and chunks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MultiValue(VecDeque<Value>);

impl MultiValue {
    /// Creates an empty `MultiValue`.
    #[must_use]
    pub fn new() -> Self {
        Self(VecDeque::new())
    }

    /// Creates an empty `MultiValue` with pre-allocated capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self(VecDeque::with_capacity(capacity))
    }

    /// Creates a `MultiValue` from a `Vec<Value>`.
    #[must_use]
    pub fn from_vec(vec: Vec<Value>) -> Self {
        Self(VecDeque::from(vec))
    }

    /// Converts this `MultiValue` into a `Vec<Value>`.
    #[must_use]
    pub fn into_vec(self) -> Vec<Value> {
        Vec::from(self.0)
    }

    /// Returns the number of values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` if there are no values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the value at `index`, if present.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Value> {
        self.0.get(index)
    }

    /// Appends a value to the back.
    pub fn push_back(&mut self, value: Value) {
        self.0.push_back(value);
    }

    /// Prepends a value to the front.
    pub fn push_front(&mut self, value: Value) {
        self.0.push_front(value);
    }

    /// Removes and returns the first value.
    pub fn pop_front(&mut self) -> Option<Value> {
        self.0.pop_front()
    }

    /// Removes and returns the last value.
    pub fn pop_back(&mut self) -> Option<Value> {
        self.0.pop_back()
    }

    /// Removes all values.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Iterates over references to the values in order.
    pub fn iter(&self) -> vec_deque::Iter<'_, Value> {
        self.0.iter()
    }
}

impl Index<usize> for MultiValue {
    type Output = Value;

    fn index(&self, index: usize) -> &Self::Output {
        &self.0[index]
    }
}

impl FromIterator<Value> for MultiValue {
    fn from_iter<I: IntoIterator<Item = Value>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl IntoIterator for MultiValue {
    type Item = Value;
    type IntoIter = vec_deque::IntoIter<Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a MultiValue {
    type Item = &'a Value;
    type IntoIter = vec_deque::Iter<'a, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Variadic list of typed Lua arguments or return values (`...`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variadic<T>(Vec<T>);

impl<T> Variadic<T> {
    /// Creates an empty `Variadic`.
    #[must_use]
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Wraps a `Vec<T>` as `Variadic<T>`.
    #[must_use]
    pub fn from_vec(vec: Vec<T>) -> Self {
        Self(vec)
    }

    /// Unwraps the inner `Vec<T>`.
    #[must_use]
    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<T> From<Vec<T>> for Variadic<T> {
    fn from(vec: Vec<T>) -> Self {
        Self(vec)
    }
}

impl<T> From<Variadic<T>> for Vec<T> {
    fn from(v: Variadic<T>) -> Self {
        v.0
    }
}

impl<T> FromIterator<T> for Variadic<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl<T> IntoIterator for Variadic<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<T> Deref for Variadic<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for Variadic<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Nil => f.write_str("nil"),
            Value::Boolean(b) => write!(f, "{b}"),
            Value::Integer(i) => write!(f, "{i}"),
            Value::Number(n) => f.write_str(&luagee::number::format(*n)),
            Value::String(s) => write!(f, "{}", s.to_string_lossy()),
            Value::Table(_) => f.write_str("table"),
            Value::Function(_) => f.write_str("function"),
            Value::Thread(_) => f.write_str("thread"),
            Value::UserData(_) => f.write_str("userdata"),
            Value::Error(e) => write!(f, "{e}"),
        }
    }
}
