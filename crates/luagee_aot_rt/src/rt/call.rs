//! Dynamic calls: arguments on the stack, results in their place.

use super::error::{Kind, R, Thrown};
use super::facts::Way;
use super::value::{NIL, Value};
use super::{CALL, CALL_DEPTH, NATIVE, STACK_LIMIT, Tm, Vm};

/// `n` values at `stack[base..]`: a call's arguments, then its results.
#[derive(Clone, Copy, Debug)]
pub struct Args {
    pub base: usize,
    pub n: usize,
}

/// A function called through its value: itself, for what it captured, and its arguments. The results replace the
/// arguments; their count is returned.
pub type Entry = fn(&mut Vm, Value, Args) -> R<usize>;

/// A function called through its value with at most three arguments, for its first result: all in registers. The last
/// parameter says how many arguments there are; the others are nil.
pub type Quick = fn(&mut Vm, Value, Value, Value, Value, u32) -> R<Value>;

/// [`Quick`] by way of the stack: for library functions and those that take any number of arguments.
pub fn spill(vm: &mut Vm, me: Value, x: Value, y: Value, z: Value, n: u32) -> R<Value> {
    let a = Args {
        n: n as usize,
        ..vm.args(&[x, y, z])?
    };
    let n = vm.call(me, a)?;
    Ok(vm.result(a, n))
}

/// Entry for a program function intentionally left uncompiled: runs its lowered bytecode in the
/// evaluator seamlessly.
#[cfg(feature = "open")]
pub fn evaluated(vm: &mut Vm, me: Value, a: Args) -> R<usize> {
    super::dynamic::evaluate(vm, me, a, Way::Evaluated)
}

/// Resumable coroutine entry for an uncompiled program function.
#[cfg(feature = "open")]
pub fn evaluated_suspendable(cx: super::async_rt::Cx, me: Value, a: Args) -> super::async_rt::Body {
    super::dynamic::evaluate_suspendable(cx, me, a, Way::Evaluated)
}

/// How much compiled code knows of an operation it has the runtime do.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Trust {
    /// It may call anybody, with anything.
    #[default]
    None,
    /// It calls whom that knows, with what it knows; those may call anybody.
    Called,
    /// Nobody it does not know runs in it.
    All,
}

/// What the evaluator says of the function of the library that it is about to call, if values pass into or out of a
/// coroutine there. Only that function asks, and before it does anything else.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Said {
    #[default]
    Nothing,
    /// Nobody goes by what the coroutine gives.
    Ignores,
    /// Compiled code goes by what the coroutine is given.
    Relies,
}

/// The entry of a reserved function not made yet, and of one that is gone.
pub(super) fn unset(_: &mut Vm, _: Value, _: Args) -> R<usize> {
    unreachable!("a function called before it was made or after it was collected")
}

/// How many handlers a call may lead through, each called by way of the next one's `__call`.
const HANDLERS: usize = 100;

/// Unpacks up to three arguments into register slots plus argument count for `quick` calls.
#[inline(always)]
fn unpack_quick(values: &[Value]) -> (Value, Value, Value, u32) {
    let get = |i: usize| values.get(i).copied().unwrap_or(NIL);
    (get(0), get(1), get(2), values.len() as u32)
}

impl Vm {
    /// Puts values on the stack for a call.
    #[inline(always)]
    pub fn args(&mut self, values: &[Value]) -> R<Args> {
        self.reserve(values.len())?;
        let base = self.top;
        self.stack[base..base + values.len()].copy_from_slice(values);
        Ok(Args {
            base,
            n: values.len(),
        })
    }

    /// Calls `f`'s entry, enforcing the shared `MAX_C_DEPTH` guard centrally on every non-resumable library function.
    #[inline(always)]
    fn call_entry(&mut self, f: Value, a: Args) -> R<usize> {
        let func = &self.funcs[f.at()];
        let entry = func.entry;
        let proto = func.proto;
        if proto > super::HOSTED && !super::lib::is_resumable(Value::func(proto - NATIVE)) {
            self.with_c(|vm| entry(vm, f, a))
        } else {
            entry(self, f, a)
        }
    }

