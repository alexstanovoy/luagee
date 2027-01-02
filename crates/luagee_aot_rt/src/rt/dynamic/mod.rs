//! Code that shows only when the program runs: `loadstring` of any text, and files and modules nobody knew of when it was
//! compiled.
//!
//! There is one world. A function loaded at run time is a [`Func`](super::Func) like any other, over the same values,
//! tables and strings, on the same stack, with the same collector, fuel and limits; only its code is a [`Unit`] that
//! [`run`] goes through, and no Rust. So nothing is ever translated or copied between the two, and an object that is
//! reachable from both is one object.
//!
//! Every source is parsed and validated once by `luagee_syntax`, so what does not compile, is too large or is too much
//! fails here with the interpreter's words and at its limits. Then its syntax tree is made into the unit.
//!
//! None of this is in a program that does not need it: only programs compiled in open mode enable the `open` feature
//! and construct [`Loading`].

#[cfg(feature = "open")]
mod compile;
#[cfg(feature = "open")]
mod load;
#[doc(hidden)]
pub mod own;
#[cfg(feature = "open")]
mod run;
#[cfg(feature = "open")]
pub(super) use run::{evaluate, evaluate_suspendable};
#[doc(hidden)]
pub mod unit;

/// Whether this runtime can load and evaluate Lua source at run time. A program compiled to load code at run time does
/// not build without feature `open`.
pub const OPEN: bool = cfg!(feature = "open");

use std::collections::BTreeMap;

use super::async_rt::{self, Body, Cx};
use super::call::Args;
use super::error::R;
use super::facts::{self, Way};
use super::share::Shared;
use super::{GLOBALS, NATIVE, NIL, UserData, Value, Vm};
pub(super) use unit::Unit;

/// The first `proto` of functions loaded at run time, and the first number of the chunks their sites name: what follows is
/// the unit's.
pub(super) const LOADED: u32 = 1 << 30;

/// Library functions that load code, or need to know who called them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Loader {
    Load,
    LoadFile,
    DoFile,
    Require,
    Module,
}

/// What is wrong with a source, and in which line.
pub(crate) struct Fault {
    pub line: u32,
    pub message: String,
}

/// The function a source makes.
pub(crate) type Loaded = Result<Value, Fault>;

/// All there is to loading code at run time.
#[derive(Debug)]
pub struct Loading {
    /// Fills `package.loaders`; a process finds its files from here on.
    pub(super) open: fn(&mut Vm) -> R<()>,
    /// Makes a function of a source with a name.
    pub(crate) load: fn(&mut Vm, &[u8], Value) -> R<Loaded>,
    pub(super) call: fn(&mut Vm, Loader, Args) -> R<usize>,
    pub(super) resumable: async_rt::Entry,
    /// Runs one of the program's own functions without its compiled code, here or in a coroutine; or what is left of a
    /// call of one.
    pub(super) evaluate: fn(&mut Vm, Value, Args, Way) -> R<usize>,
    pub(super) evaluate_suspendable: fn(Cx, Value, Args, Way) -> Body,
    pub(super) go_on: fn(&mut Vm, Rest) -> R<usize>,
    pub(super) go_on_suspendable: fn(Cx, Rest) -> Body,
    /// What the compiler tells of the program's own places, for the runtime to watch what loaded code stores there.
    pub(super) watched: &'static facts::Watched,
}

#[cfg(feature = "open")]
impl Loading {
    pub const fn new(watched: &'static facts::Watched) -> Loading {
        Loading {
            open: load::open,
            load: load::load,
            call: load::call,
            resumable: run::enter_suspendable,
            evaluate: run::evaluate,
            evaluate_suspendable: run::evaluate_suspendable,
            go_on: run::go_on,
            go_on_suspendable: run::go_on_suspendable,
            watched,
        }
    }
}

/// What is left of a call that compiled code was left in: the values it held lie on the stack, as the evaluator has them.
#[derive(Clone, Copy, Debug)]
pub struct Rest {
    /// The program's function, and the instruction to go on with.
    pub function: u32,
    pub at: u32,
    /// Where its variables begin; how many of the values above are the results of the call it was left at.
    pub base: usize,
    pub given: usize,
    /// The arguments beyond its parameters.
    pub extra: Args,
    /// Packed `(logical_depth, stack_depth)` handed over from compiled code.
    pub depth: u64,
}

