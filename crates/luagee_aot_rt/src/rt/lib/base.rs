//! The base library. What loads code is the compiler's, or is with [`dynamic`](super::super::dynamic) where that does
//! not know the code.

use luagee_core::base::{
    self as core_base, GcOption, check_tonumber_base, format_require_loop, gc_count_kb, gcinfo_kb,
    parse_env_level, parse_gc_option, select_skip,
};
use luagee_core::fuel;
use luagee_core::number::parse_in_base;
use luagee_core::{ModuleName, module_name, shown};

use super::super::call::{Args, Entry, Said};
use super::super::dynamic::Loader;
use super::super::error::{Kind, R, Thrown};
use super::super::facts::USER_METAS;
use super::super::table::PROXY;
use super::super::value::{FALSE, NIL, TRUE, Value};
use super::super::{CALL_DEPTH, NATIVE, STACK_LIMIT, Tm, UserData, Vm, num};
use super::LOADED;

/// The most values a library function returns or unpacks at once (Lua 5.1's C stack limit).
pub const MAX_RESULTS: usize = core_base::MAX_RESULTS;

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("assert", assert),
    ("collectgarbage", collectgarbage),
    ("dofile", dofile),
    ("error", error),
    ("gcinfo", gcinfo),
    ("getfenv", getfenv),
    ("getmetatable", getmetatable),
    ("load", load),
    ("loadfile", loadfile),
    ("loadstring", load),
    ("newproxy", newproxy),
    ("print", print),
    ("rawequal", rawequal),
    ("rawget", rawget),
    ("rawset", rawset),
    ("select", select),
    ("setfenv", setfenv),
    ("setmetatable", setmetatable),
    ("tonumber", tonumber),
    ("type", type_),
    ("unpack", unpack),
    ("pcall", pcall),
    ("tostring", tostring),
    ("xpcall", xpcall),
    ("next", next),
    ("pairs", pairs),
    ("ipairs", ipairs),
    ("module", module),
    ("require", require),
];

pub const PACKAGE: &[(&str, Entry)] = &[("seeall", seeall)];

pub const HIDDEN: &[(&str, Entry)] = &[
    ("ipairs_aux", ipairs_step),
    ("gmatch_aux", super::string::gmatch_step),
    ("codes_aux", super::utf8::codes_step),
    ("wrap", super::coroutine::wrap_step),
    ("loading", |_, _, _| Ok(0)),
];

/// `load`: a program that knows all its code only gets here with what is neither text nor a function, as the compiler
/// turns the others into calls.
fn load(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let source = vm.arg(a, 0);
    if let Some(loaded) = vm.load_with(Loader::Load, a) {
        loaded
    } else if source.is_str() || source.is_func() {
        Err(unknown(vm, a))
    } else {
        Err(vm.type_error(a, 0, "function"))
    }
}

/// The same for what takes a name.
fn dofile(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let loaded = vm.load_with(Loader::DoFile, a);
    loaded.unwrap_or_else(|| Err(unknown(vm, a)))
}

fn loadfile(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let loaded = vm.load_with(Loader::LoadFile, a);
    loaded.unwrap_or_else(|| Err(unknown(vm, a)))
}

fn module(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let loaded = vm.load_with(Loader::Module, a);
    loaded.unwrap_or_else(|| Err(unknown(vm, a)))
}

/// The error of a call that would load what the compiler does not know of.
#[cold]
fn unknown(vm: &mut Vm, a: Args) -> Thrown {
    if !vm.arg(a, 0).is_func()
        && let Err(thrown) = vm.check_str(a, 0)
    {
        return thrown;
    }
    vm.error("source text is compiled ahead of time: this call cannot load any")
}

