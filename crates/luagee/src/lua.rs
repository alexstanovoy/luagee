//! The host's handle on an interpreter.

use std::rc::Rc;

use crate::heap::{Function, NativeFn};
use crate::parser::ParseError;
use crate::value::{LocalHandle, SlotVal, TableId, Value};
use crate::vm::{LuaError, PrintSink, Thrown, Vm};
use crate::{Error, Limit, Limits};

/// A host function: it reads its arguments with [`Vm`]'s accessors and pushes its results, returning their count.
pub type HostFunction = Rc<crate::heap::HostFn>;

/// What an interpreter's randomness comes from: both chosen by the host, as the library takes nothing from the
/// operating system (it runs the same everywhere, wasm included).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    /// The key of the table hash. It must be secret to the scripts and different for every interpreter (draw it from
    /// the host's entropy): a script that learned it could choose keys that collide. No result depends on it:
    /// output, iteration order, fuel spent and memory counted are the same under every key (see `docs/guarantees.md`).
    pub hash: [u64; 2],
    /// The seed of `math.random`'s stream: the same seed and calls give the same numbers.
    pub random: u64,
}

/// A sandboxed interpreter with the standard library open. Interpreters share no script state; an opaque
/// process-local identity counter distinguishes their host handles, even with identical keys.
pub struct Lua {
    vm: Vm,
}

/// Restores top-level call state on both normal return and host Rust unwinding.
struct CallScope<'a> {
    vm: &'a mut Vm,
    slot: usize,
    budget: u64,
    charge_tick: bool,
    completed: bool,
}

impl Drop for CallScope<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.vm.retired = true;
        }
        if self.charge_tick {
            self.vm.tick_fuel = self
                .vm
                .tick_fuel
                .saturating_sub(self.budget.saturating_sub(self.vm.heap.fuel.left));
        }
        self.vm.stack.truncate(self.slot);
        self.vm.temp_roots.clear();
        self.vm.frames.clear();
        self.vm.native_depth = 0;
        self.vm.host_depth = 0;
        self.vm.active_serial = 0;
        self.vm.call_site = crate::vm::CallSite::None;
        self.vm.yielding = false;
    }
}

/// Compiles source into a function in the thread's globals: Ok(Err(message)) when it does not compile.
pub(crate) fn compile_chunk(
    vm: &mut Vm,
    source: &[u8],
    name: LocalHandle,
    chunk: &str,
) -> Result<Result<SlotVal, String>, LuaError> {
    let budget = vm.heap.cap.saturating_sub(vm.heap.memory);
    let (block, captured) = match crate::parser::parse(
        source,
        vm.limits.syntax_depth,
        vm.limits.string_length,
        budget,
        &mut vm.heap.fuel,
    ) {
        Ok(parsed) => parsed,
        Err(ParseError::Syntax(e)) => return Ok(Err(format!("{chunk}:{}: {}", e.line, e.message))),
        Err(ParseError::Limit(limit)) => return Err(LuaError::Limit(limit)),
    };
    let (proto, charged_protos) = match crate::compiler::compile(
        &block,
        captured,
        chunk.into(),
        name,
        &mut vm.heap,
        vm.limits.syntax_depth,
        vm.limits.function_upvalues,
    ) {
        Ok(compiled) => compiled,
        Err(ParseError::Syntax(e)) => return Ok(Err(format!("{chunk}:{}: {}", e.line, e.message))),
        Err(ParseError::Limit(limit)) => return Err(LuaError::Limit(limit)),
    };
    let function = Function::Lua {
        proto,
        upvalues: Rc::from(Vec::new()),
        env: vm.globals,
    };
    let id = match vm.heap.new_function(function) {
        Ok(id) => id,
        Err(error) => {
            vm.heap.memory = vm.heap.memory.saturating_sub(charged_protos);
            return Err(error);
        }
    };
    vm.heap.record_swept_delta(charged_protos);
    Ok(Ok(SlotVal::Function(id)))
}

impl Lua {
    /// An interpreter with these limits and keys; `Error::InvalidLimits` when the limits cannot hold one.
    pub fn new(limits: Limits, keys: Keys) -> Result<Lua, Error> {
        limits.validate().map_err(Error::InvalidLimits)?;
        let owner = crate::value::next_owner()?;
        let mut vm = Vm::new(limits, keys, owner).map_err(|e| to_error(&mut None, e))?;
        vm.unmetered(crate::stdlib::open)
            .map_err(|e| to_error(&mut None, e))?;
        Ok(Lua { vm })
    }

    /// Where `print` writes; without one it writes nothing.
    pub fn set_print(&mut self, sink: PrintSink) {
        self.vm.print = Some(sink);
    }