/// What a program holds that loads code.
#[derive(Default)]
pub(crate) struct Loads {
    own: own::Own,
    units: Vec<Option<Shared<Unit>>>,
    free: Vec<u32>,
    /// Total source bytes loaded over this runtime's lifetime (`Limits::scripts_size`).
    pub(crate) scripts_loaded: usize,
    /// Total chunks loaded over this runtime's lifetime (`Limits::module_count`).
    pub(crate) modules_loaded: u32,
    pub(crate) loader: Option<Box<dyn luagee_core::Loader>>,
    /// The tables that take the place of the globals, by coroutine (0 is the main program), where `setfenv(0)` set one:
    /// each goes with its coroutine.
    environments: BTreeMap<u32, u32>,
}

/// What an environment takes in its map, about.
const ENVIRONMENT: usize = 16;
/// What the place of a unit in a list counts as, the same on every system.
const PLACE: usize = 8;

impl Loads {
    pub(super) fn size(&self) -> usize {
        self.own.size()
            + self.units.capacity() * PLACE
            + self.free.capacity() * size_of::<u32>()
            + self.environments.len() * ENVIRONMENT
    }

    /// The table a coroutine has in place of the globals.
    pub(super) fn environment(&self, co: u32) -> Option<Value> {
        self.environments.get(&co).map(|table| Value::table(*table))
    }

    /// Forgets that of a coroutine that is gone; the bytes it took.
    pub(super) fn leave(&mut self, co: u32) -> usize {
        self.environments.remove(&co).map_or(0, |_| ENVIRONMENT)
    }

    /// The number the next unit gets.
    #[cfg(feature = "open")]
    fn next(&self) -> u32 {
        self.free.last().copied().unwrap_or(self.units.len() as u32)
    }

    #[cfg(feature = "open")]
    fn add(&mut self, unit: Shared<Unit>) {
        match self.free.pop() {
            Some(slot) => self.units[slot as usize] = Some(unit),
            None => self.units.push(Some(unit)),
        }
    }

    /// Forgets a unit no function is left of.
    pub(super) fn remove(&mut self, unit: &Unit) {
        self.units[unit.slot as usize] = None;
        self.free.push(unit.slot);
    }

    /// The unit of a function's `proto`, or of a site's chunk.
    fn unit(&self, number: u32) -> Option<&Unit> {
        let slot = number.checked_sub(LOADED)? as usize;
        self.units.get(slot)?.as_deref()
    }

    /// A text of the unit a site is in: the first is the chunk's name, the others say how operands are written.
    pub(super) fn text(&self, chunk: u32, number: u32) -> &[u8] {
        let texts = self.unit(chunk).map(|unit| &unit.texts);
        let text = texts.and_then(|texts| texts.get(number as usize));
        text.map_or(b"", |text| text)
    }
}

pub(crate) fn is_loaded(proto: u32) -> bool {
    (LOADED..NATIVE).contains(&proto)
}

/// What there is to say of a Lua function, wherever its code is from.
pub(super) struct About {
    /// The chunk's name as positions print it.
    pub chunk: String,
    pub line: u32,
    pub end_line: u32,
}

/// Handles of a unit that calls gave back when they ended. Counting one more user of it takes longer than the rest of
/// what entering a function does.
pub type Spares = Vec<Shared<Unit>>;

/// Cap per loaded unit so deep recursion cannot grow spare handles without bound outside `Limits::memory`.
#[cfg(feature = "open")]
pub(super) const MAX_SPARES: usize = 16;

/// Where a lent unit handle returns when an activation finishes.
#[cfg(feature = "open")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Home {
    Nowhere,
    User(u32),
    Own(u32),
}

