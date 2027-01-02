//! Running a compiled program from Rust.
//!
//! The types and methods have the names and meanings of the interpreter's own embedding interface (`luagee`), so a
//! host changes where it imports them from. What differs is where code comes from: [`Lua::load`] finds the chunk that
//! was compiled ahead of time from the same name and text. Any other it runs as the interpreter does if the program was
//! compiled to load more, and refuses if not.
//!
//! A host function is given values, never references into the program; what it keeps beyond its call it [pins].
//!
//! Lua's calls are calls of Rust functions here, so a program needs the stack for as many of them as its limits allow:
//! a host runs it on a thread with [`stack_size`] bytes.
//!
//! Whoever catches a panic of the host's own code can go on, be it a function of the host around [`Vm::call`]: the calls
//! that it ended are over. (The interpreter retires after any.) Only where it came in the middle of something that
//! nobody can put back is the state *retired*, and refuses everything from then on: in a coroutine, in a
//! [`MissingReadObserver`], or as a collection dropped a value of the host.
//!
//! [pins]: Vm::pin

use std::cell::{Cell, OnceCell};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

pub use luagee_core::{
    Error, Keys, Limit, Limits, LimitsError, Loader, MathMode, ModuleName, ModuleNameError, number,
};

use crate::rt::dynamic::is_loaded;
use crate::rt::{
    self, CALL, CALL_DEPTH, Func, GLOBALS, Globals, HOSTED, NATIVE, Program, Proto, R, STACK_LIMIT,
    UserData,
};

pub use crate::rt::{Args, PrintSink};

/// Native stack reservation per logical call frame for hosts and unoptimized binaries. Sized
/// conservatively so unoptimized (`-O0`) and mixed-profile hosts (such as
/// `[profile.dev.package."*"] opt-level = 3` with an unoptimized host crate) keep headroom even
/// for large unoptimized frames, backed by real-stack headroom charge adjustment for larger bodies.
pub(crate) const CALL_STACK: usize = 256 << 10;

/// Compact native stack reservation per call frame for standalone binaries compiled with
/// optimizations (`-O1` and above), keeping default limits within a 1.5 GiB virtual-memory cap.
pub(crate) const COMPACT_CALL_STACK: usize = 100 << 10;

pub(crate) fn stack_size_with(limits: &Limits, per_call: usize) -> usize {
    let budget_calls = (rt::native_stack_budget(limits.call_depth) / CALL) as usize;
    budget_calls.saturating_add(36).saturating_mul(per_call)
}

/// The stack a thread needs to run programs under some limits. Pages it never reaches cost nothing.
#[must_use]
pub fn stack_size(limits: &Limits) -> usize {
    stack_size_with(limits, CALL_STACK)
}

/// An object of one interpreter, by its value.
macro_rules! handles {
    ($($(#[$doc:meta])* $name:ident),*) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub(crate) rt::Value);
    )*};
}

handles!(
    /// A string.
    StrId,
    /// A table.
    TableId,
    /// A function.
    FuncId,
    /// A userdata.
    UserdataId,
    /// A coroutine.
    ThreadId
);

/// A Lua value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Nil,
    Boolean(bool),
    Number(f64),
    String(StrId),
    Table(TableId),
    Function(FuncId),
    Userdata(UserdataId),
    Thread(ThreadId),
}

impl From<rt::Value> for Value {
    #[inline]
    fn from(v: rt::Value) -> Value {
        match v {
            _ if v.is_num() => Value::Number(v.f()),
            rt::NIL => Value::Nil,
            rt::TRUE => Value::Boolean(true),
            rt::FALSE => Value::Boolean(false),
            _ if v.is_str() => Value::String(StrId(v)),
            _ if v.is_table() => Value::Table(TableId(v)),
            _ if v.is_func() => Value::Function(FuncId(v)),
            _ if v.is_user() => Value::Userdata(UserdataId(v)),
            _ => Value::Thread(ThreadId(v)),
        }
    }
}

impl From<Value> for rt::Value {
    #[inline]
    fn from(v: Value) -> rt::Value {
        match v {
            Value::Nil => rt::NIL,
            Value::Boolean(b) => rt::Value::bool(b),
            Value::Number(n) => rt::Value::canonical_num(n),
            Value::String(StrId(v))
            | Value::Table(TableId(v))
            | Value::Function(FuncId(v))
            | Value::Userdata(UserdataId(v))
            | Value::Thread(ThreadId(v)) => v,
        }
    }
}

impl Args {
    #[must_use]
    #[inline]
    pub fn len(self) -> usize {
        self.n
    }

    #[must_use]
    #[inline]
    pub fn is_empty(self) -> bool {
        self.n == 0
    }
}

/// Why a host function gives up. The raised value itself waits in the interpreter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
#[non_exhaustive]
pub enum LuaError {
    Runtime,
    /// Nothing in the program can catch it.
    Limit(Limit),
}

/// When the collector runs besides when it is due.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GcStress {
    #[default]
    Off,
    Incremental,
    Full,
}

/// Receives the first watched namespace crossed by a lookup and its missing string key.
/// This trusted callback must do bounded work. It cannot access the VM, return a script value,
/// or affect fuel. Wall/CPU profiling overhead is outside the script's resource accounting.
/// A panic of it retires the state: loops that read may have taken the items out of their tables.
pub type MissingReadObserver = Arc<dyn Fn(TableId, &[u8]) + Send + Sync>;

/// Maximum number of tables that [`Vm::observe_missing_reads`] can watch at once.
pub const MAX_OBSERVED_TABLES: usize = 16;

/// A function of the host: it reads its arguments, gives its results to [`Vm::results`] and returns that count.
pub type HostFunction = Arc<dyn Fn(&mut Vm<'_>, Args) -> Result<usize, LuaError> + Send + Sync>;

/// The state as a host function sees it.
pub struct Vm<'a> {
    vm: &'a mut rt::Vm,
    /// Where the running function's results go.
    base: usize,
}

struct HostScope<'a> {
    vm: &'a mut rt::Vm,
    depth: u32,
    stack_depth: u32,
    prev_here: rt::Site,
    /// The function that runs, and whether it was taken from its place.
    at: usize,
    lent: bool,
    function: Option<HostFunction>,
}

impl Drop for HostScope<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.lent {
            self.vm.x.hosted.give_back(self.at, self.function.take());
        }
        self.vm.x.hosting = self.vm.x.hosting.saturating_sub(1);
        self.vm.depth = self.depth;
        self.vm.stack_depth = self.stack_depth;
        self.vm.restore_here(self.prev_here);
        self.vm.leave_c();
    }
}

/// A call that a function of the host makes, which may go on whatever way that ends.
struct NestedCallScope<'a> {
    vm: &'a mut rt::Vm,
    prev_floor: rt::StackGuard,
    prev_here: rt::Site,
    top: usize,
    before: rt::Underway,
    /// The error the function had kept, which waits for the end of the call.
    kept: Option<rt::Fault>,
    completed: bool,
}

impl NestedCallScope<'_> {
    /// Ends the call where it did not panic. The kept error is for the caller to put back, if there is no new one.
    fn complete(mut self) -> Option<rt::Fault> {
        self.completed = true;
        self.kept.take()
    }
}

impl Drop for NestedCallScope<'_> {
    fn drop(&mut self) {
        if self.completed {
            // Also the calls that an error came through are over.
            self.vm.trace_cut(self.before.calls());
        } else {
            self.vm.abandon(&self.before);
            if let Some(kept) = self.kept.take() {
                self.vm.resume_error(kept);
            }
        }
        self.vm.restore_stack_floor(self.prev_floor);
        self.vm.restore_here(self.prev_here);
        self.vm.top = self.top;
    }
}

/// What the host has the state do while nothing else is under way.
struct EntryScope<'a> {
    vm: &'a mut rt::Vm,
    prev_floor: rt::StackGuard,
    top: usize,
    before: rt::Underway,
    completed: bool,
}

impl EntryScope<'_> {
    fn new(vm: &mut rt::Vm, prev_floor: rt::StackGuard) -> EntryScope<'_> {
        debug_assert!(
            vm.is_idle(),
            "the last call left something: {:?}",
            vm.underway()
        );
        EntryScope {
            prev_floor,
            top: vm.top,
            before: vm.underway().unvouched(),
            completed: false,
            vm,
        }
    }

    /// Runs what the host does, and returns what that gives.
    fn run<T>(mut self, f: impl FnOnce(&mut Vm<'_>) -> T) -> T {
        let done = f(&mut Vm {
            vm: self.vm,
            base: self.top,
        });
        self.completed = true;
        done
    }
}

impl Drop for EntryScope<'_> {
    fn drop(&mut self) {
        self.vm.restore_stack_floor(self.prev_floor);
        self.vm.top = self.top;
        self.vm.x.c_depth = 0;
        if !self.completed {
            self.vm.abandon(&self.before);
            self.vm.x.hosting = 0;
            self.vm.forget_error();
            self.vm.trace_end();
            self.vm.fuel.fill(rt::ENDLESS);
        }
    }
}

/// The code of every host function: which one it is, its first captured value says.
fn enter(vm: &mut rt::Vm, me: rt::Value, a: Args) -> R<usize> {
    if vm.x.retired {
        return Err(vm.end(Limit::FuelPerCall));
    }
    let at = vm.funcs[me.at()].up[0].f() as usize;
    let (depth, stack_depth) = (vm.depth, vm.stack_depth);
    if stack_depth >= STACK_LIMIT || vm.stack_below_floor() {
        return Err(rt::Thrown);
    }
    // Nothing the host can see happens once the fuel has ended (caller AST Call already paid 1).
    vm.burn(0)?;
    vm.finalize_waiting(&[me])?;
    vm.enter_c()?;
    let prev_here = vm.save_here();
    vm.x.hosting += 1;
    let (function, lent) = vm.x.hosted.lend(at);
    let n = {
        let scope = HostScope {
            vm,
            depth,
            stack_depth,
            prev_here,
            at,
            lent,
            function: Some(function),
        };
        let function = scope
            .function
            .as_ref()
            .expect("given back only when dropped");
        function(
            &mut Vm {
                vm: scope.vm,
                base: a.base,
            },
            a,
        )
    };
    if vm.x.retired {
        return Err(vm.end(Limit::FuelPerCall));
    }
    match n {
        // An error in what it called may have ended with it.
        Ok(_) => vm.forget_error(),
        // Whatever it called since it was told so.
        Err(LuaError::Limit(limit)) => return Err(vm.end(limit)),
        Err(LuaError::Runtime) => {}
    }
    n.map_err(|_| rt::Thrown)
}