    /// What `require` and `dofile` read modules from; without one, no module is found.
    pub fn set_loader(&mut self, loader: impl crate::Loader + 'static) {
        self.vm.loader = Some(Box::new(loader));
    }

    /// Starts a host tick: the fuel all calls of the tick may spend is full again.
    pub fn begin_tick(&mut self) {
        self.vm.tick_fuel = self.vm.limits.fuel_per_tick;
        self.vm.heap.fuel.left = self.vm.limits.fuel_per_call.min(self.vm.tick_fuel);
        self.vm.heap.fuel.limit = if self.vm.limits.fuel_per_call <= self.vm.tick_fuel {
            Limit::FuelPerCall
        } else {
            Limit::FuelPerTick
        };
    }

    /// The fuel the current tick has left; what the tick's calls spent is `fuel_per_tick` minus this.
    #[must_use]
    pub fn tick_fuel_left(&self) -> u64 {
        self.vm.tick_fuel
    }

    /// Compiles source into a function (not run yet). The chunk name is what error positions print.
    pub fn load(&mut self, chunk: &str, source: &[u8]) -> Result<Value, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        // The host's own loading is not a script's work: it spends no script fuel (the source limits still hold).
        // As a file is in Lua, the chunk's source is "@" and its name.
        let (saved_scripts, saved_modules) = (vm.scripts_loaded, vm.modules_loaded);
        let attempt = |vm: &mut Vm| {
            vm.heap
                .intern(format!("@{chunk}").as_bytes())
                .and_then(|name| crate::stdlib::compile_source(vm, source, name, chunk, 0))
        };
        let compiled = match vm.unmetered(attempt) {
            Err(LuaError::Limit(Limit::Memory)) => {
                vm.scripts_loaded = saved_scripts;
                vm.modules_loaded = saved_modules;
                vm.unmetered(|vm| vm.unwind_scope(|vm| vm.collect()))
                    .and_then(|()| vm.unmetered(attempt))
            }
            other => other,
        };
        let compiled = compiled.map_err(|e| to_error(&mut Some(vm), e))?;
        compiled
            .map(|slot| vm.to_value(slot))
            .map_err(|message: String| Error::Syntax {
                chunk: chunk.to_owned(),
                line: line_of(&message),
                message,
            })
    }

    fn run_with_budget<T>(
        &mut self,
        budget: u64,
        limit: Limit,
        charge_tick: bool,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> (Result<T, Error>, u64) {
        if let Err(error) = self.ensure_active() {
            return (Err(error), 0);
        }
        let vm = &mut self.vm;
        vm.heap.fuel.left = budget;
        vm.heap.fuel.limit = limit;
        let slot = vm.stack.len();
        let mut scope = CallScope {
            vm,
            slot,
            budget,
            charge_tick,
            completed: false,
        };
        let vm = &mut *scope.vm;
        let result = f(vm);
        let result = if vm.retired {
            Err(Error::Runtime {
                message: crate::error::RETIRED_MESSAGE.to_owned(),
                traceback: Vec::new(),
            })
        } else {
            result.map_err(|error| {
                let error = match error {
                    LuaError::Runtime(thrown) => match vm.validate(thrown.value) {
                        Ok(()) => LuaError::Runtime(thrown),
                        Err(stale) => stale,
                    },
                    other => other,
                };
                let error = vm.locate(error, None);
                // Exporting a script's error can copy a string or convert a number before returning to the host.
                if let LuaError::Runtime(thrown) = &error {
                    let (price, bytes) = match thrown.value {
                        Value::String(message) => {
                            let length = vm.heap.string(message.0.to_local()).len();
                            (length as u64 / 16, length)
                        }
                        Value::Number(n) => (crate::number::default_format_fuel(n), 0),
                        _ => (0, 0),
                    };
                    if let Err(limit) = vm.charge_fuel(price) {
                        return to_error(&mut Some(vm), limit);
                    }
                    crate::work::visit(crate::work::Work::Bytes, bytes);
                }
                to_error(&mut Some(vm), error)
            })
        };
        let spent = budget.saturating_sub(vm.heap.fuel.left);
        scope.completed = true;
        (result, spent)
    }

    /// Calls a function with arguments under an explicit fuel budget and limit, returning its results and the fuel
    /// spent (including on error). Deducts spent fuel from the tick budget only when `charge_tick` is true.
    pub fn call_with_budget(
        &mut self,
        function: Value,
        args: &[Value],
        budget: u64,
        limit: Limit,
        charge_tick: bool,
    ) -> (Result<Vec<Value>, Error>, u64) {
        self.run_with_budget(budget, limit, charge_tick, |vm| {
            let slot = vm.stack.len();
            vm.charge_fuel(1 + args.len() as u64 / crate::vm::VALUES_PER_FUEL as u64)?;
            vm.validate(function)?;
            for &value in args {
                vm.validate(value)?;
            }
            vm.push(SlotVal::from_validated(function))?;
            for &arg in args {
                vm.push(SlotVal::from_validated(arg))?;
            }
            let count = vm.call_value(slot, args.len())?;
            if vm.heap.memory > vm.heap.cap {
                vm.gc_point()?;
            }
            let owner = vm.owner;
            Ok(vm.stack[slot..slot + count]
                .iter()
                .map(|&v| v.to_value(owner))
                .collect())
        })
    }

    /// Calls a function with arguments under the call's and the tick's fuel; its results.
    pub fn call(&mut self, function: Value, args: &[Value]) -> Result<Vec<Value>, Error> {
        let budget = self.vm.limits.fuel_per_call.min(self.vm.tick_fuel);
        let limit = if self.vm.limits.fuel_per_call <= self.vm.tick_fuel {
            Limit::FuelPerCall
        } else {
            Limit::FuelPerTick
        };
        self.call_with_budget(function, args, budget, limit, true).0
    }

    /// Runs a host operation on the [`Vm`] under an explicit fuel budget and limit, returning its result and the fuel
    /// spent (including on error), and deducting the spent fuel from the tick budget.
    pub fn with_budget<T>(
        &mut self,
        budget: u64,
        limit: Limit,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> (Result<T, Error>, u64) {
        self.run_with_budget(budget, limit, true, f)
    }

    /// Loads and runs a chunk.
    pub fn exec(&mut self, chunk: &str, source: &[u8]) -> Result<Vec<Value>, Error> {
        let function = self.load(chunk, source)?;
        self.call(function, &[])
    }

    /// Keeps a value alive across calls until [`unpin`](Self::unpin).
    pub fn pin(&mut self, value: Value) -> Result<(), Error> {
        self.ensure_active()?;
        // Setup, like `load`, is outside script execution; a result can be rooted after the call spent its fuel.
        let vm = &mut self.vm;
        vm.unmetered(|vm| vm.pin(value))
            .map_err(|e| to_error(&mut Some(vm), e))
    }

    /// Releases one matching pin; false if it was not pinned. Root storage and scans are bounded.
    pub fn unpin(&mut self, value: Value) -> Result<bool, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        vm.unmetered(|vm| vm.unpin(value))
            .map_err(|e| to_error(&mut Some(vm), e))
    }

    /// A string value created during trusted host setup, outside script fuel accounting.
    /// Memory and string-length limits still apply; callbacks use `Vm::new_string` under their active budget.
    pub fn string(&mut self, bytes: &[u8]) -> Result<Value, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        vm.unmetered(|vm| vm.new_string(bytes))
            .map_err(|e| to_error(&mut Some(vm), e))
    }

    /// A string value's bytes.
    #[must_use]
    pub fn bytes(&self, value: Value) -> Option<&[u8]> {
        self.vm.bytes(value)
    }

    /// The globals table.
    #[must_use]
    pub fn globals(&self) -> TableId {
        self.vm.to_table_id(self.vm.globals)
    }

    /// `globals[name]`, without metamethods.
    pub fn global(&mut self, name: &str) -> Result<Value, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        vm.unmetered(|vm| vm.get_field(vm.globals, name).map(|v| vm.to_value(v)))
            .map_err(|e| to_error(&mut Some(vm), e))
    }

    /// `globals[name] = value`, without metamethods.
    pub fn set_global(&mut self, name: &str, value: Value) -> Result<(), Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        vm.unmetered(|vm| {
            vm.validate(value)
                .and_then(|()| vm.set_field(vm.globals, name, SlotVal::from_validated(value)))
        })
        .map_err(|e| to_error(&mut Some(vm), e))
    }

    /// Sets a Lua function's environment table behind the collector's write barrier.
    /// Rejects stale/foreign handles, non-function values, and native functions.
    pub fn set_env(&mut self, function: Value, env: TableId) -> Result<(), Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        vm.unmetered(|vm| {
            vm.validate(function)?;
            vm.validate(Value::Table(env))?;
            let Value::Function(id) = function else {
                return Err(vm.error("Lua function expected"));
            };
            if !vm.set_function_env(id.0.to_local(), env.0.to_local()) {
                return Err(vm.error("cannot change environment of native function"));
            }
            Ok(())
        })
        .map_err(|e| to_error(&mut Some(vm), e))
    }

    /// A Lua function's environment table, or `None` for native functions, non-function values,
    /// stale/foreign handles, or a retired interpreter.
    #[must_use]
    pub fn env(&self, function: Value) -> Option<TableId> {
        if self.vm.retired {
            return None;
        }
        match function {
            Value::Function(id) => match self.vm.heap.functions.try_get(id.0)? {
                Function::Lua { env, .. } => Some(self.vm.to_table_id(*env)),
                Function::Native { .. } => None,
            },
            _ => None,
        }
    }

    /// A function value calling the host.
    pub fn function(&mut self, name: &'static str, f: HostFunction) -> Result<Value, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        let function = Function::Native {
            function: NativeFn::Host(f),
            upvalues: Box::new([]),
            name,
        };
        let id = vm
            .unmetered(|vm| vm.heap.new_function(function))
            .map_err(|e| to_error(&mut Some(vm), e))?;
        Ok(vm.to_value(SlotVal::Function(id)))
    }

    /// A userdata value carrying host data, with a metatable (its methods and operators) or none.
    pub fn userdata(
        &mut self,
        data: Box<dyn std::any::Any>,
        metatable: Option<TableId>,
    ) -> Result<Value, Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        let id = vm
            .unmetered(|vm| {
                let meta_local = match metatable {
                    Some(meta) => {
                        vm.validate(Value::Table(meta))?;
                        Some(meta.0.to_local())
                    }
                    None => None,
                };
                vm.heap.new_userdata(data, meta_local)
            })
            .map_err(|e| to_error(&mut Some(vm), e))?;
        Ok(vm.to_value(SlotVal::Userdata(id)))
    }

    /// The host data of a userdata value, if it is one of type `T`.
    #[must_use]
    pub fn userdata_ref<T: 'static>(&self, value: Value) -> Option<&T> {
        self.vm.userdata_ref(value)
    }

    /// Mutably borrows typed host data; wrong types and collected handles return None.
    /// Mutation must stay within the object's declared retained allocation, as for [`Vm::userdata_mut`].
    #[must_use]
    pub fn userdata_mut<T: 'static>(&mut self, value: Value) -> Option<&mut T> {
        self.vm.userdata_mut(value)
    }

    /// The bytes the interpreter holds, as it counts them.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.vm.heap.memory
    }

    /// Runs a whole collection now, outside any call's fuel, and sets the threshold of the next one from what is alive.
    /// A host that builds a large heap with host calls (they run no instruction, so the collector gets no point to
    /// start at) calls it once after its setup: otherwise the first metered call starts the collection and pays for
    /// tracing the whole heap. It fails only when what is alive is over the memory cap.
    pub fn collect(&mut self) -> Result<(), Error> {
        self.ensure_active()?;
        let vm = &mut self.vm;
        vm.unmetered(|vm| vm.unwind_scope(|vm| vm.collect()))
            .map_err(|e| to_error(&mut Some(vm), e))
    }

    /// A test mode of the collector: collect far more often than needed, so that a value the collector fails to see
    /// shows up at once. For tests and fuzzing; it makes everything much slower.
    #[doc(hidden)]
    pub fn set_gc_stress(&mut self, stress: crate::vm::GcStress) {
        self.vm.gc_stress = stress;
        self.vm.gc_threshold = self.vm.next_threshold(self.vm.heap.memory);
    }

    fn ensure_active(&self) -> Result<(), Error> {
        if self.vm.retired {
            Err(Error::Runtime {
                message: crate::error::RETIRED_MESSAGE.to_owned(),
                traceback: Vec::new(),
            })
        } else {
            Ok(())
        }
    }

    /// A trusted top-level setup borrow with fresh per-call fuel, independent of the last script call.
    /// Setup never spends tick fuel and cannot execute Lua through `Vm::call`; use `Lua::call` for execution.
    /// Callbacks receive their active VM directly and share the executing call's budget.
    pub fn vm(&mut self) -> &mut Vm {
        self.vm.heap.fuel.left = if self.vm.retired {
            0
        } else {
            self.vm.limits.fuel_per_call
        };
        self.vm.heap.fuel.limit = Limit::FuelPerCall;
        &mut self.vm
    }
}

fn line_of(message: &str) -> u32 {
    message
        .split(':')
        .nth(1)
        .and_then(|l| l.parse().ok())
        .unwrap_or(0)
}

/// The host's view of an error: the message as text.
fn to_error(vm: &mut Option<&mut Vm>, error: LuaError) -> Error {
    match error {
        LuaError::Limit(limit) => Error::Limit(limit),
        LuaError::Runtime(thrown) => {
            let Thrown {
                value, traceback, ..
            } = *thrown;
            let message = match (vm, value) {
                (Some(vm), Value::String(s)) => text(vm, s.0.to_local()),
                (Some(vm), Value::Number(n)) => {
                    let _ = vm;
                    crate::number::format(n)
                }
                (_, Value::Nil) => "nil".to_owned(),
                (_, other) => format!("(error object is a {} value)", other.type_name()),
            };
            Error::Runtime {
                message,
                traceback: traceback.lines(),
            }
        }
    }
}

fn text(vm: &Vm, s: LocalHandle) -> String {
    String::from_utf8_lossy(vm.heap.string(s)).into_owned()
}