/// The unit a function's code is in, where its handle goes back to, and the function's number there. One of the program's own
/// is a unit by itself.
#[cfg(feature = "open")]
#[inline(always)]
fn unit_of(vm: &mut Vm, f: Value) -> R<(Shared<Unit>, Home, usize)> {
    let func = &vm.funcs[f.at()];
    if func.proto < LOADED {
        let own = func.proto;
        return Ok((vm.own_unit(own)?, Home::Own(own), 0));
    }
    let [unit, number, _] = func.up;
    let home = unit.at();
    let UserData::Unit(unit, spares) = &mut vm.x.users[home].data else {
        unreachable!("such a function captures its unit");
    };
    let unit = spares.pop().unwrap_or_else(|| Shared::clone(unit));
    Ok((unit, Home::User(home as u32), number.i() as usize))
}

impl Vm {
    /// A call that ended has no use for its handle any more.
    #[cfg(feature = "open")]
    #[inline(always)]
    fn keep_unit(&mut self, unit: Shared<Unit>, home: Home) {
        match home {
            Home::User(home) => {
                if let Some(user) = self.x.users.get_mut(home as usize)
                    && let UserData::Unit(of, spares) = &mut user.data
                    && Shared::ptr_eq(of, &unit)
                    && spares.len() < MAX_SPARES
                {
                    spares.push(unit);
                }
            }
            Home::Own(proto) => self.keep_own_unit(proto, unit),
            Home::Nowhere => {}
        }
    }
}

impl Vm {
    /// None for a library function.
    pub(super) fn about(&self, f: Value) -> Option<About> {
        match self.funcs[f.at()].proto {
            NATIVE.. => None,
            LOADED.. => {
                let [unit, number, _] = self.funcs[f.at()].up;
                let UserData::Unit(unit, _) = &self.x.users[unit.at()].data else {
                    return None;
                };
                let function = &unit.functions[number.i() as usize];
                Some(About {
                    chunk: String::from_utf8_lossy(&unit.texts[0]).into_owned(),
                    line: function.line,
                    end_line: function.end_line,
                })
            }
            proto => {
                let proto = &self.x.program.protos[proto as usize];
                Some(About {
                    chunk: luagee_core::chunk_id(self.x.program.texts.get(proto.source)),
                    line: proto.line,
                    end_line: proto.end_line,
                })
            }
        }
    }

    /// The name of the chunk a function is from, as it was given.
    pub(super) fn source_of(&mut self, f: Value) -> Value {
        let name = match self.funcs[f.at()].proto {
            NATIVE.. => b"=[C]",
            LOADED.. => {
                let unit = self.funcs[f.at()].up[0];
                return match &self.x.users[unit.at()].data {
                    UserData::Unit(unit, _) => unit.source,
                    _ => NIL,
                };
            }
            proto => {
                let program = self.x.program;
                program.texts.get(program.protos[proto as usize].source)
            }
        };
        self.str(name)
    }

    /// The table new chunks have their globals in, and functions of the library: the running coroutine's.
    pub(crate) fn environment(&self) -> Value {
        let set = self.x.loads.environment(self.x.current);
        set.unwrap_or(GLOBALS)
    }

    pub(super) fn set_environment(&mut self, table: Value) -> R<()> {
        self.stray_special(facts::ENVIRONMENT, table)?;
        self.give_environment(self.x.current, table);
        Ok(())
    }

    fn give_environment(&mut self, co: u32, table: Value) {
        let environments = &mut self.x.loads.environments;
        if environments.insert(co, table.at() as u32).is_none() {
            self.count_aside(ENVIRONMENT as isize);
        }
    }

    /// A new coroutine has the environment of the one that makes it.
    pub(super) fn inherit_environment(&mut self, co: Value) {
        if let Some(table) = self.x.loads.environment(self.x.current) {
            self.give_environment(co.at() as u32, table);
        }
    }

    /// Runs one of the program's functions without its compiled code.
    #[cold]
    pub(super) fn evaluate(&mut self, f: Value, a: Args, way: Way) -> R<usize> {
        match self.x.program.loading {
            Some(loading) => (loading.evaluate)(self, f, a, way),
            None => unreachable!("only a program that loads code is not known to its end"),
        }
    }

    /// Has the program load something, if it can.
    pub(super) fn load_with(&mut self, loader: Loader, a: Args) -> Option<R<usize>> {
        let loading = self.x.program.loading?;
        Some((loading.call)(self, loader, a))
    }
}