    /// Calls a value with arguments at the top of the stack.
    #[inline(always)]
    pub fn call(&mut self, f: Value, a: Args) -> R<usize> {
        if !f.is_func() {
            return self.call_value(f, a);
        }
        self.top = a.base + a.n;
        let n = self.call_entry(f, a);
        self.top = a.base;
        n
    }

    /// The same for code that nobody vouches for, or that may call anybody: a function of the program's own runs as
    /// compiled if what the compiler took for true is.
    #[inline]
    pub fn call_any(&mut self, f: Value, a: Args) -> R<usize> {
        if self.is_watching() {
            self.call_watched(f, a)
        } else {
            self.call(f, a)
        }
    }

    #[inline(never)]
    fn call_watched(&mut self, f: Value, a: Args) -> R<usize> {
        let (f, a) = if f.is_func() {
            (f, a)
        } else {
            self.top = a.base;
            self.callable(f, a)?
        };
        self.top = a.base + a.n;
        let trust = std::mem::take(&mut self.x.trust);
        self.x.maker = std::mem::take(&mut self.x.told);
        let n = match self.way(f, a, false)? {
            Way::Compiled => self.call_entry(f, a),
            way => self.evaluate(f, a, way),
        };
        self.x.trust = trust;
        self.top = a.base;
        n
    }

    /// Calls a value with at most three arguments for its first result.
    #[inline(always)]
    pub fn quick(&mut self, f: Value, x: Value, y: Value, z: Value, n: u32) -> R<Value> {
        if !f.is_func() {
            return spill(self, f, x, y, z, n);
        }
        (self.funcs[f.at()].quick)(self, f, x, y, z, n)
    }

    /// The same for anybody.
    #[inline]
    pub fn quick_any(&mut self, f: Value, x: Value, y: Value, z: Value, n: u32) -> R<Value> {
        if self.is_watching() {
            self.quick_watched(f, x, y, z, n)
        } else {
            self.quick(f, x, y, z, n)
        }
    }

    /// A function that need not be looked at again gets its arguments in registers, any other on the stack.
    #[inline(never)]
    fn quick_watched(&mut self, f: Value, x: Value, y: Value, z: Value, n: u32) -> R<Value> {
        let given = [x, y, z];
        let is_vetted = given
            .get(..n as usize)
            .is_some_and(|given| f.is_func() && self.is_vetted(f, given, false));
        if !is_vetted {
            let a = Args {
                n: n as usize,
                ..self.args(&given)?
            };
            let n = self.call_watched(f, a)?;
            return Ok(self.result(a, n));
        }
        let (top, trust) = (self.top, std::mem::take(&mut self.x.trust));
        self.x.maker = std::mem::take(&mut self.x.told);
        let given = self.quick(f, x, y, z, n);
        (self.top, self.x.trust) = (top, trust);
        given
    }

    #[cold]
    #[inline(never)]
    fn call_value(&mut self, f: Value, a: Args) -> R<usize> {
        self.top = a.base;
        let (f, a) = self.callable(f, a)?;
        self.call(f, a)
    }

    /// The function a call of any value goes to, and its arguments: `__call` gets the value before the others.
    pub(super) fn callable(&mut self, mut f: Value, mut a: Args) -> R<(Value, Args)> {
        for _ in 0..HANDLERS {
            if f.is_func() {
                return Ok((f, a));
            }
            let handler = self.metamethod(f, Tm::Call);
            if handler == NIL {
                self.x.err = f;
                return Err(self.thrown(Kind::NotCallable));
            }
            self.pay(1 + luagee_core::fuel::copy_values(a.n))?;
            self.reserve(a.base + a.n + 1 - self.top.min(a.base))?;
            self.stack.copy_within(a.base..a.base + a.n, a.base + 1);
            self.stack[a.base] = f;
            a.n += 1;
            f = handler;
        }
        Err(self.thrown(Kind::CallsLoop))
    }