impl Vm<'_> {
    #[inline]
    fn check_active(&self) -> Result<(), LuaError> {
        if self.vm.x.retired {
            Err(LuaError::Runtime)
        } else {
            Ok(())
        }
    }

    #[inline]
    fn spent<T>(&self, result: R<T>) -> Result<T, LuaError> {
        result.map_err(|_| self.raised())
    }

    /// Spends fuel for the host's own work, if the program counts any.
    ///
    /// # Errors
    ///
    /// The end of the fuel.
    #[inline]
    pub fn charge_fuel(&mut self, fuel: u64) -> Result<(), LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(fuel);
        self.spent(paid)
    }

    /// Argument `i`, nil when it was not given.
    #[must_use]
    #[inline]
    pub fn arg(&self, args: Args, i: usize) -> Value {
        if self.vm.x.retired {
            return Value::Nil;
        }
        self.vm.arg(args, i).into()
    }

    /// Gives a host function's results.
    ///
    /// # Errors
    ///
    /// The table of globals, which code is not told that it may be given.
    #[inline]
    pub fn results(&mut self, values: &[Value]) -> Result<usize, LuaError> {
        self.check_active()?;
        self.check_given(values)?;
        let a = Args {
            base: self.base,
            n: values.len(),
        };
        if a.base + a.n + rt::MARGIN > self.vm.stack.len() {
            let stretched = self.vm.stretch(a.base + a.n);
            self.spent(stretched)?;
        }
        for (place, value) in self.vm.stack[a.base..].iter_mut().zip(values) {
            *place = (*value).into();
        }
        Ok(values.len())
    }

    /// An error with a message, placed where the program called the function.
    pub fn error(&mut self, message: impl AsRef<[u8]>) -> LuaError {
        if self.vm.x.retired {
            return LuaError::Runtime;
        }
        _ = self.vm.error(message);
        self.raised()
    }

    /// What the runtime ended with just now.
    fn raised(&self) -> LuaError {
        if self.vm.x.retired {
            return LuaError::Runtime;
        }
        let limit = self.vm.ended();
        limit.map_or(LuaError::Runtime, LuaError::Limit)
    }

    /// `bad argument #i to 'name' (message)`.
    pub fn arg_error(&mut self, _: Args, i: usize, message: impl Into<String>) -> LuaError {
        if self.vm.x.retired {
            return LuaError::Runtime;
        }
        _ = self.vm.arg_error(i, message);
        LuaError::Runtime
    }

    /// # Errors
    ///
    /// An argument that was not given.
    #[inline]
    pub fn check_any(&mut self, args: Args, i: usize) -> Result<Value, LuaError> {
        self.check_active()?;
        let value = self.vm.check_any(args, i);
        self.spent(value).map(Value::from)
    }

    /// # Errors
    ///
    /// An argument that is no number.
    #[inline]
    pub fn check_number(&mut self, args: Args, i: usize) -> Result<f64, LuaError> {
        self.check_active()?;
        let n = self.vm.check_num(args, i);
        self.spent(n)
    }

    /// # Errors
    ///
    /// An argument that is no number.
    #[inline]
    pub fn check_integer(&mut self, args: Args, i: usize) -> Result<i64, LuaError> {
        self.check_active()?;
        let n = self.vm.check_int(args, i);
        self.spent(n)
    }

    /// An integer argument, or the default when it is nil or was not given.
    ///
    /// # Errors
    ///
    /// Any other argument that is no number.
    #[inline]
    pub fn opt_integer(&mut self, args: Args, i: usize, default: i64) -> Result<i64, LuaError> {
        self.check_active()?;
        let n = self.vm.opt_int(args, i, default);
        self.spent(n)
    }

    /// # Errors
    ///
    /// An argument that is neither string nor number.
    #[inline]
    pub fn check_string(&mut self, args: Args, i: usize) -> Result<StrId, LuaError> {
        self.check_active()?;
        let s = self.vm.check_str(args, i);
        self.spent(s).map(StrId)
    }

    /// A string argument, or None when it is nil or was not given.
    ///
    /// # Errors
    ///
    /// Any other argument that is no number either.
    #[inline]
    pub fn opt_string(&mut self, args: Args, i: usize) -> Result<Option<StrId>, LuaError> {
        self.check_active()?;
        match self.arg(args, i) {
            Value::Nil => Ok(None),
            _ => self.check_string(args, i).map(Some),
        }
    }

    /// # Errors
    ///
    /// An argument that is no table.
    #[inline]
    pub fn check_table(&mut self, args: Args, i: usize) -> Result<TableId, LuaError> {
        self.check_active()?;
        let t = self.vm.check_table(args, i);
        self.spent(t).map(TableId)
    }

    /// The bytes of a string.
    #[must_use]
    pub fn bytes(&self, value: Value) -> Option<&[u8]> {
        if self.vm.x.retired {
            return None;
        }
        let Value::String(StrId(s)) = value else {
            return None;
        };
        Some(if s.is_short() {
            self.vm.x.texts.get(s)
        } else {
            self.vm.strs[s.at()].bytes()
        })
    }

    /// Makes sure that the limit on memory has room for so many bytes more.
    #[inline]
    fn admit(&mut self, bytes: usize) -> Result<(), LuaError> {
        let admitted = self.vm.admit(bytes);
        self.spent(admitted)
    }

    /// # Errors
    ///
    /// A string that is too long, or for which there is no memory.
    pub fn new_string(&mut self, bytes: &[u8]) -> Result<Value, LuaError> {
        self.check_active()?;
        let fits = self.vm.check_length(bytes.len());
        self.spent(fits)?;
        let paid = self
            .vm
            .pay(luagee_core::fuel::STRING_COST + luagee_core::fuel::copy_bytes(bytes.len()));
        self.spent(paid)?;
        self.admit(rt::OBJECT)?;
        Ok(self.vm.str(bytes).into())
    }

    /// # Errors
    ///
    /// The end of the memory.
    #[inline]
    pub fn new_table(&mut self) -> Result<TableId, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(luagee_core::fuel::TABLE_COST);
        self.spent(paid)?;
        self.admit(rt::OBJECT)?;
        Ok(TableId(self.vm.new_table(0)))
    }

    /// `rawget`.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    #[inline]
    pub fn raw_get(&mut self, table: TableId, key: Value) -> Result<Value, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(1_u64);
        self.spent(paid)?;
        Ok(self.vm.get(table.0, key.into()).into())
    }

    /// `rawset`.
    ///
    /// # Errors
    ///
    /// A key that is nil or NaN, a write to the string metatable or `string` library without
    /// `Host::changes_strings`, or the end of the memory.
    #[inline]
    pub fn raw_set(&mut self, table: TableId, key: Value, value: Value) -> Result<(), LuaError> {
        self.check_active()?;
        self.check_string_write(table, Some(key))?;
        let paid = self.vm.pay(1_u64);
        self.spent(paid)?;
        let set = (self.vm).set_as_promised(table.0, key.into(), value.into());
        self.vm.tables[table.0.at()].absent.set(0);
        self.spent(set)
    }

    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn raw_get_field(&mut self, table: TableId, name: &[u8]) -> Result<Value, LuaError> {
        let name = self.new_string(name)?;
        self.raw_get(table, name)
    }

    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn raw_set_field(
        &mut self,
        table: TableId,
        name: &[u8],
        value: Value,
    ) -> Result<(), LuaError> {
        let name = self.new_string(name)?;
        self.raw_set(table, name, value)
    }

    /// The entry after `key`, or the first one after nil.
    ///
    /// # Errors
    ///
    /// A key the table does not have.
    pub fn raw_next(
        &mut self,
        table: TableId,
        key: Value,
    ) -> Result<Option<(Value, Value)>, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(1_u64);
        self.spent(paid)?;
        let next = self.vm.next(table.0, key.into());
        Ok(self.spent(next)?.map(|(k, v)| (k.into(), v.into())))
    }

    /// `table[index]`, as `rawget` reads it.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    #[inline]
    pub fn raw_get_i(&mut self, table: TableId, index: i64) -> Result<Value, LuaError> {
        self.raw_get(table, Value::Number(index as f64))
    }

    /// `table[index] = value`, as `rawset` does it.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    #[inline]
    pub fn raw_set_i(&mut self, table: TableId, index: i64, value: Value) -> Result<(), LuaError> {
        self.raw_set(table, Value::Number(index as f64), value)
    }

    /// `#table`, without metamethods.
    #[must_use]
    #[inline]
    pub fn table_len(&self, table: TableId) -> Option<usize> {
        if self.vm.x.retired {
            return None;
        }
        usize::try_from(self.vm.t(table.0).border()).ok()
    }

    /// The metatable of a table, a userdata or a string.
    #[must_use]
    pub fn get_metatable(&self, value: Value) -> Option<TableId> {
        if self.vm.x.retired {
            return None;
        }
        let meta = self.vm.meta(value.into());
        (meta != 0).then(|| TableId(rt::Value::table(meta)))
    }

    /// # Errors
    ///
    /// A write to the string metatable or `string` library without `Host::changes_strings`.
    pub fn set_metatable(
        &mut self,
        table: TableId,
        metatable: Option<TableId>,
    ) -> Result<(), LuaError> {
        self.check_active()?;
        self.check_string_write(table, None)?;
        let paid = self.vm.pay(1_u64);
        self.spent(paid)?;
        let meta = metatable.map_or(rt::NIL, |meta| meta.0);
        let set = self.vm.set_any_meta(table.0, meta);
        self.spent(set)
    }

    /// A value of the host as an opaque object that holds `retained` bytes besides.
    ///
    /// # Errors
    ///
    /// The end of the memory.
    pub fn userdata<T: Send + 'static>(
        &mut self,
        data: T,
        metatable: Option<TableId>,
        retained: usize,
    ) -> Result<Value, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(luagee_core::fuel::TABLE_COST);
        self.spent(paid)?;
        let meta = metatable.map_or(0, |meta| meta.0.at() as u32);
        let held = retained.saturating_add(size_of::<T>());
        self.admit(held.saturating_add(rt::OBJECT))?;
        let user = self.vm.new_user(meta, UserData::Host(Box::new(data)), held);
        self.spent(user).map(Value::from)
    }

    #[must_use]
    #[inline]
    pub fn userdata_ref<T: 'static>(&self, value: Value) -> Option<&T> {
        if self.vm.x.retired {
            return None;
        }
        let Value::Userdata(UserdataId(user)) = value else {
            return None;
        };
        match &self.vm.x.users[user.at()].data {
            UserData::Host(data) => data.downcast_ref(),
            _ => None,
        }
    }

    #[must_use]
    pub fn userdata_mut<T: 'static>(&mut self, value: Value) -> Option<&mut T> {
        if self.vm.x.retired {
            return None;
        }
        let Value::Userdata(UserdataId(user)) = value else {
            return None;
        };
        match &mut self.vm.x.users[user.at()].data {
            UserData::Host(data) => data.downcast_mut(),
            _ => None,
        }
    }

    /// Keeps a value alive until as many [`unpin`](Vm::unpin)s.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn pin(&mut self, value: Value) -> Result<(), LuaError> {
        self.check_active()?;
        let pinned = self.vm.pin_value(value.into());
        self.spent(pinned)
    }

    /// Whether the value was pinned.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn unpin(&mut self, value: Value) -> Result<bool, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(1 + self.vm.x.pins.len() as u64 / 8);
        let value = value.into();
        let at = self.vm.x.pins.iter().rposition(|pin| *pin == value);
        at.map(|at| self.vm.x.pins.swap_remove(at));
        self.spent(paid).map(|()| at.is_some())
    }

    /// Calls a function from a host function, under what is left of its fuel. An error of an earlier call that the host
    /// still has can be passed on afterwards.
    ///
    /// Only callable inside an active host callback; top-level callers must use [`Lua::call`] for tick accounting.
    ///
    /// # Errors
    ///
    /// What the function raised, or a runtime error if called at top level outside an active host callback.
    pub fn call(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(0_u64);
        self.spent(paid)?;
        if self.vm.x.hosting == 0 {
            return Err(
                self.error("Vm::call requires an active host callback; use Lua::call at top level")
            );
        }
        let f = function.into();
        self.check_call(f, args)?;
        let entry_fuel = luagee_core::fuel::host_call_entry(args.len());
        let paid = self.vm.pay(entry_fuel);
        self.spent(paid)?;
        let top = self.vm.top;
        let kept = self.vm.set_aside();
        // It stays below the arguments, where a collection finds its value.
        let given = [kept.value].into_iter();
        let given: Vec<_> = given.chain(args.iter().map(|arg| (*arg).into())).collect();
        let a = self.vm.args(&given);
        let a = self.spent(a)?;
        let a = Args {
            base: a.base + 1,
            n: args.len(),
        };
        let call_site = self.vm.traced_at().unnamed();
        let prev_here = self.vm.save_here();
        let prev_floor = self.vm.ensure_host_stack_floor();
        let scope = NestedCallScope {
            before: self.vm.underway(),
            vm: self.vm,
            prev_floor,
            prev_here,
            top,
            kept: Some(kept),
            completed: false,
        };
        let called = scope.vm.native_nested(f, a);
        if called.is_err() {
            scope.vm.note_route(scope.before.calls());
        }
        let kept = scope.complete();
        self.check_active()?;
        let called = called.map_err(|e| {
            let e = self.vm.locate_host_call(e, &call_site);
            self.vm.clear_err_depth();
            e
        });
        let n = self.spent(called)?;
        let result_fuel = luagee_core::fuel::host_call_results(n);
        let paid_out = self.vm.pay(result_fuel);
        self.spent(paid_out)?;
        if let Some(kept) = kept {
            self.vm.resume_error(kept);
        }
        Ok(self.vm.stack[a.base..a.base + n]
            .iter()
            .map(|v| (*v).into())
            .collect())
    }

    /// Whether the host may call a function so: its code relies on what the compiler was told of its arguments and its
    /// globals.
    fn check_call(&mut self, f: rt::Value, args: &[Value]) -> Result<(), LuaError> {
        self.check_given(args)?;
        let func = self.vm.funcs.get(f.at()).filter(|_| f.is_func());
        let proto = func.and_then(|f| Some((f, self.vm.x.program.protos.get(f.proto as usize)?)));
        let why = match proto {
            Some((_, proto)) if !proto.exported => "was not compiled for the host to call",
            Some((func, proto))
                if proto.globals == Globals::Own
                    && func.env == GLOBALS.at() as u32
                    && self.vm.x.program.loading.is_none() =>
            {
                "was compiled to have globals of its own"
            }
            _ => return Ok(()),
        };
        let place = proto.map_or_else(String::new, |(_, proto)| self.place(proto));
        Err(self.error(format!("{place} {why}")))
    }

    /// Code finds its globals where the compiler put them, and only some of them in their table.
    #[inline]
    fn check_given(&mut self, values: &[Value]) -> Result<(), LuaError> {
        if values.contains(&Value::Table(TableId(GLOBALS))) && !self.vm.x.program.gives_globals {
            return Err(self.error("a compiled program cannot be given the table of its globals"));
        }
        Ok(())
    }

    /// Compiled code relies on `STRING_META` and the `string` library unless `Host::changes_strings` or open mode is
    /// enabled (entries explicitly declared as `string.<name>` in `Host::gives` remain writable).
    #[inline]
    fn check_string_write(&mut self, table: TableId, key: Option<Value>) -> Result<(), LuaError> {
        let is_meta = table.0 == rt::lib::STRING_META;
        let is_lib = table.0 == rt::lib::STRING;
        if (is_meta || is_lib)
            && !self.vm.x.program.changes_strings
            && self.vm.x.program.loading.is_none()
        {
            if is_lib && let Some(Value::String(StrId(s))) = key {
                let short;
                let name = if s.is_short() {
                    short = s.short_bytes();
                    &short.0[..short.1]
                } else {
                    self.vm.strs[s.at()].bytes()
                };
                if self.vm.x.program.string_gives.binary_search(&name).is_ok() {
                    return Ok(());
                }
            }
            return Err(self.error(
                "a compiled program cannot change the metatable of strings or the string library without Host::changes_strings",
            ));
        }
        Ok(())
    }

    /// What names a compiled function in a message.
    fn place(&self, proto: &Proto) -> String {
        let source = luagee_core::chunk_id(self.vm.x.program.texts.get(proto.source));
        format!("the function at {source}:{}", proto.line)
    }

    /// A new function from a chunk's code, with the program's globals.
    ///
    /// # Errors
    ///
    /// A value that is no compiled function.
    pub fn instantiate_chunk(&mut self, chunk: Value) -> Result<Value, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(luagee_core::fuel::CLOSURE_COST);
        self.spent(paid)?;
        let model = match chunk {
            Value::Function(FuncId(f)) => &self.vm.funcs[f.at()],
            _ => return Err(self.error("Lua function expected")),
        };
        if model.proto >= NATIVE {
            return Err(self.error("Lua function expected"));
        }
        let mut copy = Func::new(model.entry, model.quick, model.proto);
        let captures = if is_loaded(model.proto) {
            copy.up = model.up;
            !model.more.is_empty()
        } else {
            let captures = self.vm.captures(copy.proto);
            self.spent(captures)?
        };
        if captures {
            return Err(self.error("cannot instantiate closure with upvalues"));
        }
        copy.env = self.vm.environment().at() as u32;
        self.admit(rt::OBJECT)?;
        Ok(self.vm.new_func(copy).into())
    }

    /// The table of the program's globals.
    #[must_use]
    #[inline]
    pub fn globals(&self) -> TableId {
        TableId(GLOBALS)
    }

    /// Observe nil reads through ordinary indexing and the standard `rawget` function.
    /// A metatable that synthesizes a value does not produce a miss. A metatable error does.
    /// Host raw accesses are excluded. Watched tables are validated but are not kept alive.
    /// Installation changes neither script tables nor fuel; `None` removes the observer.
    ///
    /// # Errors
    ///
    /// More than [`MAX_OBSERVED_TABLES`] tables, or an invalid/collected table handle.
    pub fn observe_missing_reads(
        &mut self,
        tables: &[TableId],
        observer: Option<MissingReadObserver>,
    ) -> Result<(), LuaError> {
        self.check_active()?;
        if tables.len() > MAX_OBSERVED_TABLES {
            return Err(self.error("too many observed tables"));
        }
        for &table in tables {
            let idx = table.0.at();
            let valid = table.0.is_table()
                && idx > 0
                && idx < self.vm.tables.len()
                && !self.vm.is_table_free(idx);
            if !valid {
                return Err(self.error("invalid table handle"));
            }
        }
        self.vm.set_table_reads(tables, observer);
        Ok(())
    }

    /// What is left to spend: no end of it if the program does not count.
    #[must_use]
    pub fn fuel_left(&self) -> u64 {
        u64::try_from(self.vm.fuel.left()).unwrap_or(0)
    }

    /// The function running a value's own code: [`Lua::function`] from inside a call.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn new_function(&mut self, _: &'static str, f: HostFunction) -> Result<Value, LuaError> {
        self.check_active()?;
        let paid = self.vm.pay(luagee_core::fuel::CLOSURE_COST);
        self.spent(paid)?;
        self.admit(rt::OBJECT)?;
        let mut func = Func::new(enter, rt::spill, HOSTED);
        // The second one is for what it is known to do.
        func.up[0] = rt::Value::int(self.vm.x.hosted.add(f) as i64);
        Ok(self.vm.new_func(func).into())
    }
}

