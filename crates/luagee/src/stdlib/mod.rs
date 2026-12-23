//! The standard library, bounded: every function that loops, copies or allocates in proportion to its input
//! spends fuel for it, and none reaches outside the interpreter.

pub(crate) mod base;
mod bit;
pub(crate) mod buffer;
mod coroutine;
mod debug;
mod math;
pub(crate) mod pattern;
pub(crate) mod string;
pub(crate) mod table;
pub(crate) mod utf8;
pub mod wire;

use std::sync::Arc;

use crate::heap::{FastBuiltin, Function, NativeFn, ResumableBuiltin};
use crate::value::{LocalHandle, SlotVal, StrId, TableId, Value};
use crate::vm::{Args, LuaError, Vm};

pub(crate) use base::chunk_id;
pub(crate) use base::compile as compile_source;

pub(crate) fn open_base_only(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    base::open_base_only(vm)
}

pub(crate) fn open_package(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    base::open_package_only(vm)
}

pub(crate) fn open_table(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    table::open(vm)
}

pub(crate) fn open_string(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    string::open(vm)
}

pub(crate) fn open_math(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    math::open(vm)
}

pub(crate) fn open_debug(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    debug::open(vm)
}

pub(crate) fn open_bit(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    bit::open(vm)
}

pub(crate) fn open_coroutine(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    coroutine::open(vm)
}

pub(crate) fn open_utf8(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    utf8::open(vm)
}

pub(crate) type Native = fn(&mut Vm, Args) -> Result<usize, LuaError>;

/// The stream `math.random` draws from: xoshiro256** seeded by SplitMix64 from the host's seed.
#[derive(Clone, Debug)]
pub struct Random {
    state: [u64; 4],
}

impl Random {
    pub fn new(seed: u64) -> Random {
        let mut random = Random { state: [0; 4] };
        random.seed(seed);
        random
    }

    pub fn seed(&mut self, seed: u64) {
        let mut x = seed;
        for slot in &mut self.state {
            x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            *slot = z ^ (z >> 31);
        }
    }

    pub fn draw(&mut self) -> u64 {
        let s = &mut self.state;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }
}

/// Opens the bounded standard library into the globals.
pub(crate) fn open(vm: &mut Vm) -> Result<(), LuaError> {
    base::open(vm)?;
    string::open(vm)?;
    table::open(vm)?;
    math::open(vm)?;
    bit::open(vm)?;
    coroutine::open(vm)?;
    debug::open(vm)?;
    utf8::open(vm)?;
    Ok(())
}

impl Vm {
    pub(crate) fn native(
        &mut self,
        _name: &'static str,
        f: Native,
        upvalues: Vec<SlotVal>,
    ) -> Result<SlotVal, LuaError> {
        let function = Function::Native {
            function: NativeFn::Builtin(f),
            upvalues: upvalues.into(),
        };
        Ok(SlotVal::Function(self.heap.new_function(function)?))
    }

    /// Sets `table[name]` to a native function.
    pub(crate) fn register(
        &mut self,
        table: LocalHandle,
        name: &'static str,
        f: Native,
    ) -> Result<(), LuaError> {
        let function = self.native(name, f, Vec::new())?;
        self.set_field(table, name, function)
    }

    /// Sets `table[name]` to a fast-path-eligible builtin (inline in `run_hot_loop`, slow fallback `f`).
    pub(crate) fn register_fast(
        &mut self,
        table: LocalHandle,
        name: &'static str,
        fast: FastBuiltin,
        f: Native,
    ) -> Result<(), LuaError> {
        let function = Function::Native {
            function: NativeFn::Fast(fast, f),
            upvalues: Box::new([]),
        };
        let handle = SlotVal::Function(self.heap.new_function(function)?);
        self.set_field(table, name, handle)
    }

    /// Sets `table[name]` to a resumable builtin dispatched via VM continuation frames.
    pub(crate) fn register_resumable(
        &mut self,
        table: LocalHandle,
        name: &'static str,
        builtin: ResumableBuiltin,
    ) -> Result<(), LuaError> {
        let function = Function::Native {
            function: NativeFn::Resumable(builtin),
            upvalues: Box::new([]),
        };
        let handle = SlotVal::Function(self.heap.new_function(function)?);
        self.set_field(table, name, handle)
    }