    /// The same function for who only asks; nil where the call fails.
    #[cold]
    pub(super) fn function_of(&self, mut f: Value) -> Value {
        for _ in 0..HANDLERS {
            if f.is_func() || f == NIL {
                return f;
            }
            f = self.metamethod(f, Tm::Call);
        }
        NIL
    }

    /// Resolves `called` (following any `__call` metamethod chain) and returns its function `proto`, if callable.
    #[inline(always)]
    fn resolved_proto(&self, called: Value) -> Option<u32> {
        let f = if called.is_func() {
            called
        } else {
            self.function_of(called)
        };
        f.is_func().then(|| self.funcs[f.at()].proto)
    }

    /// Whether a tail call to `called` releases the caller's frame before running.
    #[inline]
    pub fn releases_tail(&self, called: Value) -> bool {
        self.resolved_proto(called).is_some_and(|proto| {
            proto < super::NATIVE || super::lib::releases_tail(Value::func(proto - super::NATIVE))
        })
    }

    /// Whether a tail call to `target` (already resolved to a function) replaces the caller's trace frame.
    #[inline]
    pub(super) fn replaces_tail_frame(&self, target: Value) -> bool {
        if !target.is_func() {
            return false;
        }
        let proto = self.funcs[target.at()].proto;
        proto < super::NATIVE || super::lib::replaces_tail_frame(Value::func(proto - super::NATIVE))
    }

    /// Whether a tail call to `called` eliminates the caller's logical Lua frame depth.
    #[inline]
    pub fn tail_reduces_depth(&self, called: Value) -> bool {
        self.resolved_proto(called).is_some_and(|proto| {
            proto < super::NATIVE
                || super::lib::tail_reduces_depth(Value::func(proto - super::NATIVE))
        })
    }

    /// Whether calling `called` from a non-resumable native, host callback, or `xpcall` handler needs the caller to
    /// increment `c_depth` (true for Lua functions and the 8 resumable builtins; false for host functions and
    /// non-resumable library functions, which enforce `enter_c` centrally on entry, and for non-callable values).
    #[inline]
    pub(crate) fn needs_caller_c_depth(&self, called: Value) -> bool {
        self.resolved_proto(called).is_some_and(|proto| {
            proto < super::NATIVE
                || (proto != super::HOSTED
                    && super::lib::is_resumable(Value::func(proto - super::NATIVE)))
        })
    }

    #[inline(always)]
    fn with_caller_c<T>(&mut self, f: Value, body: impl FnOnce(&mut Self) -> R<T>) -> R<R<T>> {
        let needs_c = self.needs_caller_c_depth(f);
        if needs_c {
            self.enter_c()?;
        }
        let res = body(self);
        if needs_c {
            self.leave_c();
        }
        Ok(res)
    }

    /// Invokes `f` from a non-resumable native, enforcing `MAX_C_DEPTH` and preserving unlocated native errors
    /// so the enclosing builtin's Lua call site prepends `file:line:` (matching `call_meta` in the interpreter).
    pub(crate) fn native_invoke(&mut self, f: Value, values: &[Value]) -> R<Value> {
        let (is_lua, res) = if !f.is_func() {
            let a = self.args(values)?;
            let prev_top = self.top;
            self.top = a.base;
            let resolved = self.callable(f, a);
            self.top = prev_top;
            let (f, a) = match resolved {
                Ok(pair) => pair,
                Err(e) => return Err(self.finish_native_error(e)),
            };
            let is_lua = self.is_lua_func(f);
            let res = self.with_caller_c(f, |vm| vm.nested_inner(f, a, true, None))?;
            (is_lua, res.map(|n| self.result(a, n)))
        } else {
            let is_lua = self.is_lua_func(f);
            let res = self.with_caller_c(f, |vm| vm.nested_quick(f, values))?;
            (is_lua, res)
        };
        res.map_err(|e| {
            if is_lua {
                self.nowhere(e)
            } else {
                self.finish_native_error(e)
            }
        })
    }