/// The functions of a host, by the numbers their values capture. The collector removes one with its value.
#[derive(Default)]
pub(crate) struct Hosted {
    functions: Vec<Hosting>,
    /// The same once more, for a call of one within a call of it.
    again: Vec<Option<HostFunction>>,
    free: Vec<usize>,
}

/// The place of a host's function.
#[derive(Default)]
enum Hosting {
    #[default]
    Free,
    Here(HostFunction),
    /// A call has it. Counting one more user of it would take longer than most of what such functions do.
    Lent,
}

impl Hosted {
    fn add(&mut self, f: HostFunction) -> usize {
        let at = self.free.pop().unwrap_or(self.functions.len());
        if at == self.functions.len() {
            self.functions.push(Hosting::Free);
            self.again.push(None);
        }
        self.again[at] = Some(Arc::clone(&f));
        self.functions[at] = Hosting::Here(f);
        at
    }

    /// The bytes of the list; what a function holds only the host knows.
    pub(crate) fn size(&self) -> usize {
        self.functions.capacity() * size_of::<Hosting>()
            + self.again.capacity() * size_of::<Option<HostFunction>>()
            + self.free.capacity() * size_of::<usize>()
    }

    /// The function, and whether it is to be given back: within a call of it, it is shared.
    #[inline(always)]
    fn lend(&mut self, at: usize) -> (HostFunction, bool) {
        match std::mem::replace(&mut self.functions[at], Hosting::Lent) {
            Hosting::Here(function) => (function, true),
            _ => (self.share(at), false),
        }
    }