/// `require`: a program that knows all its code only gets here with a module already loaded or preloaded, or one of
/// several.
fn require(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    if let Some(loaded) = vm.load_with(Loader::Require, a) {
        return loaded;
    }
    let name = vm.check_str(a, 0)?;
    let name_fuel = fuel::base_module_name(vm.str_len(name));
    vm.pay(name_fuel)?;
    let loaded = vm.get(LOADED, name);
    if loaded == super::LOADING {
        let _ = vm.load_module(name, NIL)?;
        return Ok(0);
    }
    if loaded.truthy() {
        return vm.ret(a, &[loaded]);
    }
    let preload = vm.get_field(super::library("package").unwrap_or(NIL), "preload");
    if !preload.is_table() {
        vm.pay(1u64)?;
        vm.check_c_depth()?;
        vm.pay(name_fuel)?;
        return Err(vm.error(core_base::ERR_PRELOAD_MUST_BE_TABLE));
    }
    let loader = vm.get(preload, name);
    if loader.is_func() {
        vm.pay(1u64)?;
        vm.check_c_depth()?;
        vm.pay(name_fuel)?;
        let module = vm.load_module(name, loader)?;
        return vm.ret(a, &[module]);
    }
    let name_bytes = vm.str_bytes(name);
    let miss1: Option<Vec<u8>> = if loader == NIL {
        Some(core_base::format_no_preload(&name_bytes).into_bytes())
    } else if loader.is_str() {
        Some(vm.bytes(loader, &mut [0; 8]).to_vec())
    } else if loader.is_num() {
        let s = vm.num_to_str(loader.f())?;
        Some(vm.bytes(s, &mut [0; 8]).to_vec())
    } else {
        None
    };
    let own =
        vm.x.program
            .modules
            .iter()
            .find(|m| m.name == &name_bytes[..]);
    if let Some(m) = own {
        vm.pay(1u64)?;
        vm.check_c_depth()?;
        let miss1_fuel = miss1.as_ref().map_or(0, |s| fuel::copy_bytes(s.len()));
        let cost = 1u64
            .saturating_add(name_fuel.saturating_mul(2))
            .saturating_add(miss1_fuel)
            .saturating_add(m.compile_fuel);
        vm.pay(cost)?;
        let loader = vm.module_chunk_func(m.index, m.entry, m.quick, m.proto);
        let module = vm.holding(&[name, loader], |vm, _| vm.load_module(name, loader))?;
        return vm.ret(a, &[module]);
    }
    vm.pay(1u64)?;
    vm.check_c_depth()?;
    let miss1 = miss1.unwrap_or_default();
    let miss2 = if name_bytes.len() > ModuleName::MAX_LENGTH
        && let Err(why) = module_name(&name_bytes)
    {
        format!("\n\t{why}")
    } else {
        let path = core_base::module_path(&name_bytes);
        match module_name(&path) {
            Ok(_) => format!("\n\tno module '{}'", shown(&path)),
            Err(why) => format!("\n\t{why}"),
        }
    };
    let mut acc = fuel::ByteFuel::new();
    let detail_fuel = acc.add(miss1.len()).saturating_add(acc.add(miss2.len()));
    let prefix = core_base::format_module_not_found_header(&name_bytes);
    let total = prefix
        .len()
        .saturating_add(miss1.len())
        .saturating_add(miss2.len());
    let cost = 2u64
        .saturating_add(name_fuel.saturating_mul(2))
        .saturating_add(detail_fuel)
        .saturating_add(fuel::copy_bytes(total));
    vm.pay(cost)?;
    let mut full = Vec::with_capacity(total);
    full.extend_from_slice(prefix.as_bytes());
    full.extend_from_slice(&miss1);
    full.extend_from_slice(miss2.as_bytes());
    Err(vm.error(full))
}

/// A module whose code runs. If that ends with an error, or in a panic, the module can be asked for again.
struct LoadingScope<'a> {
    vm: &'a mut Vm,
    name: Value,
    loaded: bool,
}

impl Drop for LoadingScope<'_> {
    fn drop(&mut self) {
        if !self.loaded {
            _ = self.vm.put_any(LOADED, self.name, NIL);
        }
    }
}

impl Vm {
    /// Runs the code of a module that is not loaded, for `require`: what that gave or left in `package.loaded`, or
    /// true. While it runs nobody else can ask for the module.
    #[cold]
    #[inline(never)]
    pub fn load_module(&mut self, name: Value, loader: Value) -> R<Value> {
        let maker = std::mem::take(&mut self.x.maker);
        if self.get(LOADED, name) == super::LOADING {
            let message = format_require_loop(self.bytes(name, &mut [0; 8]));
            return Err(self.error(message));
        }
        self.holding(&[name, loader, NIL], |vm, held| {
            vm.put_any(LOADED, name, super::LOADING)?;
            let mut scope = LoadingScope {
                vm,
                name,
                loaded: false,
            };
            let vm = &mut *scope.vm;
            let req = super::function("_G", "require").unwrap_or(NIL);
            let pushed_req = vm.is_traced() && vm.top_traced_function() != Some(req);
            if pushed_req {
                vm.entered(req);
            }
            if maker != 0 && Some(loader) == super::function("preload", "string.buffer") {
                vm.x.told = maker;
            }
            let result = vm.native_invoke(loader, &[name])?;
            if pushed_req {
                vm.trace_return();
            }
            let current = vm.get(LOADED, name);
            let value = if result != NIL {
                result
            } else if current != super::LOADING {
                current
            } else {
                TRUE
            };
            vm.stack[held + 2] = value;
            if value != current {
                vm.put_any(LOADED, name, value)?;
            }
            scope.loaded = true;
            Ok(value)
        })
    }