    /// Calls `f` with `a` from a non-resumable native or host entry, enforcing `MAX_C_DEPTH`.
    pub(crate) fn native_nested(&mut self, f: Value, a: Args) -> R<usize> {
        let (f, a) = if f.is_func() {
            (f, a)
        } else {
            self.callable(f, a)?
        };
        let is_lua = self.is_lua_func(f);
        let res = self.with_caller_c(f, |vm| vm.nested_inner(f, a, false, None))?;
        if is_lua {
            res.map_err(|e| self.finish_host_lua_error(e))
        } else {
            res
        }
    }

    /// From here on compiled code knows whom the operation under way calls, and with what; not whom those call.
    #[inline(always)]
    pub fn vouch(&mut self) {
        self.x.trust = Trust::Called;
    }

    /// Nobody it does not know runs in the operation, so nobody asks who called whom.
    #[inline(always)]
    pub fn hush(&mut self) {
        self.x.trust = Trust::All;
    }

    /// The operation is over.
    #[inline(always)]
    pub fn doubt(&mut self) {
        self.x.trust = Trust::None;
    }

    /// The same when it failed.
    #[cold]
    pub fn doubt_after(&mut self, thrown: Thrown) -> Thrown {
        self.doubt();
        thrown
    }

    /// Whether anybody may ask who called whom while what runs now is under way.
    #[inline(always)]
    pub(super) fn is_traced(&self) -> bool {
        self.x.program.traced && self.x.trust != Trust::All
    }

    /// Whether compiled code vouches for what the runtime calls: all it goes by is true, still.
    #[inline(always)]
    pub(super) fn is_vouched(&self) -> bool {
        self.x.trust != Trust::None && !self.x.broken
    }

    /// Whether `f` is a Lua function (whose entry adds `CALL` to `depth` itself).
    #[inline(always)]
    pub(super) fn is_lua_func(&self, f: Value) -> bool {
        f.is_func() && self.funcs[f.at()].proto < NATIVE
    }

    /// Whether `f` (after resolving any `__call` metamethod chain) is a Lua function.
    #[inline(always)]
    pub(crate) fn resolves_to_lua(&self, f: Value) -> bool {
        self.resolved_proto(f).is_some_and(|proto| proto < NATIVE)
    }

    /// Extra native stack units charged by `nested*` / `async_rt::enter` when calling `called` without adding a
    /// logical Lua frame: Lua functions add `CALL` on entry themselves, `pcall`/`xpcall` add `CALL` in
    /// `nested_protected`, and non-resumable natives (including `coroutine.wrap`, `coroutine.resume`, and host
    /// callbacks) are bounded by `MAX_C_DEPTH` and their Lua callees. Only the remaining resumable builtins can
    /// recurse natively without entering Lua or `c_depth`, so charge a small frame fee for them.
    #[inline]
    pub(super) fn nested_stack_cost(&self, called: Value) -> u32 {
        let Some(proto) = self.resolved_proto(called) else {
            return 0;
        };
        if proto < NATIVE || proto == super::HOSTED {
            return 0;
        }
        let builtin = Value::func(proto - NATIVE);
        if super::lib::is_resumable(builtin)
            && !matches!(
                super::lib::describe(builtin),
                Some(("_G", "pcall" | "xpcall"))
            )
        {
            4
        } else {
            0
        }
    }

    #[inline(always)]
    fn dispatch_vouched<T>(
        &mut self,
        vouched: impl FnOnce(&mut Self) -> R<T>,
        any: impl FnOnce(&mut Self) -> R<T>,
    ) -> R<T> {
        if self.is_vouched() {
            let trust = std::mem::take(&mut self.x.trust);
            let res = vouched(self);
            self.x.trust = trust;
            res
        } else {
            any(self)
        }
    }