    #[cold]
    #[inline(never)]
    fn share(&self, at: usize) -> HostFunction {
        let function = self.again[at].as_ref();
        Arc::clone(function.expect("it stays for as long as its value"))
    }

    #[inline(always)]
    fn give_back(&mut self, at: usize, function: Option<HostFunction>) {
        // The collector may have removed it meanwhile, and another may have its place.
        if let (Hosting::Lent, Some(function)) = (&self.functions[at], function) {
            debug_assert!(
                self.again[at]
                    .as_ref()
                    .is_some_and(|same| Arc::ptr_eq(same, &function)),
                "lent host function slot still belongs to the same function"
            );
            self.functions[at] = Hosting::Here(function);
        }
    }

    pub(crate) fn remove(&mut self, at: usize) {
        self.functions[at] = Hosting::Free;
        self.again[at] = None;
        self.free.push(at);
    }
}

/// The bytes of strings that lie in their values, for a host that borrows them: each is kept from when it is first asked
/// for until the next collection. Asking only borrows the state, so this is a tree whose places are filled once.
#[derive(Default)]
pub(crate) struct Texts {
    first: Place,
    held: Cell<usize>,
}

#[derive(Default)]
struct Place(OnceCell<Box<Text>>);

struct Text {
    value: rt::Value,
    bytes: [u8; 8],
    len: usize,
    below: [Place; 4],
}

impl Texts {
    /// The bytes it takes.
    pub(crate) fn size(&self) -> usize {
        self.held.get()
    }

    fn get(&self, s: rt::Value) -> &[u8] {
        let mut place = &self.first;
        // Which way to go at every step: two bits each, spread over all values.
        let mut way = s.0.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        loop {
            let text = place.0.get_or_init(|| {
                let (bytes, len) = s.short_bytes();
                let below = Default::default();
                self.held.set(self.held.get() + size_of::<Text>());
                Box::new(Text {
                    value: s,
                    bytes,
                    len,
                    below,
                })
            });
            if text.value == s {
                return &text.bytes[..text.len];
            }
            way = way.rotate_left(2);
            place = &text.below[(way & 3) as usize];
        }
    }
}

static PROGRAM: Mutex<Option<&'static Program>> = Mutex::new(None);

/// Names the program that [`Lua::new`] opens from now on.
pub fn install(program: &'static Program) {
    *PROGRAM.lock().unwrap_or_else(PoisonError::into_inner) = Some(program);
}

#[cfg(feature = "send")]
const _: () = {
    const fn moves<T: Send>() {}
    moves::<Lua>();
};

/// An interpreter's state without the interpreter: a compiled program, and the values it works on.
pub struct Lua {
    vm: rt::Vm,
    limits: Limits,
    tick: u64,
    /// The main chunk ran.
    ran: bool,
}

impl Lua {
    /// Opens the [`install`]ed program.
    ///
    /// # Errors
    ///
    /// No program was installed.
    pub fn new(limits: Limits, keys: Keys) -> Result<Lua, Error> {
        limits.validate().map_err(Error::InvalidLimits)?;
        let program = *PROGRAM.lock().unwrap_or_else(PoisonError::into_inner);
        match program {
            Some(program) => Ok(Lua::open(program, limits, keys)),
            None => Err(runtime("no compiled program was installed")),
        }
    }

    /// Opens a program: its globals, before any of its code ran.
    ///
    /// Unlike [`Lua::new`], this does not validate `limits`; callers passing unvalidated limits
    /// (such as `memory = 0`) hit the configured limit on first use rather than returning
    /// [`Error::InvalidLimits`].
    #[must_use]
    pub fn open(program: &'static Program, limits: Limits, keys: Keys) -> Lua {
        let mut vm = rt::Vm::new(program, keys.hash[0] ^ keys.hash[1].rotate_left(32));
        vm.x.random = luagee_core::Random::new(keys.random);
        vm.set_limits(&limits);
        Lua {
            vm,
            limits,
            tick: limits.fuel_per_tick,
            ran: false,
        }
    }

    #[inline]
    fn ensure_active(&self) -> Result<(), Error> {
        if self.vm.x.retired {
            Err(runtime(luagee_core::RETIRED_MESSAGE))
        } else {
            Ok(())
        }
    }