    /// Returns a callable chunk closure for a compiled module in the current thread's global environment, reusing a
    /// fixed singleton `index` only while its environment still matches `GLOBALS`.
    pub(in super::super) fn module_chunk_func(
        &mut self,
        index: Option<u32>,
        entry: Entry,
        quick: super::super::call::Quick,
        proto: u32,
    ) -> Value {
        let globals = self.environment();
        if let Some(idx) = index
            && globals == super::super::GLOBALS
            && self.funcs[idx as usize].env == globals.at() as u32
        {
            return Value::func(idx);
        }
        let mut func = super::super::Func::new(entry, quick, proto);
        func.env = globals.at() as u32;
        func.fresh = index.is_some() || globals != super::super::GLOBALS;
        self.new_func(func)
    }

    /// Compile-time `require` entry for a statically known module: enters one `require` C-stack frame then loads it.
    #[cold]
    #[inline(never)]
    pub fn require_own_module(&mut self, name: Value, loader: Value, load_fuel: u64) -> R<Value> {
        self.with_c(|vm| {
            if vm.get(LOADED, name) != super::LOADING {
                if load_fuel > 0 {
                    vm.pay(1u64)?;
                }
                vm.check_c_depth()?;
                if load_fuel > 0 {
                    vm.pay(load_fuel)?;
                }
            }
            let loader = if vm.is_watching() && loader.is_func() && !vm.funcs[loader.at()].fresh {
                let idx = loader.at() as u32;
                let own = &vm.funcs[idx as usize];
                vm.module_chunk_func(Some(idx), own.entry, own.quick, own.proto)
            } else {
                loader
            };
            vm.load_module(name, loader)
        })
    }

    /// Compile-time `require` entry for a module that may execute more than once: allocates a fresh chunk closure with
    /// the current thread's global environment so reloads never reuse mutated environments or fixed singleton objects.
    #[cold]
    #[inline(never)]
    pub fn require_fresh_module(
        &mut self,
        name: Value,
        entry: Entry,
        quick: super::super::call::Quick,
        proto: u32,
        load_fuel: u64,
    ) -> R<Value> {
        if self.get(LOADED, name) == super::LOADING {
            return self.require_own_module(name, NIL, load_fuel);
        }
        let loader = self.module_chunk_func(None, entry, quick, proto);
        self.holding(&[name, loader], |vm, _| {
            vm.require_own_module(name, loader, load_fuel)
        })
    }

    /// Compile-time `dofile` entry when `c_depth` can grow: enforces `dofile` + `call_value` C-depth identically.
    #[cold]
    #[inline(never)]
    pub fn run_compiled_dofile(&mut self, f: Value, base: usize, compile_fuel: u64) -> R<usize> {
        self.with_c(|vm| {
            if compile_fuel > 0 {
                vm.pay(compile_fuel)?;
            }
            let needs_c = vm.needs_caller_c_depth(f);
            if needs_c {
                vm.enter_c()?;
            }
            if vm.is_watching() {
                // If the program runs the file but once, this is when: also if there is no room for it.
                vm.vouch_for(f);
            }
            let res = vm.nested(f, Args { base, n: 0 });
            vm.x.vouched = 0;
            if needs_c {
                vm.leave_c();
            }
            res.map_err(|e| vm.nowhere(e))
        })
    }

    /// Compile-time `module(name, ...)` entry: enforces `MAX_C_DEPTH` for `module` and each option callback.
    #[cold]
    #[inline(never)]
    pub fn run_compiled_module(
        &mut self,
        me: Value,
        name: Value,
        options: &[Value],
        site: &super::super::Site,
    ) -> R<()> {
        self.with_c(|vm| {
            let mut keep = Vec::with_capacity(options.len() + 3);
            keep.push(me);
            keep.push(name);
            keep.push(NIL);
            keep.extend_from_slice(options);
            vm.holding(&keep, |vm, held| {
                let made = vm.module(name, site)?;
                vm.stack[held + 2] = made;
                vm.funcs[me.at()].env = made.at() as u32;
                for i in 0..options.len() {
                    vm.pay(1_u64)?;
                    let option = vm.stack[held + 3 + i];
                    vm.native_invoke(option, &[made])?;
                }
                Ok(())
            })
        })
    }
}