    #[inline(always)]
    fn run_protected<T>(&mut self, f: Value, body: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let (depth, stack_depth) = (self.depth, self.stack_depth);
        let is_lua = self.is_lua_func(f);
        if (is_lua && depth >= CALL_DEPTH)
            || depth > CALL_DEPTH
            || stack_depth >= STACK_LIMIT
            || self.stack_below_floor()
        {
            return Err(self.refuse());
        }
        self.depth = depth + CALL;
        self.stack_depth = if is_lua {
            stack_depth
        } else {
            stack_depth + CALL
        };
        self.entered(f);
        let res = body(self);
        if res.is_err() {
            self.note_err_depth(u64::from(self.depth));
        }
        self.left(&res);
        self.depth = depth;
        self.stack_depth = stack_depth;
        res
    }

    /// Whether the runtime can call a function from here and have it run. The library's and the host's take no level.
    pub(super) fn has_room_for(&self, f: Value) -> bool {
        let level = if self.resolves_to_lua(f) { CALL } else { 0 };
        (level == 0 || self.depth + level <= CALL_DEPTH)
            && self.stack_depth + level <= STACK_LIMIT
            && self.x.c_depth + 2 <= super::MAX_C_DEPTH
    }

    #[inline(always)]
    fn run_nested<T>(
        &mut self,
        f: Value,
        count_native_stack: bool,
        replace: Option<Value>,
        body: impl FnOnce(&mut Self) -> R<T>,
    ) -> R<T> {
        let (depth, stack_depth) = (self.depth, self.stack_depth);
        let is_lua = self.resolves_to_lua(f);
        if (is_lua && depth >= CALL_DEPTH) || stack_depth >= STACK_LIMIT || self.stack_below_floor()
        {
            return Err(self.refuse());
        }
        self.depth = depth;
        self.stack_depth = if !count_native_stack {
            stack_depth
        } else {
            stack_depth + self.nested_stack_cost(f)
        };
        let replaced = match replace {
            Some(wrapper) => self.entered_replacing(wrapper, f),
            None => {
                self.entered(f);
                None
            }
        };
        let res = body(self);
        match replace {
            Some(_) => self.left_replacing(replaced, &res),
            None => self.left(&res),
        }
        self.depth = depth;
        self.stack_depth = stack_depth;
        res
    }

    /// What was said of a protected call holds for the one that it makes, if that is one to say it of.
    #[inline(always)]
    pub(super) fn pass_on(&mut self, f: Value) {
        if self.x.said != Said::Nothing {
            self.pass_on_to(f);
        }
    }

    #[cold]
    #[inline(never)]
    fn pass_on_to(&mut self, f: Value) {
        if !self.library_function(f).is_some_and(super::lib::resumes) {
            self.x.said = Said::Nothing;
        }
    }

    /// Refuses a call for which there is no room. What was said of it is nothing to any other.
    #[cold]
    pub(super) fn refuse(&mut self) -> Thrown {
        self.x.said = Said::Nothing;
        self.x.vouched = 0;
        Thrown
    }

    /// The library's function that a value is, by its fixed index.
    #[inline(always)]
    pub(super) fn library_function(&self, f: Value) -> Option<Value> {
        let proto = f.is_func().then(|| self.funcs[f.at()].proto);
        let index = proto.filter(|proto| *proto > super::HOSTED);
        index.map(|proto| Value::func(proto - NATIVE))
    }

    /// A protected call (`pcall`/`xpcall`), counting one extra frame for the protected boundary matching the interpreter.
    pub fn nested_protected(&mut self, f: Value, a: Args) -> R<usize> {
        if self.depth > CALL_DEPTH || self.stack_depth >= STACK_LIMIT || self.stack_below_floor() {
            return Err(self.refuse());
        }
        self.pass_on(f);
        let (f, a) = if f.is_func() {
            (f, a)
        } else {
            self.top = a.base;
            self.callable(f, a)?
        };
        self.run_protected(f, |vm| {
            vm.dispatch_vouched(|vm| vm.call(f, a), |vm| vm.call_any(f, a))
        })
    }