    /// A trusted top-level setup borrow with fresh per-call fuel, independent of the last script call.
    /// Setup never spends tick fuel and cannot execute Lua through [`Vm::call`]; use [`Lua::call`] for execution.
    /// Host callbacks receive their active VM directly and share the executing call's budget.
    pub fn vm(&mut self) -> Vm<'_> {
        let base = self.vm.top;
        if self.vm.x.hosting == 0 {
            self.vm.forget_error();
            let budget = if self.vm.x.retired {
                0
            } else if self.vm.x.program.counts {
                i64::try_from(self.limits.fuel_per_call).unwrap_or(rt::ENDLESS)
            } else {
                rt::ENDLESS
            };
            self.vm.fuel.fill(budget);
        }
        Vm {
            vm: &mut self.vm,
            base,
        }
    }

    fn unarmed_vm(&mut self) -> Vm<'_> {
        let base = self.vm.top;
        Vm {
            vm: &mut self.vm,
            base,
        }
    }

    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Replaces the limits, and gives a tick the fuel they say.
    ///
    /// # Errors
    ///
    /// Limits the interpreter would not accept.
    pub fn set_limits(&mut self, limits: Limits) -> Result<(), Error> {
        limits.validate().map_err(Error::InvalidLimits)?;
        self.ensure_active()?;
        self.limits = limits;
        self.vm.set_limits(&limits);
        self.tick = limits.fuel_per_tick;
        Ok(())
    }

    /// Sets the native thread stack size available to Lua calls on this state, in bytes.
    ///
    /// By default, the runtime computes its native stack guard from [`stack_size`]`(&limits)`,
    /// which assumes the thread was spawned with that full stack reservation. Hosts running on
    /// smaller fixed-size worker threads (for example 8 MiB or 16 MiB) should call
    /// `set_stack_bytes` near the top of the thread with the thread's total stack size. The stack
    /// floor is anchored to the call site and thread where `set_stack_bytes` is called so multiple
    /// `Lua` states on the same thread, deep host call frames above a Lua entry, and native
    /// recursion in dynamic parsing (`syntax_depth`) or pattern matching (`pattern_depth`) all
    /// raise Lua's catchable `"stack overflow"` error before reaching the OS stack guard page.
    ///
    /// If a `Send` state is moved to another thread, call `set_stack_bytes` again near the top of
    /// the new thread; otherwise the guard falls back to the entry frame of each call.
    ///
    /// Passing `0` restores the default [`stack_size`]`(&limits)` behavior.
    pub fn set_stack_bytes(&mut self, bytes: usize) {
        self.vm.x.host_stack_bytes = (bytes != 0).then_some(bytes);
        if bytes != 0 {
            self.vm.note_stack_top();
        } else {
            self.vm.clear_stack_top();
        }
    }

    /// The host-supplied native stack budget configured by [`Lua::set_stack_bytes`], if any.
    #[must_use]
    pub fn stack_bytes(&self) -> Option<usize> {
        self.vm.x.host_stack_bytes
    }

    /// The chunk that was compiled from this name and text, or a new one if the program may load more. As with the
    /// interpreter, what the host holds without a pin may be collected: here that happens after a call that ran out of
    /// memory. It spends no fuel.
    ///
    /// # Errors
    ///
    /// A text that does not parse (for a program compiled to load more); one that was not compiled ahead of time, where
    /// all must be; more than the limits on sources and on memory that is alive.
    pub fn load(&mut self, chunk: &str, source: &[u8]) -> Result<Value, Error> {
        self.ensure_active()?;
        if self.vm.is_over() {
            // Finalizers are the program's code. They wait for a call, which has a budget.
            self.gives(|vm| {
                let collected = vm.vm.collect_without_finalizers(&[]);
                vm.spent(collected)
            })?;
        }
        if chunk.len().saturating_add(1) > self.limits.string_length {
            return Err(runtime("string length overflow"));
        }
        let program = self.vm.x.program;
        if let Some(found) = program.chunk(chunk, source) {
            return self.load_compiled(found, source);
        }
        if let Some(loading) = program.loading {
            return self.load_unknown(loading, chunk, source);
        }
        Err(runtime(&format!(
            "chunk {chunk:?} was not compiled ahead of time"
        )))
    }

    /// The function of a compiled chunk, unless the interpreter would not take its source under these limits.
    fn load_compiled(&mut self, found: &rt::Chunk, source: &[u8]) -> Result<Value, Error> {
        let loads = &mut self.vm.x.loads;
        let modules = loads.modules_loaded;
        let checked = luagee_core::base::precheck_source(
            source,
            found.name,
            &self.limits,
            loads.scripts_loaded,
            modules,
        );
        loads.scripts_loaded = checked.map_err(|error| match error {
            luagee_core::base::SourcePrecheckError::Bytecode(message) => Error::Syntax {
                chunk: found.name.to_owned(),
                line: 0,
                message,
            },
            luagee_core::base::SourcePrecheckError::Limit(limit) => Error::Limit(limit),
        })?;
        loads.modules_loaded = modules + 1;
        if let Some((line, what)) = found.limits.iter().find_map(|event| self.exceeded(*event)) {
            return Err(Error::Syntax {
                chunk: found.name.to_owned(),
                line,
                message: format!("{}:{line}: {what}", found.name),
            });
        }
        let mut function = Func::new(found.entry, found.quick, found.proto);
        function.env = self.vm.environment().at() as u32;
        Ok(self.vm.new_func(function).into())
    }

    /// Where a compiled chunk goes past a limit on sources, and what the interpreter says of that.
    fn exceeded(&self, event: rt::ChunkLimit) -> Option<(u32, String)> {
        match event {
            rt::ChunkLimit::StringLen { len, line } => {
                (len > self.limits.string_length).then(|| (line, "string too long".to_owned()))
            }
            rt::ChunkLimit::SyntaxDepth { depth, line } => (depth > self.limits.syntax_depth)
                .then(|| (line, "chunk has too many syntax levels".to_owned())),
            rt::ChunkLimit::Upvalues {
                count,
                line,
                defined,
            } => {
                let max = self.limits.function_upvalues;
                let function = match defined {
                    0 => "main function".to_owned(),
                    defined => format!("function at line {defined}"),
                };
                (count > max).then(|| (line, format!("{function} has more than {max} upvalues")))
            }
        }
    }

    /// The function of a source that nobody compiled.
    fn load_unknown(
        &mut self,
        loading: &rt::dynamic::Loading,
        chunk: &str,
        source: &[u8],
    ) -> Result<Value, Error> {
        let name = format!("@{chunk}");
        self.vm.forget_error();
        self.vm.fuel.fill(rt::ENDLESS);
        let prev_floor = self.vm.ensure_host_stack_floor();
        let loaded = EntryScope::new(&mut self.vm, prev_floor).run(|vm| {
            let name = vm.new_string(name.as_bytes())?;
            let loaded = (loading.load)(vm.vm, source, name.into());
            vm.spent(loaded)
        });
        let loaded = loaded.map_err(|error| self.taken(error, Limit::FuelPerCall));
        match loaded? {
            Ok(function) => Ok(function.into()),
            Err(fault) => Err(Error::Syntax {
                chunk: chunk.to_owned(),
                line: fault.line,
                message: fault.message,
            }),
        }
    }

    /// From now on notes what loaded code or this host changes that the program was compiled to rely on, for
    /// [`explained`](Lua::explained); or no longer.
    ///
    /// The functions that rely on it do the same from then on, but not as compiled, which takes longer. A place that is
    /// meant to change belongs in `Options::varies`: the compiler then takes nothing about it for granted.
    pub fn explain(&mut self, notes: bool) {
        self.vm.x.explaining = match notes {
            true => rt::Explaining::Noting(Vec::new()),
            false => rt::Explaining::Off,
        };
    }

    /// What was noted since this was last asked, in the order it happened: each a line like ``global `update` was a
    /// function of main.lua:12, set to a function at mod.lua:3; 14 functions now run in the evaluator``.
    pub fn explained(&mut self) -> Vec<String> {
        match &mut self.vm.x.explaining {
            rt::Explaining::Noting(texts) => std::mem::take(texts),
            _ => Vec::new(),
        }
    }

    fn call_budget(&self) -> (u64, Limit) {
        if self.limits.fuel_per_call <= self.tick {
            (self.limits.fuel_per_call, Limit::FuelPerCall)
        } else {
            (self.tick, Limit::FuelPerTick)
        }
    }

    /// Runs the program's main chunk.
    ///
    /// # Errors
    ///
    /// What it raised.
    pub fn run(&mut self, args: &[Value]) -> Result<Vec<Value>, Error> {
        self.ensure_active()?;
        let (budget, limit) = self.call_budget();
        self.vm.forget_error();
        if let Err(error) = self.unarmed_vm().check_given(args) {
            return Err(self.taken(error, limit));
        }
        let main = rt::Value::func(self.vm.x.program.main_index);
        if !std::mem::replace(&mut self.ran, true) {
            self.vm.vouch_for(main);
        }
        self.enter(main, args, budget, limit, true).0
    }

    /// Loads a chunk and calls it.
    ///
    /// # Errors
    ///
    /// Those of [`load`](Lua::load) and [`call`](Lua::call).
    pub fn exec(&mut self, chunk: &str, source: &[u8]) -> Result<Vec<Value>, Error> {
        let function = self.load(chunk, source)?;
        self.call(function, &[])
    }

    /// Calls a function under the fuel of a call and of the tick.
    ///
    /// # Errors
    ///
    /// What it raised.
    pub fn call(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, Error> {
        let (budget, limit) = self.call_budget();
        self.call_with_budget(function, args, budget, limit, true).0
    }

    /// Calls a function under a budget of its own; what it spent is returned too.
    pub fn call_with_budget(
        &mut self,
        function: Value,
        args: &[Value],
        budget: u64,
        limit: Limit,
        charge_tick: bool,
    ) -> (Result<Vec<Value>, Error>, u64) {
        if let Err(error) = self.ensure_active() {
            return (Err(error), 0);
        }
        self.vm.forget_error();
        if let Err(error) = self.unarmed_vm().check_call(function.into(), args) {
            return (Err(self.taken(error, limit)), 0);
        }
        self.enter(function.into(), args, budget, limit, charge_tick)
    }

    fn enter(
        &mut self,
        f: rt::Value,
        args: &[Value],
        budget: u64,
        limit: Limit,
        charge_tick: bool,
    ) -> (Result<Vec<Value>, Error>, u64) {
        self.vm.x.began = true;
        let (result, spent) = self.with_budget(budget, limit, |vm| {
            let entry_fuel = luagee_core::fuel::host_call_entry(args.len());
            let paid = vm.vm.pay(entry_fuel);
            vm.spent(paid)?;
            let given: Vec<rt::Value> = args.iter().map(|arg| (*arg).into()).collect();
            let kept: Vec<rt::Value> = given.iter().copied().chain([f]).collect();
            let tidied = vm.vm.tidy_between_calls(&kept);
            let tidied = tidied.map_err(|e| vm.vm.nowhere(e));
            vm.spent(tidied)?;
            let a = vm.vm.args(&given);
            let a = vm.spent(a)?;
            let called = vm
                .vm
                .native_nested(f, a)
                .and_then(|n| vm.vm.burn(0).map(|()| n));
            let called = called.map_err(|e| vm.vm.nowhere(e));
            let n = vm.spent(called)?;
            Ok(vm.vm.stack[a.base..a.base + n]
                .iter()
                .map(|v| (*v).into())
                .collect())
        });
        if charge_tick {
            self.tick = self.tick.saturating_sub(spent);
        }
        self.vm.flush();
        (result, spent)
    }

    /// Runs the host's code under a budget. A program that does not count fuel has no end of it, and spends none.
    pub fn with_budget<T>(
        &mut self,
        budget: u64,
        limit: Limit,
        f: impl FnOnce(&mut Vm<'_>) -> Result<T, LuaError>,
    ) -> (Result<T, Error>, u64) {
        if let Err(error) = self.ensure_active() {
            return (Err(error), 0);
        }
        let budget = match self.vm.x.program.counts {
            true => i64::try_from(budget).unwrap_or(rt::ENDLESS),
            false => rt::ENDLESS,
        };
        // Whatever the last call ended with, this one begins with nothing wrong.
        self.vm.forget_error();
        self.vm.fuel.fill(budget);
        let depth_limit = self.limits.call_depth.min(CALL_DEPTH / CALL);
        let lua_base = (CALL_DEPTH / CALL - depth_limit) * CALL;
        let stack_base = STACK_LIMIT - rt::native_stack_budget(depth_limit);
        self.vm.depth = lua_base;
        self.vm.stack_depth = stack_base;
        self.vm.x.base_depth = lua_base;
        self.vm.x.resume_base = u64::from(lua_base) | (u64::from(stack_base) << 32);
        self.vm.x.c_depth = 0;
        let prev_floor = self.vm.set_host_stack_floor(&self.limits);
        let result = EntryScope::new(&mut self.vm, prev_floor).run(f);
        let result = if self.vm.x.retired {
            Err(runtime(luagee_core::RETIRED_MESSAGE))
        } else {
            result.map_err(|error| self.taken_metered(error, limit))
        };
        let spent = if self.vm.x.program.counts {
            budget - self.vm.fuel.left().max(0)
        } else {
            0
        };
        self.vm.trace_end();
        self.vm.fuel.fill(rt::ENDLESS);
        (result, spent.unsigned_abs())
    }

    /// Converts an error into [`Error`] while the call's fuel tank is still active, charging canonical export fuel
    /// for uncaught string/number errors (matching the interpreter's `run_with_budget`).
    fn taken_metered(&mut self, error: LuaError, limit: Limit) -> Error {
        if self.vm.x.retired {
            return runtime(luagee_core::RETIRED_MESSAGE);
        }
        let route = self.vm.take_route();
        let caught = match error {
            LuaError::Limit(end) => Err(end),
            // To place it may take more memory or fuel than there is.
            LuaError::Runtime => self
                .vm
                .caught(rt::Thrown)
                .map_err(|_| self.vm.ended().unwrap_or(Limit::Memory)),
        };
        let caught = caught.and_then(|error| {
            let price = if error.is_str() {
                luagee_core::fuel::copy_bytes(self.vm.str_len(error))
            } else if error.is_num() {
                luagee_core::number::default_format_fuel(error.f())
            } else {
                0
            };
            if price > 0 && self.vm.pay(price).is_err() {
                return Err(limit);
            }
            Ok(error)
        });
        let fuel_left = self.vm.fuel.left();
        self.vm.fuel.fill(rt::ENDLESS);
        self.vm.forget_error();
        let out = match caught {
            Ok(error) => Error::Runtime {
                message: self.vm.uncaught(error),
                traceback: self.vm.trace_taken(route),
            },
            Err(Limit::FuelPerCall | Limit::FuelPerTick) => Error::Limit(limit),
            Err(end) => Error::Limit(end),
        };
        self.vm.fuel.fill(fuel_left);
        out
    }

    /// The error as the host gets it. The state has nothing of it any more.
    fn taken(&mut self, error: LuaError, limit: Limit) -> Error {
        if self.vm.x.retired {
            return runtime(luagee_core::RETIRED_MESSAGE);
        }
        self.vm.fuel.fill(rt::ENDLESS);
        let route = self.vm.take_route();
        let caught = match error {
            LuaError::Limit(end) => Err(end),
            // To place it may take more memory than there is.
            LuaError::Runtime => self.vm.caught(rt::Thrown).map_err(|_| Limit::Memory),
        };
        self.vm.forget_error();
        match caught {
            Ok(error) => Error::Runtime {
                message: self.vm.uncaught(error),
                traceback: self.vm.trace_taken(route),
            },
            Err(Limit::FuelPerCall | Limit::FuelPerTick) => Error::Limit(limit),
            Err(end) => Error::Limit(end),
        }
    }

    fn gives<T>(&mut self, f: impl FnOnce(&mut Vm<'_>) -> Result<T, LuaError>) -> Result<T, Error> {
        self.ensure_active()?;
        self.vm.forget_error();
        self.vm.fuel.fill(rt::ENDLESS);
        let floor = self.vm.stack_guard();
        let given = EntryScope::new(&mut self.vm, floor).run(f);
        given.map_err(|error| self.taken(error, Limit::FuelPerCall))
    }

    /// Gives a tick its fuel.
    pub fn begin_tick(&mut self) {
        self.tick = self.limits.fuel_per_tick;
    }

    #[must_use]
    pub fn tick_fuel_left(&self) -> u64 {
        self.tick
    }

    /// # Errors
    ///
    /// A string that is too long, or for which there is no memory.
    pub fn string(&mut self, bytes: &[u8]) -> Result<Value, Error> {
        self.gives(|vm| vm.new_string(bytes))
    }

    /// The bytes of a string.
    #[must_use]
    pub fn bytes(&self, value: Value) -> Option<&[u8]> {
        if self.vm.x.retired {
            return None;
        }
        let Value::String(StrId(s)) = value else {
            return None;
        };
        Some(if s.is_short() {
            self.vm.x.texts.get(s)
        } else {
            self.vm.strs[s.at()].bytes()
        })
    }

    #[must_use]
    pub fn globals(&self) -> TableId {
        TableId(GLOBALS)
    }

    /// A global, as `rawget` reads it.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn global(&mut self, name: &str) -> Result<Value, Error> {
        self.gives(|vm| vm.raw_get_field(vm.globals(), name.as_bytes()))
    }

    /// Sets a global. The program was compiled for the globals it was told of: one it was not has no effect on code
    /// that names it.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn set_global(&mut self, name: &str, value: Value) -> Result<(), Error> {
        self.gives(|vm| vm.raw_set_field(vm.globals(), name.as_bytes(), value))
    }

    /// A function value that calls the host.
    ///
    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn function(&mut self, name: &'static str, f: HostFunction) -> Result<Value, Error> {
        self.gives(|vm| vm.new_function(name, f))
    }

    /// Gives a function other globals.
    ///
    /// # Errors
    ///
    /// A value that is no compiled function, or one compiled to have the program's globals.
    pub fn set_env(&mut self, function: Value, env: TableId) -> Result<(), Error> {
        self.ensure_active()?;
        let Value::Function(FuncId(f)) = function else {
            return Err(runtime("Lua function expected"));
        };
        let (program, proto) = (self.vm.x.program, self.vm.funcs[f.at()].proto);
        match program.protos.get(proto as usize) {
            // Where code may be loaded, the runtime does without what was compiled for other globals.
            Some(proto) if proto.globals == Globals::Program && program.loading.is_none() => {
                return Err(runtime(&format!(
                    "{} was compiled to have the program's globals",
                    self.unarmed_vm().place(proto)
                )));
            }
            None if !is_loaded(proto) => return Err(runtime("Lua function expected")),
            _ => {}
        }
        self.gives(|vm| {
            let checked = vm.vm.stray_globals(f, env.0);
            vm.spent(checked)
        })?;
        self.vm.funcs[f.at()].env = env.0.at() as u32;
        Ok(())
    }

    /// The table of a compiled function's globals.
    #[must_use]
    pub fn env(&self, function: Value) -> Option<TableId> {
        if self.vm.x.retired {
            return None;
        }
        let Value::Function(FuncId(f)) = function else {
            return None;
        };
        let func = &self.vm.funcs[f.at()];
        (func.proto < NATIVE).then(|| TableId(rt::Value::table(func.env)))
    }

    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn pin(&mut self, value: Value) -> Result<(), Error> {
        self.gives(|vm| vm.pin(value))
    }

    /// # Errors
    ///
    /// None: the type is the interpreter's.
    pub fn unpin(&mut self, value: Value) -> Result<bool, Error> {
        self.gives(|vm| vm.unpin(value))
    }

    /// Collects what nobody can reach, and gives its memory back.
    ///
    /// # Errors
    ///
    /// What a finalizer raised, or more than the limit on memory that is alive.
    pub fn collect(&mut self) -> Result<(), Error> {
        self.gives(|vm| {
            let collected = vm.vm.collect_without_finalizers(&[]);
            vm.vm.give_back();
            vm.spent(collected)
        })?;
        if self.vm.has_pending_finalizers() {
            let (budget, limit) = self.call_budget();
            let (res, spent) = self.with_budget(budget, limit, |vm| {
                let done = vm.vm.run_pending_finalizers(&[]);
                vm.spent(done)
            });
            self.tick = self.tick.saturating_sub(spent);
            self.vm.flush();
            res?;
        }
        Ok(())
    }

    pub fn set_gc_stress(&mut self, stress: GcStress) {
        self.vm.set_stress(stress != GcStress::Off);
    }

    /// The bytes the program holds, which `Limits::memory` bounds.
    #[must_use]
    pub fn memory(&self) -> usize {
        usize::try_from(self.vm.held()).unwrap_or(0)
    }

    /// Where `print` writes, a line at a time; without one it writes nothing.
    pub fn set_print(&mut self, sink: PrintSink) {
        self.vm.x.sink = Some(sink);
    }

    /// What `require`, `loadfile` and `dofile` read files from that were not compiled in, if the program may load more:
    /// else a loader has nothing to do.
    pub fn set_loader(&mut self, loader: impl Loader + 'static) {
        if self.vm.x.program.loading.is_some() {
            self.vm.x.loads.loader = Some(Box::new(loader));
        }
    }
}