fn assert(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    if vm.check_any(a, 0)?.truthy() {
        return Ok(a.n);
    }
    let message = vm.arg(a, 1);
    if a.n < 2 {
        return Err(vm.error(core_base::ERR_ASSERTION_FAILED));
    }
    Err(vm.asserted(message))
}

fn newproxy(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    if vm.is_watching() {
        // A compiled loop that makes them may be the only code that runs: those that died would pile up.
        vm.poll_openly(&[])?;
    }
    vm.pay(fuel::USERDATA_COST)?;
    let model = vm.arg(a, 0);
    let meta = match model {
        NIL | FALSE => 0,
        TRUE => {
            vm.pay(fuel::TABLE_COST)?;
            let meta = vm.making(|vm| vm.table_made(0, 0))?;
            vm.tm(meta).flags |= PROXY;
            vm.stray_special(USER_METAS, meta)?;
            meta.at() as u32
        }
        _ => match vm.meta(model) {
            meta if meta != 0 && vm.tables[meta as usize].flags & PROXY != 0 => meta,
            _ => return Err(vm.arg_error(0, core_base::ERR_BAD_PROXY)),
        },
    };
    let user = vm.new_user(meta, UserData::None, 0)?;
    vm.ret(a, &[user])
}

fn collectgarbage(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let mut scratch = [0u8; 8];
    let parsed = {
        let option = match vm.arg(a, 0) {
            NIL => None,
            _ => {
                let s = vm.check_str(a, 0)?;
                Some(vm.bytes(s, &mut scratch))
            }
        };
        parse_gc_option(option)
    };
    let result = match parsed {
        Ok(GcOption::Collect) => {
            vm.collect_now()?;
            Value::int(0)
        }
        Ok(GcOption::Step) => {
            vm.collect_now()?;
            TRUE
        }
        Ok(GcOption::Count) => Value::num(gc_count_kb(vm.memory() as i64)),
        Ok(GcOption::NoOpZero) => Value::int(0),
        Ok(GcOption::NoOpTuning) => Value::int(200),
        Err(message) => return Err(vm.arg_error(0, message)),
    };
    vm.ret(a, &[result])
}

impl Vm {
    /// A collection the program asks for: no allocation paid for it.
    fn collect_now(&mut self) -> R<()> {
        let work = self.collection_work();
        self.pay(work)?;
        self.collect(&[])
    }
}

fn gcinfo(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.ret(a, &[Value::int(gcinfo_kb(vm.memory() as i64))])
}

fn error(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let level = vm.opt_int(a, 1, 1)?;
    let value = vm.arg(a, 0);
    vm.pay(luagee_core::fuel::ERROR_COST)?;
    Err(vm.error_value(value, level))
}

impl Vm {
    /// `error(value, level)`: a string gets the position of the caller `level` calls up.
    #[cold]
    pub fn error_value(&mut self, value: Value, level: i64) -> Thrown {
        let thrown = self.raise(value);
        if level <= 0 || !(value.is_str() || value.is_num()) {
            return thrown;
        }
        // A pending error whose message is already the value.
        let thrown = self.error("");
        if self.is_spent() {
            return thrown;
        }
        self.x.err = value;
        self.thrown(Kind::ErrorLevel(level as u64, false))
    }

    /// The error of a failed `assert` with a message: a string gets the position of the caller.
    pub(in super::super) fn asserted(&mut self, message: Value) -> Thrown {
        let message = if message.is_num() {
            match self.num_to_str(message.f()) {
                Ok(s) => s,
                Err(thrown) => return thrown,
            }
        } else {
            message
        };
        self.error_value(message, 1)
    }
}

fn getfenv(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let env = match vm.arg(a, 0) {
        // Without a record of the calls the compiler knows that the globals are all there is.
        NIL if vm.x.program.loading.is_none() => None,
        NIL => function_at(vm, 1)?,
        f if f.is_func() => Some(f),
        _ => at_level(vm, a)?,
    };
    let env = match env {
        Some(f) if vm.funcs[f.at()].proto < NATIVE => Value::table(vm.funcs[f.at()].env),
        _ => vm.environment(),
    };
    vm.ret(a, &[env])
}

/// The function a level names, without its fraction; None for 0, which is the coroutine itself. The compiler refuses
/// programs that may ask for one from 1 on where nobody records who called whom: what gets here all the same is an
/// error.
fn at_level(vm: &mut Vm, a: Args) -> R<Option<Value>> {
    let level = vm.check_num(a, 0)?;
    match parse_env_level(level).map_err(|msg| vm.arg_error(0, msg))? {
        0 => Ok(None),
        level => function_at(vm, level),
    }
}