    pub(crate) fn set_field(
        &mut self,
        table: LocalHandle,
        name: &str,
        value: SlotVal,
    ) -> Result<(), LuaError> {
        let key = SlotVal::String(self.heap.intern(name.as_bytes())?);
        self.raw_set_checked(table, key, value)?;
        Ok(())
    }

    pub(crate) fn get_field(
        &mut self,
        table: LocalHandle,
        name: &str,
    ) -> Result<SlotVal, LuaError> {
        let key = SlotVal::String(self.heap.intern(name.as_bytes())?);
        Ok(self.heap.raw_get(table, key))
    }

    /// A library table in the globals.
    pub(crate) fn library(
        &mut self,
        name: &str,
        functions: &[(&'static str, Native)],
    ) -> Result<LocalHandle, LuaError> {
        self.library_with_resumable(name, functions, &[])
    }

    /// A library table in the globals pre-sized for regular, fast-inline, and resumable builtins.
    pub(crate) fn library_with_fast(
        &mut self,
        name: &str,
        functions: &[(&'static str, Native)],
        fast: &[(&'static str, FastBuiltin, Native)],
        resumable: &[(&'static str, ResumableBuiltin)],
    ) -> Result<LocalHandle, LuaError> {
        let table = self.allocate_table(0, functions.len() + fast.len() + resumable.len())?;
        for &(field, f) in functions {
            self.register(table, field, f)?;
        }
        for &(field, kind, f) in fast {
            self.register_fast(table, field, kind, f)?;
        }
        for &(field, builtin) in resumable {
            self.register_resumable(table, field, builtin)?;
        }
        self.set_field(self.globals, name, SlotVal::Table(table))?;
        self.set_field(self.loaded, name, SlotVal::Table(table))?;
        Ok(table)
    }

    /// A library table in the globals pre-sized for both regular and resumable builtins.
    pub(crate) fn library_with_resumable(
        &mut self,
        name: &str,
        functions: &[(&'static str, Native)],
        resumable: &[(&'static str, ResumableBuiltin)],
    ) -> Result<LocalHandle, LuaError> {
        self.library_with_fast(name, functions, &[], resumable)
    }

    /// The name a native error message gives the running function.
    /// "bad argument #i to 'name' (message)", the function named as its caller named it. Called as a method, the
    /// object is argument 0: a bad one is "calling 'name' on bad self".
    #[must_use = "return or propagate the argument error"]
    pub fn arg_error(&mut self, args: Args, i: usize, message: &str) -> LuaError {
        if !self.args_are_live(args) {
            return self.error("expired callback arguments");
        }
        let (kind, name) = self.callee().unwrap_or_else(|| ("", b"?".to_vec()));
        if let Err(limit) = self.charge_fuel(1 + name.len() as u64 / 16) {
            return limit;
        }
        let (prefix, suffix) = if kind == "method" && i == 0 {
            ("calling '".to_owned(), format!("' on bad self ({message})"))
        } else {
            let argument = if kind == "method" {
                i
            } else {
                i.saturating_add(1)
            };
            (
                format!("bad argument #{argument} to '"),
                format!("' ({message})"),
            )
        };
        let mut text = prefix.into_bytes();
        text.extend_from_slice(crate::c_string_prefix(&name));
        text.extend_from_slice(suffix.as_bytes());
        self.error(text)
    }

    fn type_name_of_arg(&self, args: Args, i: usize) -> &'static str {
        if self.args_are_live(args) && i < args.count {
            self.arg_slot(args, i).type_name()
        } else {
            "no value"
        }
    }

    pub(crate) fn arg_type_error(&mut self, args: Args, i: usize, expected: &str) -> LuaError {
        let got = self.type_name_of_arg(args, i);
        self.arg_error(args, i, &format!("{expected} expected, got {got}"))
    }

    /// A required argument as an internal [`SlotVal`].
    pub(crate) fn check_any_slot(&mut self, args: Args, i: usize) -> Result<SlotVal, LuaError> {
        self.check_args(args)?;
        if i >= args.count {
            return Err(self.arg_error(args, i, "value expected"));
        }
        Ok(self.arg_slot(args, i))
    }

    /// A required argument, including an explicit nil; missing arguments raise a positioned Lua error.
    pub fn check_any(&mut self, args: Args, i: usize) -> Result<Value, LuaError> {
        let slot = self.check_any_slot(args, i)?;
        Ok(self.to_value(slot))
    }

    /// A required number, accepting numeric strings as Lua does; NaN and infinity are numbers too.
    pub fn check_number(&mut self, args: Args, i: usize) -> Result<f64, LuaError> {
        self.check_args(args)?;
        match self.coerce_number(self.arg_slot(args, i))? {
            Some(n) => Ok(n),
            None => Err(self.arg_type_error(args, i, "number")),
        }
    }

    /// An integer argument, truncated toward zero as C's casts do.
    pub fn check_integer(&mut self, args: Args, i: usize) -> Result<i64, LuaError> {
        Ok(crate::number::truncate(self.check_number(args, i)?))
    }

    /// An integer argument, or the default for missing/nil; indexes are zero-based.
    pub fn opt_integer(&mut self, args: Args, i: usize, default: i64) -> Result<i64, LuaError> {
        self.check_args(args)?;
        match self.arg_slot(args, i) {
            SlotVal::Nil => Ok(default),
            _ => self.check_integer(args, i),
        }
    }

    pub(crate) fn check_string_local(
        &mut self,
        args: Args,
        i: usize,
    ) -> Result<LocalHandle, LuaError> {
        self.check_args(args)?;
        match self.arg_slot(args, i) {
            SlotVal::String(s) => Ok(s),
            SlotVal::Number(n) => {
                let s = self.number_string(n)?;
                self.stack[args.base + i] = SlotVal::String(s);
                Ok(s)
            }
            _ => Err(self.arg_type_error(args, i, "string")),
        }
    }

    /// A string argument; a number becomes its string, as Lua's libraries convert it.
    pub fn check_string(&mut self, args: Args, i: usize) -> Result<StrId, LuaError> {
        let s = self.check_string_local(args, i)?;
        Ok(self.to_str_id(s))
    }

    pub(crate) fn check_string_arc(&mut self, args: Args, i: usize) -> Result<Arc<[u8]>, LuaError> {
        let s = self.check_string_local(args, i)?;
        Ok(self.heap.string_arc(s))
    }

    pub(crate) fn opt_string_local(
        &mut self,
        args: Args,
        i: usize,
    ) -> Result<Option<LocalHandle>, LuaError> {
        self.check_args(args)?;
        match self.arg_slot(args, i) {
            SlotVal::Nil => Ok(None),
            _ => self.check_string_local(args, i).map(Some),
        }
    }

    pub(crate) fn opt_string_arc(
        &mut self,
        args: Args,
        i: usize,
    ) -> Result<Option<Arc<[u8]>>, LuaError> {
        Ok(self
            .opt_string_local(args, i)?
            .map(|s| self.heap.string_arc(s)))
    }

    /// A string argument (coercing numbers), or None for missing/nil.
    pub fn opt_string(&mut self, args: Args, i: usize) -> Result<Option<StrId>, LuaError> {
        Ok(self.opt_string_local(args, i)?.map(|s| self.to_str_id(s)))
    }

    pub(crate) fn check_table_local(
        &mut self,
        args: Args,
        i: usize,
    ) -> Result<LocalHandle, LuaError> {
        self.check_args(args)?;
        match self.arg_slot(args, i) {
            SlotVal::Table(t) => Ok(t),
            _ => Err(self.arg_type_error(args, i, "table")),
        }
    }

    /// A required table argument; a value of any other type raises a positioned Lua error.
    pub fn check_table(&mut self, args: Args, i: usize) -> Result<TableId, LuaError> {
        let t = self.check_table_local(args, i)?;
        Ok(self.to_table_id(t))
    }

    /// Returns the top `count` stack slots as native results without copying into a temporary `Vec`.
    #[inline]
    pub(crate) fn return_top(&mut self, count: usize) -> Result<usize, LuaError> {
        debug_assert!(self.stack.len() >= count);
        if count >= crate::vm::VALUES_PER_FUEL {
            self.charge_fuel((count / crate::vm::VALUES_PER_FUEL) as u64)?;
        }
        Ok(count)
    }

    /// Pushes internal [`SlotVal`] results and returns their count.
    #[inline]
    pub(crate) fn results_slots(&mut self, values: &[SlotVal]) -> Result<usize, LuaError> {
        if values.len() >= crate::vm::VALUES_PER_FUEL {
            self.charge_fuel((values.len() / crate::vm::VALUES_PER_FUEL) as u64)?;
        }
        for &value in values {
            self.push(value)?;
        }
        Ok(values.len())
    }

    /// Pushes results and returns their count.
    #[inline]
    pub fn results(&mut self, values: &[Value]) -> Result<usize, LuaError> {
        if values.len() >= crate::vm::VALUES_PER_FUEL {
            self.charge_fuel((values.len() / crate::vm::VALUES_PER_FUEL) as u64)?;
        }
        for &value in values {
            self.validate(value)?;
        }
        let len = self.stack.len();
        self.set_stack(len + values.len())?;
        for (i, &value) in values.iter().enumerate() {
            self.stack[len + i] = SlotVal::from_validated(value);
        }
        Ok(values.len())
    }

    pub(crate) fn push_string(&mut self, bytes: &[u8]) -> Result<usize, LuaError> {
        let value = self.new_string_slot(bytes)?;
        self.results_slots(&[value])
    }

    /// `tostring`: what `__tostring` returns (whatever it is, as LuaJIT's `tostring` gives it), else the value's text
    /// (tables and functions by a stable id, never an address).
    pub(crate) fn display_value(&mut self, value: SlotVal) -> Result<SlotVal, LuaError> {
        if matches!(value, SlotVal::String(_)) {
            return Ok(value);
        }
        let handler = self.metamethod(value, self.names.tostring);
        if !handler.is_nil() {
            return self.call_meta(handler, &[value]);
        }
        self.display_raw_value(value)
    }

    /// Default rendering without invoking a handler again when `__tostring` returns a non-string.
    pub(crate) fn display_raw_value(&mut self, value: SlotVal) -> Result<SlotVal, LuaError> {
        if let SlotVal::Number(n) = value {
            let mut buf = [0u8; 24];
            if let Some(bytes) = crate::number::format_int_bytes(n, &mut buf) {
                return self.new_string_slot(bytes);
            }
            let text = self.format_number(n)?;
            return self.new_string_slot(text.as_bytes());
        }
        match value {
            SlotVal::Nil => self.new_string_slot(b"nil"),
            SlotVal::Boolean(true) => self.new_string_slot(b"true"),
            SlotVal::Boolean(false) => self.new_string_slot(b"false"),
            SlotVal::Number(_) => unreachable!("handled above"),
            SlotVal::String(_) => Ok(value),
            SlotVal::Table(_)
            | SlotVal::Function(_)
            | SlotVal::Userdata(_)
            | SlotVal::Thread(_) => {
                let prefix = match value {
                    SlotVal::Function(f)
                        if matches!(self.heap.functions.get(f), Function::Native { .. }) =>
                    {
                        "function: builtin: "
                    }
                    SlotVal::Function(_) => "function: ",
                    SlotVal::Table(_) => "table: ",
                    SlotVal::Userdata(_) => "userdata: ",
                    SlotVal::Thread(_) => "thread: ",
                    _ => unreachable!(),
                };
                let text = format!("{prefix}{}", value.pointer_identity());
                self.new_string_slot(text.as_bytes())
            }
            SlotVal::Cell(_) => unreachable!("scripts never hold a cell"),
        }
    }
}