fn runtime(message: &str) -> Error {
    Error::Runtime {
        message: message.to_owned(),
        traceback: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_size_with_saturates_instead_of_overflowing() {
        assert_eq!(stack_size_with(&Limits::DEFAULT, usize::MAX), usize::MAX);
        assert_eq!(stack_size_with(&Limits::DEFAULT, 0), 0);
    }

    #[test]
    fn lua_set_stack_bytes_stores_and_resets_budget() {
        static EMPTY: Program = rt::empty_program(false);
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        let mut lua = Lua::open(&EMPTY, Limits::DEFAULT, keys);
        assert_eq!(lua.stack_bytes(), None);
        lua.set_stack_bytes(16 << 20);
        assert_eq!(lua.stack_bytes(), Some(16 << 20));
        lua.set_stack_bytes(8 << 20);
        assert_eq!(lua.stack_bytes(), Some(8 << 20));
        lua.set_stack_bytes(0);
        assert_eq!(lua.stack_bytes(), None);
    }

    #[test]
    fn host_value_conversion_canonicalizes_all_tagged_range_nans() {
        let crafted_nans: &[u64] = &[
            0x7ff0_0000_0000_0001,
            0x7ff8_0000_0000_0000,
            0x7ff8_0000_0000_0001,
            0xfff0_0000_0000_0001,
            0xfff8_0000_0000_0000,
            0xfff8_ffff_ffff_ffff,
            0xfff9_0000_0000_0000,
            0xfff9_0000_0000_0001,
            0xfff9_0000_0000_0002,
            0xfffa_0000_0000_0000,
            0xfffa_0001_0000_0041,
            0xfffb_0000_0000_0000,
            0xfffb_0001_0000_0001,
            0xfffc_0000_0000_0000,
            0xfffc_0000_0000_0001,
            0xfffc_0000_7fff_ffff,
            0xfffd_0000_0000_0001,
            0xfffe_0000_0000_0000,
            0xffff_0000_0000_0000,
            0xffff_8000_0000_0000,
            0xffff_ffff_ffff_ffff,
        ];
        for &bits in crafted_nans {
            let rv = rt::Value::from(Value::Number(f64::from_bits(bits)));
            assert!(rv.is_num(), "bits {bits:#018x} forged non-number {rv:?}");
            assert_eq!(
                rv.0,
                rt::num::NAN.to_bits(),
                "bits {bits:#018x} not canonical"
            );
            assert_eq!(rv.type_name(), "number");
            assert!(rv.f().is_nan());
        }
        // Finite numbers, signed zero, subnormals, and infinities preserve exact bit patterns.
        for &n in &[
            0.0_f64,
            -0.0_f64,
            1.0,
            -1.0,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::MAX,
            f64::MIN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let rv = rt::Value::from(Value::Number(n));
            assert!(rv.is_num());
            assert_eq!(rv.0, n.to_bits());
        }
    }

    #[test]
    fn host_string_table_writes_require_opt_in_or_declared_give() {
        static CLOSED_WITH_GIVE: Program = Program {
            string_gives: &[b"gfind", b"long_custom_name"],
            ..rt::empty_program(false)
        };
        static CLOSED_ALLOWS_STRINGS: Program = Program {
            changes_strings: true,
            ..rt::empty_program(false)
        };
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };

        let mut closed = Lua::open(&CLOSED_WITH_GIVE, Limits::DEFAULT, keys);
        let string_lib = match closed.global("string").expect("string") {
            Value::Table(t) => t,
            other => panic!("expected string table, got {other:?}"),
        };
        let sample = closed.string(b"abc").expect("sample string");
        let string_meta = closed.vm().get_metatable(sample).expect("string metatable");
        let extra = closed.vm().new_table().expect("extra table");
        let host_fn = closed
            .function("custom", Arc::new(|_, _| Ok(0)))
            .expect("host fn");

        // Names declared in Host::gives (`string.<name>`) stay writable (both short and heap strings).
        closed
            .gives(|vm| vm.raw_set_field(string_lib, b"gfind", host_fn))
            .expect("declared short string.gfind write must succeed");
        closed
            .gives(|vm| vm.raw_set_field(string_lib, b"long_custom_name", host_fn))
            .expect("declared heap string.long_custom_name write must succeed");

        // Undeclared fields, non-string keys, and metatables on `string` or `STRING_META` return a clean error.
        for err in [
            closed
                .gives(|vm| vm.raw_set_field(string_lib, b"upper", host_fn))
                .expect_err("undeclared string.upper write must fail"),
            closed
                .gives(|vm| vm.raw_set_i(string_lib, 1, Value::Number(1.0)))
                .expect_err("numeric key on string library must fail"),
            closed
                .gives(|vm| vm.set_metatable(string_lib, Some(extra)))
                .expect_err("set_metatable on string library must fail"),
            closed
                .gives(|vm| vm.raw_set_field(string_meta, b"__index", Value::Table(extra)))
                .expect_err("write to string metatable must fail"),
            closed
                .gives(|vm| vm.set_metatable(string_meta, Some(extra)))
                .expect_err("set_metatable on string metatable must fail"),
        ] {
            assert!(
                err.to_string().contains("Host::changes_strings"),
                "unexpected error message: {err}"
            );
        }

        // Normal tables are unaffected.
        closed
            .gives(|vm| vm.raw_set_field(extra, b"upper", host_fn))
            .expect("write to normal table must succeed");
        closed
            .gives(|vm| vm.set_metatable(extra, Some(extra)))
            .expect("set_metatable on normal table must succeed");

        // With `changes_strings: true`, all writes to `string` and `STRING_META` are allowed.
        let mut allowed = Lua::open(&CLOSED_ALLOWS_STRINGS, Limits::DEFAULT, keys);
        let string_lib = match allowed.global("string").expect("string") {
            Value::Table(t) => t,
            other => panic!("expected string table, got {other:?}"),
        };
        let sample = allowed.string(b"abc").expect("sample string");
        let string_meta = allowed
            .vm()
            .get_metatable(sample)
            .expect("string metatable");
        let extra = allowed.vm().new_table().expect("extra table");
        let host_fn = allowed
            .function("custom", Arc::new(|_, _| Ok(0)))
            .expect("host fn");
        allowed
            .gives(|vm| vm.raw_set_field(string_lib, b"upper", host_fn))
            .expect("changes_strings: true allows string.upper write");
        allowed
            .gives(|vm| vm.set_metatable(string_lib, Some(extra)))
            .expect("changes_strings: true allows set_metatable on string");
        allowed
            .gives(|vm| vm.raw_set_field(string_meta, b"__index", Value::Table(extra)))
            .expect("changes_strings: true allows string metatable write");
        allowed
            .gives(|vm| vm.set_metatable(string_meta, Some(extra)))
            .expect("changes_strings: true allows set_metatable on string metatable");
    }

    #[test]
    fn lua_new_rejects_invalid_limits() {
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        let invalid = Limits::DEFAULT.with_memory(0);
        let err = Lua::new(invalid, keys)
            .err()
            .expect("invalid limits must fail");
        assert!(
            matches!(err, Error::InvalidLimits(_)),
            "expected InvalidLimits, got {err:?}"
        );
    }

    #[test]
    fn lua_run_rejects_globals_without_gives_globals_and_preserves_ran() {
        fn noop_main(_: &mut rt::Vm, _: rt::Value, _: Args) -> R<usize> {
            Ok(0)
        }
        const MAIN_IDX: u32 = 1 + rt::lib::FUNCTIONS as u32;
        static CLOSED: Program = Program {
            main: noop_main,
            main_index: MAIN_IDX,
            funcs: 1,
            once: &[(MAIN_IDX, noop_main, rt::spill, 0)],
            ..rt::empty_program(false)
        };
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        let mut lua = Lua::open(&CLOSED, Limits::DEFAULT, keys);
        let g = lua.globals();
        let err = lua
            .run(&[Value::Table(g)])
            .expect_err("closed Lua::run must reject globals argument");
        assert!(
            err.to_string().contains("globals"),
            "unexpected error: {err}"
        );
        assert!(
            !lua.ran,
            "rejected Lua::run must not mark main chunk as already run"
        );
        lua.run(&[]).expect("subsequent valid Lua::run succeeds");
        assert!(lua.ran);
    }

    #[cfg(feature = "fuel")]
    #[test]
    fn lua_run_enforces_tick_fuel_budget() {
        fn burning_main(vm: &mut rt::Vm, _: rt::Value, _: Args) -> R<usize> {
            vm.pay(200_u64)?;
            Ok(0)
        }
        const MAIN_IDX: u32 = 1 + rt::lib::FUNCTIONS as u32;
        static COUNTED: Program = Program {
            main: burning_main,
            main_index: MAIN_IDX,
            funcs: 1,
            once: &[(MAIN_IDX, burning_main, rt::spill, 0)],
            ..rt::empty_program(true)
        };
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        let limits = Limits::DEFAULT
            .with_fuel_per_call(1_000)
            .with_fuel_per_tick(100);
        let mut lua = Lua::open(&COUNTED, limits, keys);
        let err = lua
            .run(&[])
            .expect_err("Lua::run must respect remaining tick fuel");
        assert_eq!(err, Error::Limit(Limit::FuelPerTick));
        assert_eq!(lua.tick_fuel_left(), 0);
    }

    #[cfg(feature = "fuel")]
    #[test]
    fn lua_collect_meters_gc_finalizers_and_deducts_tick_fuel() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static COUNTED: Program = rt::empty_program(true);
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        let limits = Limits::DEFAULT
            .with_fuel_per_call(200)
            .with_fuel_per_tick(250);
        let mut lua = Lua::open(&COUNTED, limits, keys);

        let iterations = Arc::new(AtomicUsize::new(0));
        let count_clone = Arc::clone(&iterations);
        let spin_gc = lua
            .function(
                "spin_gc",
                Arc::new(move |vm, _| {
                    // Bounded safety cap so the pre-fix unmetered bug fails the test instead of hanging.
                    for _ in 0..5_000 {
                        count_clone.fetch_add(1, Ordering::Relaxed);
                        vm.charge_fuel(10)?;
                    }
                    Ok(0)
                }),
            )
            .expect("spin_gc");
        let mt = lua.gives(|vm| vm.new_table()).expect("mt");
        lua.gives(|vm| vm.raw_set_field(mt, b"__gc", spin_gc))
            .expect("set __gc");
        lua.pin(Value::Table(mt)).expect("pin mt");
        // Create two dead userdata (unpinned): first exhausts FuelPerCall (200), second exhausts remaining FuelPerTick (50).
        let _u1 = lua.gives(|vm| vm.userdata(1u8, Some(mt), 0)).expect("u1");
        let _u2 = lua.gives(|vm| vm.userdata(2u8, Some(mt), 0)).expect("u2");

        let err1 = lua
            .collect()
            .expect_err("infinite/heavy __gc must stop at FuelPerCall");
        assert_eq!(err1, Error::Limit(Limit::FuelPerCall));
        assert!(
            iterations.load(Ordering::Relaxed) < 100,
            "finalizer ran far past fuel_per_call: {}",
            iterations.load(Ordering::Relaxed)
        );
        assert!(
            lua.tick_fuel_left() <= 50,
            "tick fuel must be deducted by finalizer, left={}",
            lua.tick_fuel_left()
        );

        let err2 = lua
            .collect()
            .expect_err("second finalizer must stop at remaining FuelPerTick");
        assert_eq!(err2, Error::Limit(Limit::FuelPerTick));
        assert_eq!(lua.tick_fuel_left(), 0);
    }

    #[cfg(feature = "fuel")]
    #[test]
    fn lua_collect_preserves_queued_finalizers_when_tick_fuel_is_exhausted() {
        static COUNTED: Program = rt::empty_program(true);
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        let limits = Limits::DEFAULT
            .with_fuel_per_call(10_000)
            .with_fuel_per_tick(0);
        let mut lua = Lua::open(&COUNTED, limits, keys);

        let ran: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let ran_cb = Arc::clone(&ran);
        let record_gc = lua
            .function(
                "record_gc",
                Arc::new(move |vm, args| {
                    vm.charge_fuel(1)?;
                    let ud = vm.arg(args, 0);
                    let id = *vm.userdata_ref::<u8>(ud).expect("u8 userdata");
                    ran_cb.lock().expect("ran").push(id);
                    Ok(0)
                }),
            )
            .expect("record_gc");
        let mt = lua.gives(|vm| vm.new_table()).expect("mt");
        lua.gives(|vm| vm.raw_set_field(mt, b"__gc", record_gc))
            .expect("set __gc");
        lua.pin(Value::Table(mt)).expect("pin mt");
        for id in 1u8..=4 {
            let _u = lua.gives(|vm| vm.userdata(id, Some(mt), 0)).expect("ud");
        }

        // Three collect() attempts with zero tick fuel must fail without dropping any queued finalizer.
        for _ in 0..3 {
            let err = lua
                .collect()
                .expect_err("collect with 0 tick fuel must hit FuelPerTick");
            assert_eq!(err, Error::Limit(Limit::FuelPerTick));
        }
        assert!(
            ran.lock().expect("ran").is_empty(),
            "no finalizer may run while tick fuel is 0"
        );

        lua.set_limits(
            Limits::DEFAULT
                .with_fuel_per_call(10_000)
                .with_fuel_per_tick(10_000),
        )
        .expect("refill limits");
        lua.collect().expect("collect after replenishing tick fuel");
        assert_eq!(*ran.lock().expect("ran"), vec![4, 3, 2, 1]);
    }

    #[cfg(feature = "fuel")]
    #[test]
    fn lua_collect_preserves_unstarted_finalizers_across_tight_tick_budgets() {
        static COUNTED: Program = rt::empty_program(true);
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        for budget in 0u64..=140 {
            let limits = Limits::DEFAULT
                .with_fuel_per_call(10_000)
                .with_fuel_per_tick(budget);
            let mut lua = Lua::open(&COUNTED, limits, keys);

            let started: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
            let completed: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
            let started_cb = Arc::clone(&started);
            let completed_cb = Arc::clone(&completed);
            let gc_fn = lua
                .function(
                    "tight_gc",
                    Arc::new(move |vm, args| {
                        let ud = vm.arg(args, 0);
                        let id = *vm.userdata_ref::<u8>(ud).expect("u8 userdata");
                        started_cb.lock().expect("started").push(id);
                        vm.charge_fuel(30)?;
                        completed_cb.lock().expect("completed").push(id);
                        Ok(0)
                    }),
                )
                .expect("tight_gc");
            let mt = lua.gives(|vm| vm.new_table()).expect("mt");
            lua.gives(|vm| vm.raw_set_field(mt, b"__gc", gc_fn))
                .expect("set __gc");
            lua.pin(Value::Table(mt)).expect("pin mt");
            for id in 1u8..=3 {
                let _u = lua.gives(|vm| vm.userdata(id, Some(mt), 0)).expect("ud");
            }

            let first = lua.collect();
            let started_first = started.lock().expect("started").clone();
            if budget == 0 {
                assert_eq!(first, Err(Error::Limit(Limit::FuelPerTick)));
                assert!(started_first.is_empty());
            }

            lua.set_limits(
                Limits::DEFAULT
                    .with_fuel_per_call(10_000)
                    .with_fuel_per_tick(10_000),
            )
            .expect("refill limits");
            lua.collect().expect("drain remaining finalizers");

            // Every finalizer that was not yet started during the first collect() must still run.
            assert_eq!(
                *started.lock().expect("started"),
                vec![3, 2, 1],
                "lost an unstarted finalizer at tick budget {budget}"
            );
        }
    }

    #[cfg(feature = "fuel")]
    #[test]
    fn lua_vm_arms_per_call_fuel_and_resets_on_next_op() {
        static COUNTED: Program = rt::empty_program(true);
        let keys = Keys {
            hash: [1, 2],
            random: 0,
        };
        let limits = Limits::DEFAULT
            .with_fuel_per_call(0)
            .with_fuel_per_tick(500);
        let mut lua = Lua::open(&COUNTED, limits, keys);
        let globals = lua.globals();

        assert_eq!(
            lua.vm().raw_get_field(globals, b"math"),
            Err(LuaError::Limit(Limit::FuelPerCall))
        );
        assert_eq!(
            lua.vm().new_table(),
            Err(LuaError::Limit(Limit::FuelPerCall))
        );
        // Top-level setup borrow never spends tick fuel; top-level Lua operations reset fuel to ENDLESS.
        assert_eq!(lua.tick_fuel_left(), 500);
        assert!(lua.global("math").is_ok());

        // Fresh per-call budget per borrow, independent of tick fuel and prior borrows.
        lua.set_limits(
            Limits::DEFAULT
                .with_fuel_per_call(20)
                .with_fuel_per_tick(500),
        )
        .expect("limits");
        {
            let mut vm = lua.vm();
            assert_eq!(vm.fuel_left(), 20);
            vm.charge_fuel(15).expect("15 <= 20");
            assert_eq!(vm.fuel_left(), 5);
            assert_eq!(vm.charge_fuel(6), Err(LuaError::Limit(Limit::FuelPerCall)));
        }
        assert_eq!(lua.tick_fuel_left(), 500);
        assert_eq!(lua.vm().fuel_left(), 20);
        assert!(lua.vm().raw_get_field(globals, b"math").is_ok());
        assert_eq!(lua.tick_fuel_left(), 500);

        // `with_budget` uses its own explicit budget rather than `limits.fuel_per_call`.
        let (res, spent) = lua.with_budget(100, Limit::FuelPerCall, |vm| {
            assert_eq!(vm.fuel_left(), 100);
            vm.charge_fuel(35)?;
            Ok(vm.fuel_left())
        });
        assert_eq!(res, Ok(65));
        assert_eq!(spent, 35);
    }

    #[test]
    fn observe_missing_reads_validates_limits_handles_and_zero_fuel_cost() {
        static COUNTED: Program = rt::empty_program(true);
        let keys = Keys {
            hash: [17, 19],
            random: 23,
        };
        let mut lua = Lua::open(
            &COUNTED,
            Limits::DEFAULT
                .with_fuel_per_call(0)
                .with_fuel_per_tick(500),
            keys,
        );
        let globals = lua.globals();

        // Rejects > MAX_OBSERVED_TABLES (16).
        let too_many = vec![globals; MAX_OBSERVED_TABLES + 1];
        assert!(
            lua.vm()
                .observe_missing_reads(&too_many, Some(Arc::new(|_, _| {})))
                .is_err()
        );

        // Rejects invalid table handles (table 0 and out-of-range index).
        let zero = TableId(rt::Value::table(0));
        let oob = TableId(rt::Value::table(999_999));
        assert!(
            lua.vm()
                .observe_missing_reads(&[zero], Some(Arc::new(|_, _| {})))
                .is_err()
        );
        assert!(
            lua.vm()
                .observe_missing_reads(&[oob], Some(Arc::new(|_, _| {})))
                .is_err()
        );

        // Installing and removing an observer spends zero fuel (succeeds even at fuel_per_call == 0).
        let seen = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&seen);
        lua.vm()
            .observe_missing_reads(
                &[globals],
                Some(Arc::new(move |table, key| {
                    capture.lock().expect("seen").push((table, key.to_vec()));
                })),
            )
            .expect("install observer with 0 fuel");
        assert_eq!(lua.tick_fuel_left(), 500);

        // Host raw reads do not trigger the observer.
        assert_eq!(lua.global("NoSuchGlobal"), Ok(Value::Nil));
        assert!(seen.lock().expect("seen").is_empty());

        // Lua-side rawget / index on the watched table notifies on missing string keys only.
        let key = lua.string(b"MissingKey").expect("key");
        let _ = lua.vm.rawget(globals.0, key.into());
        let _ = lua.vm.rawget(globals.0, rt::Value::int(7));
        assert_eq!(
            *seen.lock().expect("seen"),
            vec![(globals, b"MissingKey".to_vec())]
        );

        // Clearing with None stops notifications.
        lua.vm()
            .observe_missing_reads(&[], None)
            .expect("clear observer");
        let _ = lua.vm.rawget(globals.0, key.into());
        assert_eq!(seen.lock().expect("seen").len(), 1);

        // Swept dead table handle is rejected by observe_missing_reads and scrubbed from active watchers.
        lua.set_limits(Limits::DEFAULT).expect("restore limits");
        let dead = lua.vm().new_table().expect("temp table");
        lua.vm()
            .observe_missing_reads(&[dead], Some(Arc::new(|_, _| {})))
            .expect("watch live temp table");
        lua.collect().expect("collect dead table");
        assert!(
            lua.vm().observe_missing_reads(&[dead], None).is_err(),
            "collected table handle must be rejected"
        );
    }

    #[cfg(feature = "fuel")]
    #[test]
    fn top_level_vm_call_refused_and_charges_no_tick_fuel() {
        static COUNTED: Program = rt::empty_program(true);
        let keys = Keys {
            hash: [29, 31],
            random: 37,
        };
        let limits = Limits::DEFAULT
            .with_fuel_per_call(20_000)
            .with_fuel_per_tick(50_000);
        let mut lua = Lua::open(&COUNTED, limits, keys);
        let noop = lua
            .function("noop", Arc::new(|vm, _| vm.results(&[Value::Number(7.0)])))
            .expect("noop");
        let caller = lua
            .function(
                "caller",
                Arc::new(move |vm, _| {
                    let out = vm.call(noop, &[])?;
                    vm.results(&out)
                }),
            )
            .expect("caller");
        lua.pin(noop).expect("pin noop");
        lua.pin(caller).expect("pin caller");

        // Top-level `Vm::call` is refused and spends zero tick fuel.
        assert_eq!(lua.vm().call(noop, &[]), Err(LuaError::Runtime));
        assert_eq!(lua.tick_fuel_left(), 50_000);

        // Exact error message matches `luagee`.
        let (res, _) = lua.with_budget(1_000, Limit::FuelPerCall, |vm| vm.call(noop, &[]));
        assert!(
            matches!(
                res,
                Err(Error::Runtime { ref message, .. })
                    if message == "Vm::call requires an active host callback; use Lua::call at top level"
            ),
            "unexpected top-level Vm::call error: {res:?}"
        );

        // Even with fuel_per_call == 0, `Vm::call` refuses with Runtime (matching `luagee`).
        lua.set_limits(
            Limits::DEFAULT
                .with_fuel_per_call(0)
                .with_fuel_per_tick(50_000),
        )
        .expect("limits");
        assert_eq!(lua.vm().call(noop, &[]), Err(LuaError::Runtime));
        assert_eq!(lua.tick_fuel_left(), 50_000);

        // Inside an active host callback, `Vm::call` succeeds normally.
        lua.set_limits(limits).expect("restore limits");
        assert_eq!(lua.call(caller, &[]), Ok(vec![Value::Number(7.0)]));
        assert!(lua.tick_fuel_left() < 50_000);
    }

    #[test]
    fn hosted_give_back_preserves_freed_and_reused_slots() {
        let mut hosted = Hosted::default();

        // 1. Normal lend, nested (recursive) lend via `share`, and return restores `Hosting::Here`.
        let first: HostFunction = Arc::new(|_, _| Ok(0));
        let slot = hosted.add(Arc::clone(&first));
        let (lent, give_back) = hosted.lend(slot);
        assert!(give_back);
        assert!(Arc::ptr_eq(&lent, &first));
        assert!(matches!(hosted.functions[slot], Hosting::Lent));

        let (nested, nested_give_back) = hosted.lend(slot);
        assert!(!nested_give_back);
        assert!(Arc::ptr_eq(&nested, &first));
        hosted.give_back(slot, None);
        assert!(matches!(hosted.functions[slot], Hosting::Lent));

        hosted.give_back(slot, Some(lent));
        assert!(matches!(hosted.functions[slot], Hosting::Here(_)));
        drop(nested);

        // 2. Removed while lent (`Hosting::Free`): stale `give_back` must not resurrect the old closure.
        let (lent, give_back) = hosted.lend(slot);
        assert!(give_back);
        hosted.remove(slot);
        assert!(matches!(hosted.functions[slot], Hosting::Free));
        hosted.give_back(slot, Some(lent));
        assert!(matches!(hosted.functions[slot], Hosting::Free));
        assert_eq!(Arc::strong_count(&first), 1);

        // 3. Removed and reused while lent (`Hosting::Here(replacement)`): stale `give_back` must
        //    preserve the replacement instead of overwriting the slot with the old closure.
        let old_sentinel = Arc::new(());
        let old_keep = Arc::clone(&old_sentinel);
        let old_fn: HostFunction = Arc::new(move |_, _| {
            let _ = &old_keep;
            Ok(0)
        });
        let replacement: HostFunction = Arc::new(|_, _| Ok(0));

        let reused_slot = hosted.add(old_fn);
        assert_eq!(reused_slot, slot);
        let (lent_old, give_back) = hosted.lend(reused_slot);
        assert!(give_back);

        hosted.remove(reused_slot);
        let replacement_slot = hosted.add(Arc::clone(&replacement));
        assert_eq!(replacement_slot, reused_slot);

        // Stale `give_back` sees `Hosting::Here(replacement)` instead of `Hosting::Lent` and drops `lent_old`.
        hosted.give_back(reused_slot, Some(lent_old));
        assert_eq!(
            Arc::strong_count(&old_sentinel),
            1,
            "stale lent closure must be dropped instead of overwriting the reused slot"
        );

        let (current, current_give_back) = hosted.lend(reused_slot);
        assert!(current_give_back);
        assert!(
            Arc::ptr_eq(&current, &replacement),
            "reused slot must still hold the replacement host function"
        );
        hosted.give_back(reused_slot, Some(current));
    }
}

#[cfg(test)]
#[path = "tests_host_panic.rs"]
mod tests_host_panic;