fn function_at(vm: &mut Vm, level: usize) -> R<Option<Value>> {
    let known = vm.x.program.loading.is_some();
    match vm.caller(level).filter(|_| known) {
        None => Err(vm.arg_error(0, core_base::ERR_INVALID_LEVEL)),
        found => Ok(found),
    }
}

/// `setfenv` of a function value; levels are the compiler's, but in a program that loads code.
fn setfenv(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let env = vm.check_table(a, 1)?;
    let mut f = vm.arg(a, 0);
    if !f.is_func() {
        f = match at_level(vm, a)? {
            Some(f) => f,
            None if vm.x.program.loading.is_some() => {
                vm.set_environment(env)?;
                return Ok(0);
            }
            None => return Err(vm.arg_error(0, core_base::ERR_INVALID_LEVEL)),
        };
    }
    if vm.funcs[f.at()].proto >= NATIVE {
        return Err(vm.error(core_base::ERR_SETFENV_CANNOT));
    }
    vm.stray_globals(f, env)?;
    vm.funcs[f.at()].env = env.at() as u32;
    vm.ret(a, &[f])
}

fn getmetatable(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let value = vm.check_any(a, 0)?;
    let meta = vm.getmetatable(value);
    vm.ret(a, &[meta])
}

fn setmetatable(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let meta = vm.arg(a, 1);
    if !(meta.is_table() || (meta == NIL && a.n >= 2)) {
        return Err(vm.arg_error(1, core_base::ERR_NIL_OR_TABLE));
    }
    vm.setmetatable(t, meta)?;
    vm.ret(a, &[t])
}

impl Vm {
    pub fn getmetatable(&self, value: Value) -> Value {
        match self.meta(value) {
            0 => NIL,
            meta => match self.metamethod_of(meta, Tm::Metatable) {
                NIL => Value::table(meta),
                shown => shown,
            },
        }
    }

    #[inline]
    pub fn setmetatable(&mut self, t: Value, meta: Value) -> R<()> {
        let current = self.t(t).meta;
        if current != 0 && self.metamethod_of(current, Tm::Metatable) != NIL {
            return Err(self.error(core_base::ERR_PROTECTED_METATABLE));
        }
        self.set_any_meta(t, meta)
    }

    /// The key and value after `key`; None at the end.
    pub fn next(&mut self, t: Value, key: Value) -> R<Option<(Value, Value)>> {
        if self.t(t).has_slots() {
            return self.next_slotted(t, key);
        }
        let Some(position) = self.t(t).position(key, self.seed) else {
            self.pay(fuel::ERROR_COST)?;
            return Err(self.error(core_base::ERR_INVALID_NEXT_KEY));
        };
        let next = self.t(t).at(position);
        let after = next.map_or(self.t(t).slots(), |(_, _, after)| after - 1);
        let skipped = after.saturating_sub(position);
        if skipped > 0 {
            self.pay(skipped)?;
        }
        Ok(next.map(|(k, v, _)| (k, v)))
    }

    /// `tostring`.
    #[inline]
    pub fn tostring(&mut self, v: Value) -> R<Value> {
        if v.is_str() {
            return Ok(v);
        }
        if v.is_num() {
            return self.num_to_str(v.f());
        }
        self.tostring_slow(v)
    }

    #[inline(never)]
    fn tostring_slow(&mut self, v: Value) -> R<Value> {
        let handler = self.metamethod(v, Tm::ToString);
        if handler != NIL {
            return self.native_invoke(handler, &[v]);
        }
        Ok(self.tostring_raw(v))
    }

    /// `tostring` without metamethods.
    pub fn tostring_raw(&mut self, v: Value) -> Value {
        match v {
            _ if v.is_str() => v,
            _ if v.is_num() => self.num_str(v.f()),
            NIL => Value::short(b"nil"),
            FALSE => Value::short(b"false"),
            TRUE => Value::short(b"true"),
            _ => {
                let builtin = v.is_func() && self.funcs[v.at()].proto >= NATIVE;
                let builtin = if builtin { "builtin: " } else { "" };
                let text = format!("{}: {builtin}{}", v.type_name(), identity(v));
                self.str(text.as_bytes())
            }
        }
    }
}

/// What tells an object from every other, for `tostring` and `%p`.
pub fn identity(v: Value) -> String {
    let tag = match v {
        _ if v.is_str() => 1,
        _ if v.is_table() => 2,
        _ if v.is_func() => 3,
        _ if v.is_user() => 4,
        _ if v.is_thread() => 5,
        _ => return "NULL".to_owned(),
    };
    luagee_core::base::format_object_identity(tag, v.0 & 0xffff_ffff_ffff)
}

