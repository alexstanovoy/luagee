//! The standard library, as the interpreter has it: the same functions, results and messages.
//!
//! Every function has the shape of [`Entry`]. The hot ones also exist as typed functions of the [`Vm`], which the
//! compiler calls directly when it knows the function and its arguments.

pub mod base;
pub mod buffer;
pub mod coroutine;
pub mod debug;
pub mod math;
pub mod string;
pub mod table;
pub mod utf8;

use super::call::{Args, Entry};
use super::error::R;
use super::num;
use super::value::{NIL, Value};
use super::{Func, GLOBALS, NATIVE, Tm, Vm};

/// A library: its global name and functions. Functions have fixed indexes, in this order from 1, and the tables of
/// the libraries follow the globals' table.
pub type Library = (&'static str, &'static [(&'static str, Entry)]);

pub const LIBRARIES: &[Library] = &[
    ("_G", base::FUNCTIONS),
    ("string", string::FUNCTIONS),
    ("table", table::FUNCTIONS),
    ("math", math::FUNCTIONS),
    ("bit", math::BIT),
    ("coroutine", coroutine::FUNCTIONS),
    ("debug", debug::FUNCTIONS),
    ("utf8", utf8::FUNCTIONS),
    ("package", base::PACKAGE),
    // Not libraries of their own: what `require` finds, and functions only values reach.
    ("string.buffer", buffer::FUNCTIONS),
    ("table.*", table::EXTENSIONS),
    ("preload", PRELOAD_LOADERS),
    ("", base::HIDDEN),
];

/// Built-in lazy preload loaders registered in `package.preload` at startup, matching LuaJIT and the interpreter.
pub const PRELOAD_LOADERS: &[(&str, Entry)] = &[
    ("string.buffer", preload_buffer),
    ("table.new", preload_table_new),
    ("table.clear", preload_table_clear),
    ("table.nkeys", preload_table_nkeys),
    ("table.isempty", preload_table_isempty),
    ("table.isarray", preload_table_isarray),
    ("table.clone", preload_table_clone),
];

fn preload_buffer(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let table = vm.making(|vm| vm.table_made(0, 3))?;
    for &(name, _) in &buffer::FUNCTIONS[..3] {
        if let Some(f) = function("string.buffer", name) {
            vm.set_field(table, name, f)?;
        }
    }
    vm.ret(a, &[table])
}

fn preload_table_ext(vm: &mut Vm, a: Args, ext: &str) -> R<usize> {
    let f = function("table.*", ext).unwrap_or(NIL);
    let table = library("table").unwrap_or(NIL);
    let name = vm.str(ext.as_bytes());
    vm.put_any(table, name, f)?;
    vm.ret(a, &[f])
}

fn preload_table_new(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    preload_table_ext(vm, a, "new")
}

fn preload_table_clear(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    preload_table_ext(vm, a, "clear")
}

fn preload_table_nkeys(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    preload_table_ext(vm, a, "nkeys")
}

fn preload_table_isempty(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    preload_table_ext(vm, a, "isempty")
}

fn preload_table_isarray(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    preload_table_ext(vm, a, "isarray")
}

fn preload_table_clone(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    preload_table_ext(vm, a, "clone")
}

/// The libraries that are global tables.
pub const GLOBAL_LIBRARIES: usize = 9;

pub const FUNCTIONS: usize = {
    let (mut n, mut i) = (0, 0);
    while i < LIBRARIES.len() {
        n += LIBRARIES[i].1.len();
        i += 1;
    }
    n
};

/// Sentinel kept in `package.loaded[name]` while `require(name)` runs its loader.
pub const LOADING: Value = Value::func(FUNCTIONS as u32);

const _: () = {
    let last = LIBRARIES[LIBRARIES.len() - 1].1;
    assert!(same(last[last.len() - 1].0, "loading"));
};

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether each fixed library function (1-indexed) releases the caller's frame when called in tail position.
const RELEASES_TAIL: [bool; FUNCTIONS] = {
    let mut flags = [false; FUNCTIONS];
    let (mut at, mut i) = (0, 0);
    while i < LIBRARIES.len() {
        let (lib, functions) = LIBRARIES[i];
        let mut j = 0;
        while j < functions.len() {
            let name = functions[j].0;
            flags[at] = (same(lib, "_G")
                && (same(name, "pcall") || same(name, "xpcall") || same(name, "tostring")))
                || (same(lib, "table")
                    && (same(name, "sort")
                        || same(name, "foreach")
                        || same(name, "foreachi")
                        || same(name, "move")))
                || (same(lib, "string") && same(name, "gsub"));
            at += 1;
            j += 1;
        }
        i += 1;
    }
    flags
};

/// Whether each fixed library function (1-indexed) eliminates the caller's logical Lua frame depth when tail-called
/// (matching the interpreter: `pcall`/`xpcall` add a `Protect` cont, `tostring` tail-dispatches `__tostring`, while
/// `table.foreach*`/`table.sort`/`string.gsub` count a `from_tail` continuation frame and non-resumable natives keep
/// the caller frame).
const TAIL_REDUCES_DEPTH: [bool; FUNCTIONS] = {
    let mut flags = [false; FUNCTIONS];
    let (mut at, mut i) = (0, 0);
    while i < LIBRARIES.len() {
        let (lib, functions) = LIBRARIES[i];
        let mut j = 0;
        while j < functions.len() {
            let name = functions[j].0;
            flags[at] = same(lib, "_G")
                && (same(name, "pcall") || same(name, "xpcall") || same(name, "tostring"));
            at += 1;
            j += 1;
        }
        i += 1;
    }
    flags
};

/// Whether each fixed library function (1-indexed) replaces the caller's trace frame when called in tail position
/// (matching the interpreter: the 8 resumable builtins plus `getfenv`, `setfenv`, and `debug.traceback`).
const REPLACES_TAIL_FRAME: [bool; FUNCTIONS] = {
    let mut flags = [false; FUNCTIONS];
    let (mut at, mut i) = (0, 0);
    while i < LIBRARIES.len() {
        let (lib, functions) = LIBRARIES[i];
        let mut j = 0;
        while j < functions.len() {
            let name = functions[j].0;
            flags[at] = RELEASES_TAIL[at]
                || (same(lib, "_G") && (same(name, "getfenv") || same(name, "setfenv")))
                || (same(lib, "debug") && same(name, "traceback"));
            at += 1;
            j += 1;
        }
        i += 1;
    }
    flags
};

/// Whether each fixed library function (1-indexed) is frame-blind as an `xpcall` handler: it never inspects
/// call-stack frames and never calls back into Lua (neither callbacks nor metamethods).
const FRAME_BLIND_BUILTIN: [bool; FUNCTIONS] = {
    let mut flags = [false; FUNCTIONS];
    let (mut at, mut i) = (0, 0);
    while i < LIBRARIES.len() {
        let (lib, functions) = LIBRARIES[i];
        let mut j = 0;
        while j < functions.len() {
            let name = functions[j].0;
            flags[at] = same(lib, "math")
                || same(lib, "bit")
                || (same(lib, "_G")
                    && (same(name, "type")
                        || same(name, "rawequal")
                        || same(name, "rawget")
                        || same(name, "tonumber")
                        || same(name, "select")
                        || same(name, "next")
                        || same(name, "pairs")
                        || same(name, "ipairs")
                        || same(name, "getmetatable")))
                || (same(lib, "table") && (same(name, "maxn") || same(name, "getn")));
            at += 1;
            j += 1;
        }
        i += 1;
    }
    flags
};

/// Whether each fixed library function (1-indexed) is one of the 8 resumable builtins (`ResumableBuiltin` in the
/// interpreter: `pcall`, `xpcall`, `tostring`, `table.sort`, `table.foreach`, `table.foreachi`, `table.move`,
/// `string.gsub`). Every other library function enters `c_depth` centrally on entry, matching `enter_native`.
const IS_RESUMABLE: [bool; FUNCTIONS] = {
    let mut flags = [false; FUNCTIONS];
    let (mut at, mut i) = (0, 0);
    while i < LIBRARIES.len() {
        let (lib, functions) = LIBRARIES[i];
        let mut j = 0;
        while j < functions.len() {
            let name = functions[j].0;
            flags[at] = (same(lib, "_G")
                && (same(name, "pcall") || same(name, "xpcall") || same(name, "tostring")))
                || (same(lib, "table")
                    && (same(name, "sort")
                        || same(name, "foreach")
                        || same(name, "foreachi")
                        || same(name, "move")))
                || (same(lib, "string") && same(name, "gsub"));
            at += 1;
            j += 1;
        }
        i += 1;
    }
    flags
};

/// Tables with fixed indexes: none, the globals, the libraries', `package.loaded`, `preload` and `loaders`, the string
/// metatable, the buffer module and its metatable.
pub const TABLES: usize = 1 + GLOBAL_LIBRARIES + 6;
pub const LOADED: Value = Value::table(GLOBAL_LIBRARIES as u32 + 1);
pub const PRELOAD: Value = Value::table(GLOBAL_LIBRARIES as u32 + 2);
pub const LOADERS: Value = Value::table(GLOBAL_LIBRARIES as u32 + 3);
pub const STRING: Value = Value::table(2);
pub const STRING_META: Value = Value::table(GLOBAL_LIBRARIES as u32 + 4);

const _: () = assert!(same(LIBRARIES[1].0, "string"));
/// The empty string.
pub const EMPTY: Value = Value::short(b"");
pub const BUFFER: Value = Value::table(GLOBAL_LIBRARIES as u32 + 5);
pub const BUFFER_META: Value = Value::table(GLOBAL_LIBRARIES as u32 + 6);

/// The function value of a library function.
pub fn function(library: &str, name: &str) -> Option<Value> {
    let mut index = 1;
    for (l, functions) in LIBRARIES {
        if *l == library {
            let at = functions.iter().position(|(n, _)| *n == name)?;
            return Some(Value::func(index + at as u32));
        }
        index += functions.len() as u32;
    }
    None
}

/// The code of the library function with a fixed index.
pub const fn entry(index: usize) -> Entry {
    let (mut at, mut i) = (index - 1, 0);
    while at >= LIBRARIES[i].1.len() {
        at -= LIBRARIES[i].1.len();
        i += 1;
    }
    LIBRARIES[i].1[at].1
}

/// The table value of a global library.
pub fn library(name: &str) -> Option<Value> {
    let i = LIBRARIES[..GLOBAL_LIBRARIES]
        .iter()
        .position(|(l, _)| *l == name)?;
    Some(Value::table(i as u32 + 1))
}

/// Whether `require` has a module of its own by this name.
pub fn is_module(name: &[u8]) -> bool {
    let Ok(name) = std::str::from_utf8(name) else {
        return false;
    };
    let extension = name
        .strip_prefix("table.")
        .is_some_and(|name| function("table.*", name).is_some());
    library(name).is_some() || name == "string.buffer" || extension
}

/// The library and name of a library function.
pub fn describe(function: Value) -> Option<(&'static str, &'static str)> {
    let mut at = function.at().checked_sub(1).filter(|at| *at < FUNCTIONS)?;
    for (library, functions) in LIBRARIES {
        match functions.get(at) {
            Some((name, _)) => return Some((library, name)),
            None => at -= functions.len(),
        }
    }
    None
}

/// Whether a library function called in tail position releases the caller's frame before running.
#[inline(always)]
pub fn releases_tail(function: Value) -> bool {
    function
        .at()
        .checked_sub(1)
        .and_then(|at| RELEASES_TAIL.get(at).copied())
        .unwrap_or(false)
}

/// Whether a library function called in tail position reduces logical Lua call depth by 1.
#[inline(always)]
pub fn tail_reduces_depth(function: Value) -> bool {
    function
        .at()
        .checked_sub(1)
        .and_then(|at| TAIL_REDUCES_DEPTH.get(at).copied())
        .unwrap_or(false)
}

/// Whether a library function called in tail position replaces the caller's trace frame.
#[inline(always)]
pub fn replaces_tail_frame(function: Value) -> bool {
    function
        .at()
        .checked_sub(1)
        .and_then(|at| REPLACES_TAIL_FRAME.get(at).copied())
        .unwrap_or(false)
}

/// Whether a library function is strictly frame-blind as an `xpcall` error handler.
#[inline(always)]
pub fn is_frame_blind(function: Value) -> bool {
    function
        .at()
        .checked_sub(1)
        .and_then(|at| FRAME_BLIND_BUILTIN.get(at).copied())
        .unwrap_or(false)
}

/// Whether a library function is one of the 8 resumable builtins (which do not enter `c_depth` when called from Lua).
#[inline(always)]
pub fn is_resumable(function: Value) -> bool {
    function
        .at()
        .checked_sub(1)
        .and_then(|at| IS_RESUMABLE.get(at).copied())
        .unwrap_or(false)
}

/// Fills the reserved functions and tables of the library.
pub(super) fn open(vm: &mut Vm) -> R<()> {
    let mut index = 1;
    for (i, (library, functions)) in LIBRARIES.iter().enumerate() {
        let global = i < GLOBAL_LIBRARIES;
        let table = Value::table(i as u32 + 1);
        for (name, entry) in *functions {
            let f = Value::func(index);
            vm.funcs[f.at()] = Func::new(*entry, super::spill, NATIVE | index);
            if global {
                vm.set_field(table, name, f)?;
            }
            index += 1;
        }
        if i > 0 && global {
            vm.set_field(GLOBALS, library, table)?;
        }
        if global {
            vm.set_field(LOADED, library, table)?;
        }
    }
    vm.set_field(GLOBALS, "_G", GLOBALS)?;
    let version = vm.str(luagee_core::base::LUA_VERSION);
    vm.set_field(GLOBALS, "_VERSION", version)?;
    let (math, utf8, package) = (library("math"), library("utf8"), library("package"));
    let (math, utf8, package) = (
        math.unwrap_or(NIL),
        utf8.unwrap_or(NIL),
        package.unwrap_or(NIL),
    );
    vm.set_field(math, "pi", Value::num(std::f64::consts::PI))?;
    vm.set_field(math, "huge", Value::num(f64::INFINITY))?;
    let pattern = vm.str(luagee_core::utf8::CHAR_PATTERN);
    vm.set_field(utf8, "charpattern", pattern)?;
    vm.set_field(package, "loaded", LOADED)?;
    vm.set_field(package, "preload", PRELOAD)?;
    vm.set_field(package, "loaders", LOADERS)?;
    for &(name, _) in PRELOAD_LOADERS {
        if let Some(loader) = function("preload", name) {
            vm.set_field(PRELOAD, name, loader)?;
        }
    }
    vm.put(
        STRING_META,
        Tm::Index.name(),
        library("string").unwrap_or(NIL),
    )?;
    vm.x.string_meta = STRING_META;
    buffer::open(vm)
}

impl Vm {
    pub fn set_field(&mut self, table: Value, name: &str, value: Value) -> R<()> {
        let key = self.str(name.as_bytes());
        self.put(table, key, value)
    }

    pub fn get_field(&mut self, table: Value, name: &str) -> Value {
        let key = self.str(name.as_bytes());
        self.get(table, key)
    }

    /// A new library function with upvalues.
    pub(in super::super) fn native(&mut self, library: &str, name: &str, up: [Value; 3]) -> Value {
        let model = function(library, name).unwrap_or(NIL);
        let mut f = self.funcs[model.at()].clone();
        f.up = up;
        f.fresh = std::mem::take(&mut self.x.maker) == 0;
        self.new_func(f)
    }

    // --- arguments ------------------------------------------------------------------------------------------

    /// Argument `i` of a typed call, where a table is due.
    #[inline(always)]
    pub fn table_arg(&mut self, v: Value, i: usize) -> R<Value> {
        if v.is_table() {
            Ok(v)
        } else {
            Err(self.wrong_arg(v, i, "table"))
        }
    }

    /// A string is due: a number's text stands for it.
    #[inline(always)]
    pub fn str_arg(&mut self, v: Value, i: usize) -> R<Value> {
        match v {
            _ if v.is_str() => Ok(v),
            _ if v.is_num() => self.num_to_str(v.f()),
            _ => Err(self.wrong_arg(v, i, "string")),
        }
    }

    /// A number is due: a string that reads as one stands for it.
    #[inline(always)]
    pub fn num_arg(&mut self, v: Value, i: usize) -> R<f64> {
        if v.is_num() {
            Ok(v.f())
        } else {
            self.num_from(v, i)
        }
    }

    #[cold]
    #[inline(never)]
    fn num_from(&mut self, v: Value, i: usize) -> R<f64> {
        self.coerce_num(v)?
            .ok_or_else(|| self.wrong_arg(v, i, "number"))
    }

    #[inline(always)]
    pub fn int_arg(&mut self, v: Value, i: usize) -> R<i64> {
        Ok(num::truncate(self.num_arg(v, i)?))
    }

    #[inline(always)]
    pub fn word_arg(&mut self, v: Value, i: usize) -> R<i64> {
        Ok(i64::from(num::to_int32_indefinite(self.num_arg(v, i)?)))
    }

    #[cold]
    fn wrong_arg(&mut self, v: Value, i: usize, expected: &str) -> super::Thrown {
        self.arg_error(i, format!("{expected} expected, got {}", v.type_name()))
    }

    pub(in super::super) fn type_error(
        &mut self,
        a: Args,
        i: usize,
        expected: &str,
    ) -> super::Thrown {
        let got = if i < a.n {
            self.arg(a, i).type_name()
        } else {
            "no value"
        };
        self.arg_error(i, format!("{expected} expected, got {got}"))
    }

    pub fn check_any(&mut self, a: Args, i: usize) -> R<Value> {
        if i >= a.n {
            return Err(self.arg_error(i, "value expected"));
        }
        Ok(self.arg(a, i))
    }

    /// A number, or a string that reads as one.
    #[inline]
    pub fn check_num(&mut self, a: Args, i: usize) -> R<f64> {
        let v = self.arg(a, i);
        if v.is_num() {
            return Ok(v.f());
        }
        self.coerce_num(v)?
            .ok_or_else(|| self.type_error(a, i, "number"))
    }

    /// An integer, truncated toward zero.
    pub fn check_int(&mut self, a: Args, i: usize) -> R<i64> {
        Ok(num::truncate(self.check_num(a, i)?))
    }

    pub fn opt_int(&mut self, a: Args, i: usize, default: i64) -> R<i64> {
        match self.arg(a, i) {
            NIL => Ok(default),
            _ => self.check_int(a, i),
        }
    }

    /// A 32-bit integer argument, as LuaJIT's string functions take their positions.
    pub fn opt_int32(&mut self, a: Args, i: usize, default: i64) -> R<i64> {
        match self.arg(a, i) {
            NIL => Ok(default),
            _ => self.check_int32(a, i),
        }
    }

    pub fn check_int32(&mut self, a: Args, i: usize) -> R<i64> {
        Ok(i64::from(num::to_int32_indefinite(self.check_num(a, i)?)))
    }

    /// A string; a number becomes its text, in its place on the stack.
    #[inline]
    pub fn check_str(&mut self, a: Args, i: usize) -> R<Value> {
        let v = self.arg(a, i);
        if v.is_str() {
            return Ok(v);
        }
        if v.is_num() {
            let s = self.num_to_str(v.f())?;
            self.stack[a.base + i] = s;
            return Ok(s);
        }
        Err(self.type_error(a, i, "string"))
    }

    /// The bytes of an optional string argument.
    pub fn opt_text(&mut self, a: Args, i: usize) -> R<Vec<u8>> {
        match self.arg(a, i) {
            NIL => Ok(Vec::new()),
            _ => self.check_str(a, i).and_then(|s| self.text(s)),
        }
    }

    #[inline]
    pub fn check_table(&mut self, a: Args, i: usize) -> R<Value> {
        let v = self.arg(a, i);
        if v.is_table() {
            return Ok(v);
        }
        Err(self.type_error(a, i, "table"))
    }

    /// Returns a string from an [`Entry`].
    pub fn ret_str(&mut self, a: Args, bytes: &[u8]) -> R<usize> {
        self.check_length(bytes.len())?;
        let s = self.str(bytes);
        self.ret(a, &[s])
    }
}