    /// A call from the runtime itself, one level deeper (without double-counting Lua functions whose entries add `CALL`).
    pub fn nested(&mut self, f: Value, a: Args) -> R<usize> {
        self.nested_inner(f, a, true, None)
    }

    /// Like [`Vm::nested`], replacing a top-of-stack `wrapper` trace entry in place.
    pub(super) fn nested_replacing(&mut self, wrapper: Value, f: Value, a: Args) -> R<usize> {
        self.nested_inner(f, a, true, Some(wrapper))
    }

    fn nested_inner(
        &mut self,
        f: Value,
        a: Args,
        count_native_stack: bool,
        replace: Option<Value>,
    ) -> R<usize> {
        self.run_nested(f, count_native_stack, replace, |vm| {
            vm.dispatch_vouched(|vm| vm.call(f, a), |vm| vm.call_any(f, a))
        })
    }

    /// The first result of a nested call; its errors get no position.
    pub fn invoke(&mut self, f: Value, values: &[Value]) -> R<Value> {
        self.nested_quick(f, values).map_err(|e| self.nowhere(e))
    }

    /// The first result of a protected call (`pcall`/`xpcall`) with at most three arguments.
    #[inline]
    pub fn nested_quick_protected(&mut self, f: Value, values: &[Value]) -> R<Value> {
        if !f.is_func() {
            let a = self.args(values)?;
            let n = self.nested_protected(f, a)?;
            return Ok(self.result(a, n));
        }
        let (x, y, z, n) = unpack_quick(values);
        self.run_protected(f, |vm| {
            vm.dispatch_vouched(
                |vm| vm.quick(f, x, y, z, n),
                |vm| vm.quick_any(f, x, y, z, n),
            )
        })
    }

    /// The first result of a call with at most three arguments, one level deeper (without double-counting Lua entries).
    #[inline]
    pub fn nested_quick(&mut self, f: Value, values: &[Value]) -> R<Value> {
        let (x, y, z, n) = unpack_quick(values);
        self.run_nested(f, true, None, |vm| {
            vm.dispatch_vouched(
                |vm| vm.quick(f, x, y, z, n),
                |vm| vm.quick_any(f, x, y, z, n),
            )
        })
    }

    /// The first of a call's results.
    #[inline(always)]
    pub fn result(&self, a: Args, n: usize) -> Value {
        if n > 0 { self.stack[a.base] } else { NIL }
    }

    /// The first `K` of a call's results, nil where it had fewer.
    #[inline(always)]
    pub fn results<const K: usize>(&self, a: Args, n: usize) -> [Value; K] {
        // A few values one by one are quicker than a copy of any length.
        std::array::from_fn(|i| if i < n { self.stack[a.base + i] } else { NIL })
    }

    /// Argument `i`, nil when missing.
    #[inline(always)]
    pub fn arg(&self, a: Args, i: usize) -> Value {
        if i < a.n { self.stack[a.base + i] } else { NIL }
    }

    /// The arguments (or results) themselves.
    #[inline(always)]
    pub fn values(&self, a: Args) -> &[Value] {
        &self.stack[a.base..a.base + a.n]
    }

    /// Returns values from an [`Entry`].
    #[inline(always)]
    pub fn ret(&mut self, a: Args, values: &[Value]) -> R<usize> {
        self.stack[a.base..a.base + values.len()].copy_from_slice(values);
        Ok(values.len())
    }

    /// Returns any number of values from an [`Entry`].
    pub fn ret_many(&mut self, a: Args, values: &[Value]) -> R<usize> {
        let end = a.base + values.len();
        if end + super::MARGIN > self.stack.len() {
            self.stretch(end)?;
        }
        self.ret(a, values)
    }
}