fn ipairs_step(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let Some(i) = vm.check_int(a, 1)?.checked_add(1) else {
        return vm.ret(a, &[NIL]);
    };
    match vm.t(t).get_int(i, vm.seed) {
        NIL => vm.ret(a, &[NIL]),
        value => vm.ret(a, &[Value::int(i), value]),
    }
}

fn ipairs(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_any(a, 0)?;
    let t = vm.check_table(a, 0)?;
    let step = super::function("", "ipairs_aux").unwrap_or(NIL);
    vm.ret(a, &[step, t, Value::int(0)])
}

fn next(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let key = vm.arg(a, 1);
    match vm.next(t, key)? {
        Some((key, value)) => vm.ret(a, &[key, value]),
        None => vm.ret(a, &[NIL]),
    }
}

fn pairs(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_any(a, 0)?;
    let t = vm.check_table(a, 0)?;
    let next = super::function("_G", "next").unwrap_or(NIL);
    vm.ret(a, &[next, t, NIL])
}

fn print(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.with_text(|vm, line| {
        for i in 0..a.n {
            if i > 0 {
                vm.add_byte(line, b'\t')?;
            }
            let shown = vm.tostring(vm.arg(a, i))?;
            vm.pay(1_u64)?;
            if !vm.add_value(line, shown)? {
                return Err(vm.error(core_base::ERR_PRINT_TOSTRING));
            }
        }
        vm.add_raw_unpaid(line, b"\n")?;
        vm.burn(0)?;
        vm.write(&line[..]);
        Ok(0)
    })
}

/// So much of what a process prints waits to be written together.
const WAITING: usize = 1 << 16;

impl Vm {
    /// Writes to the program's output: where the host takes it, or the standard output of a process of its own.
    pub fn write(&mut self, bytes: &[u8]) {
        if let Some(sink) = &mut self.x.sink {
            sink(bytes);
        } else if self.x.is_process {
            // What is large is not kept here as well.
            if bytes.len() >= WAITING {
                self.flush();
                self.write_out(bytes);
                return;
            }
            self.x.out.extend_from_slice(bytes);
            if self.x.out.len() >= WAITING {
                self.flush();
            }
        }
    }

    pub fn flush(&mut self) {
        if !self.x.out.is_empty() {
            let text = std::mem::take(&mut self.x.out);
            self.write_out(&text);
        }
    }
}

fn rawequal(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (x, y) = (vm.check_any(a, 0)?, vm.check_any(a, 1)?);
    let equal = vm.eq_raw(x, y)?;
    vm.ret(a, &[Value::bool(equal)])
}

fn rawget(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let key = vm.check_any(a, 1)?;
    let value = vm.rawget(t, key);
    vm.ret(a, &[value])
}

fn rawset(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let (key, value) = (vm.check_any(a, 1)?, vm.check_any(a, 2)?);
    vm.set_any(t, key, value)?;
    vm.ret(a, &[t])
}

fn select(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let rest = a.n.saturating_sub(1);
    let which = vm.arg(a, 0);
    if which.is_str() && vm.bytes(which, &mut [0; 8]).first() == Some(&b'#') {
        return vm.ret(a, &[Value::int(rest as i64)]);
    }
    let n = vm.check_int32(a, 0)?;
    let skipped = select_skip(n, rest).map_err(|msg| vm.arg_error(0, msg))?;
    let kept = rest - skipped;
    let from = a.base + a.n - kept;
    let cost = fuel::select_results(kept);
    if cost > 0 {
        vm.pay(cost)?;
    }
    vm.stack.copy_within(from..from + kept, a.base);
    Ok(kept)
}

impl Vm {
    /// `select(n, ...)`: the part of the varargs it gives.
    pub fn select(&mut self, va: Args, n: i64) -> R<Args> {
        let skipped = select_skip(n, va.n).map_err(|msg| self.arg_error(0, msg))?;
        let kept = va.n - skipped;
        let cost = fuel::select_results(kept);
        if cost > 0 {
            self.pay(cost)?;
        }
        Ok(Args {
            base: va.base + skipped,
            n: kept,
        })
    }
}

fn tonumber(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let value = vm.check_any(a, 0)?;
    let base = vm.opt_int(a, 1, 10)?;
    if base == 10 {
        let n = vm.coerce_num(value)?.map_or(NIL, Value::num);
        return vm.ret(a, &[n]);
    }
    let s = vm.check_str(a, 0)?;
    let radix = check_tonumber_base(base).map_err(|msg| vm.arg_error(1, msg))?;
    vm.pay(fuel::base_tonumber_base(vm.str_len(s)))?;
    let n = parse_in_base(vm.bytes(s, &mut [0; 8]), radix);
    vm.ret(a, &[n.map_or(NIL, Value::num)])
}

/// The name of a value's type, as a string value.
pub fn type_name(v: Value) -> Value {
    match v {
        _ if v.is_num() => Value::heap_str(9, false),
        _ if v.is_str() => Value::heap_str(7, false),
        _ if v.is_table() => Value::short(b"table"),
        _ if v.is_func() => Value::heap_str(8, false),
        _ if v == NIL => Value::short(b"nil"),
        _ if v.is_bool() => Value::heap_str(10, false),
        _ if v.is_user() => Value::heap_str(11, false),
        _ => Value::heap_str(12, false),
    }
}

fn type_(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let value = vm.check_any(a, 0)?;
    vm.ret(a, &[type_name(value)])
}

fn unpack(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let t = vm.check_table(a, 0)?;
    let first = vm.opt_int(a, 1, 1)?;
    let last = match vm.arg(a, 2) {
        NIL => vm.t(t).border(),
        _ => vm.check_int(a, 2)?,
    };
    vm.unpack(t, first, last, a.base)
}

impl Vm {
    /// The first values of `unpack(t)`, with nils behind the last.
    #[inline]
    pub fn unpacked<const N: usize>(&mut self, t: Value) -> R<[Value; N]> {
        let count = self.t(t).border() as usize;
        if count >= MAX_RESULTS {
            return Err(self.error(luagee_core::table::ERR_UNPACK_TOO_MANY));
        }
        self.pay(fuel::table_unpack(count))?;
        let items = &self.tables[t.at()].arr;
        Ok(std::array::from_fn(|i| match items.get(i) {
            Some(value) if i < count => *value,
            _ => NIL,
        }))
    }

    /// Puts `t[first..=last]` at `stack[base..]`.
    pub fn unpack(&mut self, t: Value, first: i64, last: i64, base: usize) -> R<usize> {
        let count = luagee_core::table::plan_unpack(first, last, MAX_RESULTS)
            .map_err(|msg| self.error(msg))?;
        if count == 0 {
            return Ok(0);
        }
        self.pay(fuel::table_unpack(count))?;
        self.reserve(count + base.saturating_sub(self.top))?;
        let table = &self.tables[t.at()];
        let from = num::place(first);
        if let Some(values) = table.arr.get(from..from.wrapping_add(count)) {
            self.stack[base..base + count].copy_from_slice(values);
            return Ok(count);
        }
        for (i, slot) in self.stack[base..base + count].iter_mut().enumerate() {
            *slot = table.get_int(first + i as i64, self.seed);
        }
        Ok(count)
    }
}

fn pcall(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let f = vm.check_any(a, 0)?;
    vm.pay(1_u64)?;
    if vm.depth > CALL_DEPTH || vm.stack_depth > STACK_LIMIT || vm.stack_below_floor() {
        return Err(vm.refuse());
    }
    if vm.releases_tail(f) {
        vm.stack[a.base] = NIL;
    }
    let inner = Args {
        base: a.base + 1,
        n: a.n - 1,
    };
    vm.top = inner.base;
    let calls = vm.trace_depth();
    let outcome = vm.nested_protected(f, inner);
    let given = vm.protected_for(a, outcome, calls);
    vm.trace_cut(calls);
    given
}

impl Vm {
    /// The results of a protected call whose own are at `a.base + 1..`; it was made at depth `calls` of the record.
    pub(in super::super) fn protected_for(
        &mut self,
        a: Args,
        outcome: R<usize>,
        calls: usize,
    ) -> R<usize> {
        match outcome {
            Ok(n) => {
                self.stack[a.base] = TRUE;
                Ok(n + 1)
            }
            Err(thrown) => {
                let error = self.caught_for(thrown, calls)?;
                self.ret(a, &[FALSE, error])
            }
        }
    }

    /// What `xpcall`'s handler makes of an error; an error in the handler ends as LuaJIT words it.
    pub fn handled(&mut self, handler: Value, thrown: Thrown) -> R<Value> {
        // Whatever was said of the call that failed is nothing to this one.
        self.x.said = Said::Nothing;
        let err_depth = self.x.err_depth;
        let error = self.caught(thrown)?;
        // There is no room for the handler's own call either; the library's functions need none.
        if self.x.deep && !(handler.is_func() && self.funcs[handler.at()].proto >= NATIVE) {
            return Ok(self.str(core_base::ERR_ERROR_IN_ERROR_HANDLING.as_bytes()));
        }
        let prev_depth = self.depth;
        if err_depth != u32::MAX {
            self.depth = err_depth;
        }
        let needs_c = self.needs_caller_c_depth(handler);
        let called = if needs_c {
            self.enter_c().and_then(|()| {
                let r = self.nested_quick(handler, &[error]);
                self.leave_c();
                r
            })
        } else {
            self.nested_quick(handler, &[error])
        };
        self.depth = prev_depth;
        match called {
            Err(thrown) if self.is_spent() => Err(thrown),
            Err(thrown) => {
                _ = self.caught(thrown)?;
                Ok(self.str(core_base::ERR_ERROR_IN_ERROR_HANDLING.as_bytes()))
            }
            given => given,
        }
    }

    /// The same for the call at depth `calls` of the record.
    pub fn handled_for(&mut self, handler: Value, thrown: Thrown, calls: usize) -> R<Value> {
        let thrown = self.place_by_record(thrown, calls);
        self.handled(handler, thrown)
    }

    /// The same with the result on the stack.
    pub(in super::super) fn handle_error_for(
        &mut self,
        handler: Value,
        thrown: Thrown,
        calls: usize,
    ) -> R<usize> {
        let base = self.top;
        let given = self.handled_for(handler, thrown, calls)?;
        self.ret(Args { base, n: 1 }, &[given])
    }
}

fn xpcall(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let f = vm.check_any(a, 0)?;
    let handler = vm.arg(a, 1);
    if !handler.is_func() {
        return Err(vm.type_error(a, 1, "function"));
    }
    vm.pay(1 + fuel::copy_values(a.n.saturating_sub(2)))?;
    if vm.depth > CALL_DEPTH || vm.stack_depth > STACK_LIMIT || vm.stack_below_floor() {
        return Err(vm.refuse());
    }
    if vm.releases_tail(f) {
        vm.stack[a.base] = NIL;
    }
    let inner = Args {
        base: a.base + 2,
        n: a.n - 2,
    };
    vm.top = inner.base;
    let calls = vm.trace_depth();
    let trace_xpcall = vm.handler_needs_trace(handler);
    if trace_xpcall {
        vm.x.trace.xpcall_depth = vm.x.trace.xpcall_depth.saturating_add(1);
    }
    let outcome = vm.nested_protected(f, inner);
    if trace_xpcall {
        vm.x.trace.xpcall_depth = vm.x.trace.xpcall_depth.saturating_sub(1);
    }
    let n = match outcome {
        Ok(n) => {
            vm.stack[a.base] = TRUE;
            n
        }
        Err(thrown) => {
            vm.top = inner.base;
            let n = vm.handle_error_for(handler, thrown, calls)?;
            vm.trace_cut(calls);
            vm.stack[a.base] = FALSE;
            n
        }
    };
    vm.stack.copy_within(inner.base..inner.base + n, a.base + 1);
    Ok(n + 1)
}

/// `tostring` as a function: everything `__tostring` returns, which nobody asks for a string.
fn tostring(vm: &mut Vm, me: Value, a: Args) -> R<usize> {
    let value = vm.check_any(a, 0)?;
    if value.is_str() {
        return vm.ret(a, &[value]);
    }
    match vm.metamethod(value, Tm::ToString) {
        NIL => {
            let text = if value.is_num() {
                vm.num_to_str(value.f())?
            } else {
                vm.tostring_raw(value)
            };
            vm.ret(a, &[text])
        }
        handler => {
            vm.pay(1_u64)?;
            vm.top = a.base + 1;
            let (handler, call_args) = vm
                .callable(handler, Args { n: 1, ..a })
                .map_err(|e| vm.finish_native_error(e))?;
            vm.nested_replacing(me, handler, call_args)
                .map_err(|e| vm.nowhere_replaced(e))
        }
    }
}

/// `package.seeall(module)`: the globals show through the module's table.
fn seeall(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let module = vm.check_table(a, 0)?;
    let mut meta = Value::table(vm.t(module).meta);
    if meta.at() == 0 {
        vm.pay(fuel::TABLE_COST)?;
        meta = vm.table_with(0, 1)?;
        vm.set_any_meta(module, meta)?;
    }
    let globals = vm.environment();
    vm.put_any(meta, Tm::Index.name(), globals)?;
    Ok(0)
}
