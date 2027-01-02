//! The runtime a transpiled program links: values, tables, strings, the collector, calls, errors and the library.
//!
//! Generated code holds the one `&mut Vm` and names objects by index, so nothing here needs `unsafe`. A call either
//! goes straight to a Rust function with typed parameters, or through [`Entry`] with its arguments on [`Vm::stack`].

pub mod async_rt;
pub mod build;
mod call;
pub mod codec;
mod digest;
pub mod dynamic;
mod error;
mod explain;
pub mod facts;
mod fuel;
mod gc;
mod r#gen;
mod held;
mod leave;
pub mod lib;
mod memory;
pub mod num;
mod ops;
pub mod pattern;
mod share;
mod string;
mod table;
#[cfg(test)]
mod tests;
mod text;
mod trace;
mod underway;
mod value;

pub use call::{Args, Entry, Quick, spill};
#[cfg(feature = "open")]
pub use call::{evaluated, evaluated_suspendable};
pub use digest::{Digest, sha256};
pub use dynamic::OPEN;
pub(crate) use error::Fault;
#[doc(hidden)]
pub use error::named_operand;
pub use error::{R, Site, Texts, Thrown};
pub(crate) use explain::Explaining;
pub(crate) use fuel::ENDLESS;
pub use fuel::FUEL;
pub use r#gen::{Cursor, UNSET, compact_stack_size, math_mode, run, run_compact, uncalled};
pub use lib::EMPTY;
pub use luagee_core::{Limits, MathMode};
pub use ops::{Op, Step};
pub use string::{INTERNED, append_number};
pub use table::{CUSTOM_ORDER, Entry as TableEntry, SLOTS, Seed, Table};
pub use text::Text;
pub(crate) use underway::Underway;
pub use value::{FALSE, NIL, SHORT_MAX, TRUE, Value};

use std::cell::Cell;

use memory::CELL_SIZE;
pub(crate) use memory::OBJECT;

/// What a call adds to the depth. One in tail position adds less, not nothing: it takes native stack too.
pub const CALL: u32 = 64;

/// The deepest nesting of calls, as the interpreter's default limit.
pub const CALL_DEPTH: u32 = 10_000 * CALL;

/// Base native stack frame slack above logical `call_depth` (for small host `call_depth` limits).
const STACK_SLACK_BASE: u32 = 64;
/// Proportional native stack slack divisor: adds `call_depth / 4` (+25%, i.e., +16 native units per
/// logical level) so cycles mixing tail calls or resumable-builtin callbacks hit logical `CALL_DEPTH` first.
const STACK_SLACK_DIV: u32 = 4;

/// Total native stack budget (in units of `1/CALL` frame) for a given logical `call_depth` limit.
#[must_use]
pub(crate) const fn native_stack_budget(call_depth: u32) -> u32 {
    let capped = if call_depth > CALL_DEPTH / CALL {
        CALL_DEPTH / CALL
    } else {
        call_depth
    };
    (capped + STACK_SLACK_BASE + capped / STACK_SLACK_DIV) * CALL
}

/// Native Rust stack ceiling at default `CALL_DEPTH` (backed by `host::stack_size`), allowing
/// proportional slack above `CALL_DEPTH` so normal coroutine resumes, tail-call bridges, and
/// resumable-builtin transitions hit logical `CALL_DEPTH` first for exact cross-engine parity
/// while unbounded native growth still overflows cleanly.
pub const STACK_LIMIT: u32 = native_stack_budget(CALL_DEPTH / CALL);

/// How deeply native functions and coroutine resumes may nest Lua calls ("C stack overflow" past it),
/// matching the interpreter's `MAX_NATIVE_DEPTH`.
pub const MAX_C_DEPTH: u32 = 200;

/// The stack room above `top` every callee may use without asking.
pub const MARGIN: usize = 64;

/// The globals' table.
pub const GLOBALS: Value = Value::table(1);

/// Metamethods. A table remembers which of the first sixteen it lacks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Tm {
    Index,
    NewIndex,
    Call,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Unm,
    Concat,
    Len,
    Eq,
    Lt,
    Le,
    Mode,
    ToString,
    Metatable,
    Gc,
}

/// The strings the runtime itself looks up, at the start of every program's constants.
pub const NAMES: [&[u8]; 13] = [
    b"__index",
    b"__newindex",
    b"__call",
    b"__concat",
    b"__mode",
    b"__tostring",
    b"__metatable",
    b"string",
    b"function",
    b"number",
    b"boolean",
    b"userdata",
    b"thread",
];

const _: () = {
    let mut i = 0;
    while i < NAMES.len() {
        assert!(NAMES[i].len() > value::SHORT_MAX);
        assert!(NAMES[i].len() <= INTERNED);
        i += 1;
    }
};

impl Tm {
    pub const fn name(self) -> Value {
        match self {
            Tm::Index => Value::heap_str(0, false),
            Tm::NewIndex => Value::heap_str(1, false),
            Tm::Call => Value::heap_str(2, false),
            Tm::Concat => Value::heap_str(3, false),
            Tm::Mode => Value::heap_str(4, false),
            Tm::ToString => Value::heap_str(5, false),
            Tm::Metatable => Value::heap_str(6, false),
            Tm::Add => Value::short(b"__add"),
            Tm::Sub => Value::short(b"__sub"),
            Tm::Mul => Value::short(b"__mul"),
            Tm::Div => Value::short(b"__div"),
            Tm::Mod => Value::short(b"__mod"),
            Tm::Pow => Value::short(b"__pow"),
            Tm::Unm => Value::short(b"__unm"),
            Tm::Len => Value::short(b"__len"),
            Tm::Eq => Value::short(b"__eq"),
            Tm::Lt => Value::short(b"__lt"),
            Tm::Le => Value::short(b"__le"),
            Tm::Gc => Value::short(b"__gc"),
        }
    }
}

/// A Lua function: compiled code or a library function, and what it captured.
#[derive(Clone, Debug)]
pub struct Func {
    pub entry: Entry,
    pub quick: Quick,
    pub up: [Value; 3],
    pub more: Box<[Value]>,
    /// Its [`Proto`], or `NATIVE` and more for a library function.
    pub proto: u32,
    /// Its environment's table.
    pub env: u32,
    mark: u8,
    /// It was made by code of the program that is to run once and ran again: it captured other variables than the ones
    /// compiled code uses, and never runs as compiled. Or it is one of the library's, and not the program made it.
    pub fresh: bool,
    /// The count of marks when a call of it was last found to run as compiled, for one that has the program's globals and
    /// may run any number of times; 0 before that. What was found stays true until the next mark, but for its globals
    /// and what it is given.
    vetted: u32,
    /// Found at the same time: whatever it is given is what the compiler reckoned with; and a coroutine may have to wait
    /// in it, which its compiled code cannot.
    takes_anything: bool,
    waits: bool,
}

/// In a table's `layout`: it has no slots, and the number only tells which class of tables it is one of.
pub const PLAIN: u32 = 1 << 31;

/// The first `proto` of library functions.
pub const NATIVE: u32 = 1 << 31;
/// The number of a host's function: those of the library begin after it.
pub(crate) const HOSTED: u32 = NATIVE;

/// What the runtime knows of a compiled function.
#[derive(Debug)]
pub struct Proto {
    /// The chunk's name as given (`@file`), as `debug.getinfo` reports it: a number among the [`Texts`].
    pub source: u32,
    pub line: u32,
    pub end_line: u32,
    /// The function for coroutine bodies, when it may yield, and how many bytes one is taken to need.
    pub resumable: Option<async_rt::Entry>,
    pub frame: u32,
    /// A host may call it: its parameters take any values.
    pub exported: bool,
    pub globals: Globals,
}

/// Where a function's code looks for its globals.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Globals {
    /// At fixed places: they are always the program's.
    Program,
    /// In its environment, whatever that is.
    Environment,
    /// In its environment, which must be another than the program's.
    Own,
}

/// A compile-time limit frontier entry for a precompiled chunk (recorded in exact execution order:
/// Phase-1 lex/parse steps followed by Phase-2 checker steps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkLimit {
    /// Identifier or string literal byte length exceeding all prior lengths.
    StringLen { len: usize, line: u32 },
    /// Parser or checker effective `syntax_depth` exceeding all prior depths in that phase.
    SyntaxDepth { depth: u32, line: u32 },
    /// Function upvalue count exceeding all prior upvalue counts across the chunk.
    Upvalues { count: u8, line: u32, defined: u32 },
}

/// A chunk a host loads by its name and text.
#[derive(Debug)]
pub struct Chunk {
    pub name: &'static str,
    /// The [`sha256`] of its text.
    pub text: Digest,
    pub entry: Entry,
    pub quick: Quick,
    pub proto: u32,
    /// Canonical load + parse fuel for compiling this chunk's source at runtime.
    pub compile_fuel: u64,
    /// Ordered compile-time limit frontier used by `host::Lua::load` to match interpreter errors.
    pub limits: &'static [ChunkLimit],
}

/// A module compiled with the program, for `require` calls that go through the library or dynamic loader.
#[derive(Debug)]
pub struct Module {
    pub name: &'static [u8],
    /// Fixed pre-allocated function index when the module runs at most once; `None` when it may reload.
    pub index: Option<u32>,
    pub entry: Entry,
    pub quick: Quick,
    pub proto: u32,
    pub compile_fuel: u64,
}

/// A compiled program, as its generated crate describes it.
#[derive(Debug)]
pub struct Program {
    /// Puts what exists from the start in its place.
    pub open: fn(&mut Vm),
    /// The code and the function object of the main chunk.
    pub main: Entry,
    pub main_index: u32,
    pub chunks: &'static [Chunk],
    /// Its calls are kept, for tracebacks.
    pub traced: bool,
    /// Every compiled function traces all its calls (not only sites leading to strangers).
    pub all_traced: bool,
    /// It counts fuel.
    pub counts: bool,
    pub texts: Texts,
    /// The first texts after the empty one are the constant strings longer than [`SHORT_MAX`], in the order of their
    /// indexes after [`NAMES`]: this many.
    pub strings: u32,
    pub protos: &'static [Proto],
    /// The keys of each layout's slots; layout 0 is empty.
    pub layouts: &'static [&'static [Value]],
    /// Canonical slot insertion order for each layout.
    pub orders: &'static [&'static [u16]],
    /// Uniform initial hash capacity per layout (`0` if empty or varying across constructors).
    pub order_caps: &'static [u16],
    /// The layout of the globals' table, whose slots are static values, and the first of those.
    pub global_layout: u32,
    pub first_global: usize,
    /// Whether the code expects that a host gives it that table.
    pub gives_globals: bool,
    /// Whether the code expects that a host changes the metatable of strings or the `string` library.
    pub changes_strings: bool,
    /// Names in the `string` library that a host declared in `Host::gives` (sorted).
    pub string_gives: &'static [&'static [u8]],
    /// How it loads code that was not there when it was compiled; None if it never does.
    pub loading: Option<&'static dynamic::Loading>,
    /// The files such a program was compiled with, by the names it asks for them.
    pub files: &'static [Chunk],
    /// The modules `require` finds, for calls the compiler does not inline or dynamic reloads.
    pub modules: &'static [Module],
    /// How many static values and integers the program uses.
    pub statics: usize,
    pub ints: usize,
    /// Tables and functions made once, at fixed indexes; the first ones are never freed.
    pub tables: usize,
    pub pinned_tables: usize,
    pub funcs: usize,
    pub pinned_funcs: usize,
    /// What those functions are: their indexes, code and prototypes.
    pub once: &'static [(u32, Entry, Quick, u32)],
    /// What it may take when it runs as a process, where nobody says otherwise. A host has limits of its own.
    pub limits: Limits,
}

impl Program {
    /// The chunk that was compiled from this text under this name. Only a text whose name is known is worth a digest.
    pub(crate) fn chunk(&self, name: &str, text: &[u8]) -> Option<&'static Chunk> {
        let mut named = self.chunks.iter().filter(|c| c.name == name).peekable();
        named.peek()?;
        let text = sha256(text);
        named.find(|c| c.text == text)
    }
}

/// A userdata: a proxy, a string buffer, or a host's value.
#[derive(Default)]
pub struct User {
    pub meta: u32,
    pub data: UserData,
    /// The bytes a host's value holds.
    held: isize,
    /// Creation order: finalizers run newest first.
    serial: u64,
    finalize: bool,
    mark: u8,
}

#[derive(Default)]
pub enum UserData {
    #[default]
    None,
    Buffer(Box<lib::buffer::Buffer>),
    /// Code that was loaded at run time.
    Unit(share::Shared<dynamic::Unit>, dynamic::Spares),
    Host(Box<dyn std::any::Any + Send>),
}

impl User {
    /// Its bytes, with those it holds elsewhere.
    fn size(&self) -> isize {
        let held = match &self.data {
            UserData::Buffer(buffer) => buffer.size(),
            _ => self.held,
        };
        USER_SIZE + held
    }

    /// Opaque bytes held outside the Lua object graph (host storage or `string.buffer` backing),
    /// counted toward `Limits::memory` but never scanned by the collector.
    pub(super) fn opaque_bytes(&self) -> isize {
        match &self.data {
            UserData::Host(_) => self.held,
            UserData::Buffer(buffer) => buffer.size(),
            UserData::None | UserData::Unit(..) => 0,
        }
    }
}

impl UserData {
    fn children(&self, gray: &mut Vec<Value>) {
        match self {
            UserData::Buffer(buffer) => gray.extend(buffer.children()),
            UserData::Unit(unit, _) => gray.extend(unit.children()),
            UserData::None | UserData::Host(_) => {}
        }
    }
}

/// What objects count for in bytes, without what they hold elsewhere: their sizes where pointers have 64 bits, and the
/// same everywhere, because fuel and the moments of collections follow from them. A userdata's has a small value of a
/// host in it.
pub(crate) const TABLE_SIZE: isize = 128;
const FUNC_SIZE: isize = 72;
const STR_SIZE: isize = 56;
const USER_SIZE: isize = 64;

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Table>() as isize == TABLE_SIZE);
    assert!(size_of::<Func>() as isize == FUNC_SIZE);
    assert!(size_of::<string::Str>() as isize == STR_SIZE);
    assert!(size_of::<User>() as isize <= USER_SIZE);
    assert!(size_of::<Vm>() == 192, "a switch moves whole cache lines");
};

/// The free places of the arenas; the links are in the dead objects.
#[derive(Default)]
struct Free {
    tables: gc::Places,
    funcs: gc::Places,
    cells: gc::Places,
    strs: gc::Places,
    users: gc::Places,
    threads: gc::Places,
}

/// The state of a program. What generated code touches all the time is here, the rest in [`Cold`].
///
/// A coroutine's code finds the state in a cell, so every switch swaps it. Two cache lines are left alone for long
/// and move whole; what a switch has just written is in the third, and moves by itself: read back at once as part of
/// something wider, it would have to reach the cache first.
#[repr(C, align(64))]
pub struct Vm {
    pub tables: Vec<Table>,
    pub funcs: Vec<Func>,
    /// Captured variables that change after their capture.
    pub cells: Vec<Value>,
    pub strs: Vec<string::Str>,
    /// Static values: module-level variables, and globals no program looks up by name.
    pub s: Box<[Value]>,
    pub n: Box<[i64]>,
    pub seed: Seed,
    pub x: Box<Cold>,
    /// Arguments and results of dynamic calls, and the live objects of the active functions (up to `top`).
    pub stack: Box<[Value]>,
    /// Bytes allocated since the last collection, less the threshold of the next: positive asks for one.
    pub debt: isize,
    pub top: usize,
    /// The logical Lua call depth of the function making a dynamic call.
    pub depth: u32,
    /// Cumulative native Rust stack depth across tail calls and nested coroutines (starts at `base_depth`).
    pub stack_depth: u32,
    /// Last: it takes no room in a runtime that does not count.
    pub(crate) fuel: fuel::Tank,
}

/// What a host does with the program's output.
pub type PrintSink = Box<dyn FnMut(&[u8]) + Send>;

/// Optional host missing-read diagnostics installed via `host::Vm::observe_missing_reads`.
pub(crate) struct TableReads {
    pub(crate) tables: Vec<Value>,
    generation: u64,
    observer: crate::host::MissingReadObserver,
    reporting: Cell<bool>,
}

impl TableReads {
    fn report(&self, table: crate::host::TableId, key: &[u8]) {
        self.reporting.set(true);
        (self.observer)(table, key);
        self.reporting.set(false);
    }

    /// Whether the observer is at work, or a panic has ended that.
    fn is_reporting(&self) -> bool {
        self.reporting.get()
    }
}

/// Pending missing-read report captured before calling a function `__index` metamethod.
///
/// The string key itself stays rooted in a dedicated slot on the running thread's value stack
/// for the lifetime of the `__index` call, so `ObservedMiss` needs no separate GC root list or
/// heap byte copy.
pub(crate) struct ObservedMiss {
    id: std::num::NonZeroU64,
    slot: u32,
    table: crate::host::TableId,
    generation: u64,
    key: Value,
}

const NO_MISS_SLOT: u32 = u32::MAX;

/// An active in-flight `__index` missing-read entry stored densely for O(active) GC sweeps.
struct InFlightEntry {
    id: u64,
    slot: u32,
    table: u32,
    thread: u32,
    /// True once the watched table's arena slot was swept while `__index` was in flight.
    swept: bool,
}

/// Constant-time slab for in-flight `__index` missing-read captures.
///
/// Live entries are stored densely in `entries` so GC sweeps visit only active misses, while
/// `slots` maps each handle's stable slot number to its dense index (or next free slot).
pub(crate) struct InFlightMisses {
    entries: Vec<InFlightEntry>,
    slots: Vec<u32>,
    free_head: u32,
    next_id: u64,
    #[cfg(test)]
    sweep_table_visits: usize,
    #[cfg(test)]
    sweep_thread_visits: usize,
}

impl Default for InFlightMisses {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            slots: Vec::new(),
            free_head: NO_MISS_SLOT,
            next_id: 0,
            #[cfg(test)]
            sweep_table_visits: 0,
            #[cfg(test)]
            sweep_thread_visits: 0,
        }
    }
}

impl InFlightMisses {
    fn insert(&mut self, table: u32, thread: u32) -> (u32, std::num::NonZeroU64) {
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = std::num::NonZeroU64::new(self.next_id).expect("non-zero miss id");
        let dense = self.entries.len() as u32;
        let slot = if self.free_head != NO_MISS_SLOT {
            let slot = self.free_head;
            self.free_head = self.slots[slot as usize];
            self.slots[slot as usize] = dense;
            slot
        } else {
            debug_assert!(self.slots.len() < NO_MISS_SLOT as usize);
            let slot = self.slots.len() as u32;
            self.slots.push(dense);
            slot
        };
        self.entries.push(InFlightEntry {
            id: id.get(),
            slot,
            table,
            thread,
            swept: false,
        });
        (slot, id)
    }

    fn remove_dense(&mut self, dense: usize) -> InFlightEntry {
        let removed = self.entries.swap_remove(dense);
        if self.entries.is_empty() {
            self.slots.clear();
            self.free_head = NO_MISS_SLOT;
        } else {
            if let Some(moved) = self.entries.get(dense) {
                self.slots[moved.slot as usize] = dense as u32;
            }
            self.slots[removed.slot as usize] = self.free_head;
            self.free_head = removed.slot;
        }
        removed
    }

    fn remove(&mut self, slot: u32, id: u64) -> Option<bool> {
        let dense = *self.slots.get(slot as usize)? as usize;
        let entry = self.entries.get(dense)?;
        if entry.id != id || entry.slot != slot {
            return None;
        }
        Some(self.remove_dense(dense).swept)
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.slots.clear();
        self.free_head = NO_MISS_SLOT;
    }

    pub(super) fn mark_swept_tables(&mut self, tables: &[Table], epoch: u8) {
        if self.entries.is_empty() {
            return;
        }
        #[cfg(test)]
        {
            self.sweep_table_visits += self.entries.len();
        }
        for entry in &mut self.entries {
            if !entry.swept {
                entry.swept = tables
                    .get(entry.table as usize)
                    .is_none_or(|t| t.mark != epoch);
            }
        }
    }

    pub(super) fn prune_dead_threads(&mut self, threads: &[async_rt::Thread], epoch: u8) {
        if self.entries.is_empty() {
            return;
        }
        #[cfg(test)]
        {
            self.sweep_thread_visits += self.entries.len();
        }
        let mut i = 0;
        while i < self.entries.len() {
            let idx = self.entries[i].thread as usize;
            let alive = idx == 0
                || threads
                    .get(idx)
                    .is_some_and(|t| t.mark == epoch && t.status != async_rt::Status::Dead);
            if alive {
                i += 1;
            } else {
                self.remove_dense(i);
            }
        }
    }

    pub(super) fn shrink(&mut self) {
        if self.entries.is_empty() {
            self.slots.clear();
            self.free_head = NO_MISS_SLOT;
            if self.entries.capacity() > 64 {
                self.entries.shrink_to_fit();
            }
            if self.slots.capacity() > 64 {
                self.slots.shrink_to_fit();
            }
            return;
        }
        if self.entries.capacity() > self.entries.len().saturating_mul(4).max(64) {
            self.entries.shrink_to_fit();
        }
        let needed = self
            .entries
            .iter()
            .map(|e| e.slot as usize)
            .max()
            .map_or(0, |m| m + 1);
        if self.slots.len() > needed.saturating_mul(4).max(64) {
            self.slots.truncate(needed);
            self.slots.fill(NO_MISS_SLOT);
            for (dense, entry) in self.entries.iter().enumerate() {
                self.slots[entry.slot as usize] = dense as u32;
            }
            self.free_head = NO_MISS_SLOT;
            for s in (0..needed).rev() {
                if self.slots[s] == NO_MISS_SLOT {
                    self.slots[s] = self.free_head;
                    self.free_head = s as u32;
                }
            }
            self.slots.shrink_to_fit();
        } else if self.slots.capacity() > self.slots.len().saturating_mul(4).max(64) {
            self.slots.shrink_to_fit();
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(super) fn any_swept(&self) -> bool {
        self.entries.iter().any(|e| e.swept)
    }

    #[cfg(test)]
    pub(super) fn any_live(&self) -> bool {
        self.entries.iter().any(|e| !e.swept)
    }

    #[cfg(test)]
    pub(super) fn sweep_visits(&self) -> (usize, usize) {
        (self.sweep_table_visits, self.sweep_thread_visits)
    }
}

pub struct Cold {
    pub program: &'static Program,
    free: Free,
    interner: string::Interner,
    /// The raised value while an error propagates.
    pub err: Value,
    pending: error::Pending,
    thrown: error::Kind,
    /// It was calls nested too deep: there is no room to call a message handler written in Lua either.
    deep: bool,
    /// Logical call depth (`depth`) at the point where the active error was originally raised
    /// (`u32::MAX` when unset), so `xpcall` handlers run at the error-raise depth matching the interpreter.
    err_depth: u32,
    /// Where the calls of a host's function were that the active error came through: they are over, but the host is told.
    route: Vec<String>,
    pub string_meta: Value,
    /// The function that calls one which asks for its caller.
    pub caller: Value,
    /// Values the library keeps.
    pub roots: Vec<Value>,
    pub users: Vec<User>,
    /// Opaque bytes held by live/unswept host and `string.buffer` userdata, counted toward
    /// `Limits::memory` but never scanned by the collector.
    pub(crate) opaque_userdata_bytes: isize,
    serial: u64,
    pub threads: Vec<async_rt::Thread>,
    pub spare: table::Spare,
    /// The running coroutine; 0 is the main program.
    pub current: u32,
    /// How many coroutines are resuming one another.
    pub(crate) nesting: u32,
    /// Starting logical call depth for newly started coroutines (0 under default `call_depth`).
    pub(crate) base_depth: u32,
    /// Packed `(resume_lua_base, resume_stack_base)` at the entry of the active coroutine resume.
    pub(crate) resume_base: u64,
    /// Current native-reentry / coroutine-resume nesting depth (checked against `MAX_C_DEPTH`).
    pub(crate) c_depth: u32,
    /// The values a yield or a resume passes, on the coroutine's stack.
    transfer: Args,
    /// Where coroutines find the state, the cell it names while no coroutine runs, and others.
    place: Option<async_rt::Cx>,
    home: Option<share::Shared<share::Lent<Vm>>>,
    cells: Vec<share::Shared<share::Lent<Vm>>>,
    /// Stacks of coroutines that ended, for the next ones.
    stacks: Vec<Box<[Value]>>,
    pub random: luagee_core::Random,
    /// How `^`, `math.sin` and their kin are evaluated.
    pub math: MathMode,
    /// What the program may take. Its patterns only known at run time go by it, and what it loads.
    pub(crate) limits: Limits,
    /// Fixed-size cache of inline-bounded analyzed runtime patterns (cleared on string sweep).
    pub(super) pattern_cache: [Option<(
        Value,
        bool,
        std::sync::Arc<luagee_core::pattern::AnalyzedPattern>,
    )>; 8],
    /// The program is a process of its own: what it prints goes to the standard output, from here.
    is_process: bool,
    pub out: Vec<u8>,
    /// Who gets the output, if a host asked for it.
    pub(crate) sink: Option<PrintSink>,
    /// Optional missing-read observer and its watched tables (outside script resource accounting).
    pub(crate) table_reads: Option<Box<TableReads>>,
    table_reads_gen: u64,
    /// In-flight `__index` missing-read captures.
    pub(crate) in_flight_misses: InFlightMisses,
    /// Room for a string being built.
    scratch: Vec<u8>,
    pub args: Vec<Vec<u8>>,
    /// Constants and reserved objects: never freed.
    constants: usize,
    tables: usize,
    funcs: usize,
    cell_marks: Vec<u8>,
    epoch: u8,
    /// How many collections ran, so coroutine code counted before the last one is not subtracted again.
    round: u64,
    /// What `debt` is counted from: together they are the bytes in use.
    base: isize,
    /// Dead userdata whose finalizers are still to run.
    condemned: std::collections::VecDeque<Value>,
    /// The host's functions, and what it keeps alive.
    pub(crate) hosted: crate::host::Hosted,
    pub(crate) texts: crate::host::Texts,
    pub(crate) pins: Vec<Value>,
    /// How many of the host's functions are running: nothing they hold may be collected.
    pub(crate) hosting: u32,
    /// Set if a host callback unwinds out of a running coroutine, leaving coroutine stacks unswapped.
    pub(crate) retired: bool,
    /// Whether a collection is under way, in the middle of which the host's values are dropped.
    collecting: bool,
    /// How many finalizers are under way, one inside the other.
    finalizing: u32,
    pub(crate) loads: dynamic::Loads,
    trace: trace::Trace,
    /// By coroutine: the calls of each; while one is active, those of the one that resumed it.
    traces: Vec<trace::Trace>,
    /// Collects at every chance.
    pub(crate) stress: bool,
    account: memory::Account,
    /// What is true of the program's places, once strangers stored something; whether some of it is true no more.
    watch: Option<Box<facts::Watch>>,
    /// Some code ran, be it the program's or loaded.
    pub(crate) began: bool,
    /// Per-table exact insertion order for open-mode slotted tables whose order diverged from a canonical prefix.
    orders: facts::Orders,
    /// Reusable ephemeron waitlist kept across collections and released by `give_back`.
    waitlist: gc::EphemeronWaitlist,
    broken: bool,
    observers: gc::Observers,
    /// Whether the program did something as it never does by itself, so that nothing is certain about when.
    unordered: bool,
    /// How often functions became unsound, counted from [`facts::UNMARKED`]; and for tests, that compiled code is left
    /// at every so many places.
    marks: u32,
    leave_every: u32,
    pub(crate) stack_floor: usize,
    /// Bytes of native stack reserved per unit of `d`'s upper half (`0` when disabled or direct-floor mode).
    pub(crate) stack_unit: usize,
    /// Optional host-supplied thread stack size in bytes (from `host::Lua::set_stack_bytes`).
    pub(crate) host_stack_bytes: Option<usize>,
    /// Where the stack pointer was when the host named its stack size, and on which thread.
    host_stack_top: Option<(usize, StackThread)>,
    /// OS thread whose stack `stack_floor` belongs to (`None` when disabled).
    stack_thread: Option<StackThread>,
    until_left: u32,
    pub(crate) explaining: explain::Explaining,
    /// The class of the tables that the library makes in the call under way, when its caller knows one; or that the
    /// function it makes is the program's own.
    pub maker: u32,
    /// Whether compiled code that asked for what the runtime does right now knows what that stores and whom it calls:
    /// then nobody has to look.
    trust: call::Trust,
    /// The class the evaluator says the next call of the library makes a table of.
    told: u32,
    /// What it says of that call if values pass into or out of a coroutine there.
    said: call::Said,
    /// The number, plus one, of a function that runs once, if the call about to be made is the one there is of it.
    vouched: u32,
    /// Where the results are of a function the evaluator ran to its end.
    given: Args,
}

pub(crate) const fn empty_program(counts: bool) -> Program {
    Program {
        open: |_| (),
        main: call::unset,
        main_index: 0,
        chunks: &[],
        traced: false,
        all_traced: false,
        counts,
        texts: Texts {
            bytes: b"",
            ends: &[0],
        },
        strings: 0,
        protos: &[],
        layouts: &[],
        orders: &[],
        order_caps: &[],
        global_layout: 0,
        first_global: 0,
        gives_globals: false,
        changes_strings: false,
        string_gives: &[],
        loading: None,
        files: &[],
        modules: &[],
        statics: 0,
        ints: 0,
        tables: 0,
        pinned_tables: 0,
        funcs: 0,
        pinned_funcs: 0,
        once: &[],
        limits: Limits::DEFAULT,
    }
}

/// What the cell of a coroutine that is not running holds.
static HOLLOW: Program = empty_program(false);

/// Minimal fuel-counting program used by the ahead-of-time compiler to fold pure `string.*` calls with bounded fuel
/// and memory.
#[doc(hidden)]
pub static EVAL_PROGRAM: Program = empty_program(true);

impl Vm {
    /// A program's state before its first instruction, with the library open.
    pub fn new(program: &'static Program, seed: u64) -> Vm {
        let mut vm = Vm::hollow();
        vm.seed = Seed(seed);
        vm.x.orders = facts::Orders::new(seed);
        vm.x.program = program;
        vm.x.users.push(User::default());
        vm.x.threads.push(async_rt::Thread::main());
        vm.strs
            .reserve_exact(NAMES.len() + program.strings as usize + 64);
        for text in NAMES
            .into_iter()
            .chain((1..=program.strings).map(|i| program.texts.get(i)))
        {
            let value = vm.constant(text);
            debug_assert_eq!(value.at() + 1, vm.strs.len(), "a constant is listed once");
        }
        vm.x.constants = vm.strs.len();
        vm.x.tables = lib::TABLES + program.tables;
        vm.x.funcs = 1 + lib::FUNCTIONS + program.funcs;
        vm.tables.reserve_exact(vm.x.tables + 16);
        vm.tables.resize_with(vm.x.tables, || Table::new(0));
        // Table 0 stands for a table that is not there: whatever slot is read, it is nil.
        let slots = program
            .layouts
            .iter()
            .map(|layout| layout.len())
            .max()
            .unwrap_or(0);
        vm.tables[0].more = vec![NIL; slots.saturating_sub(SLOTS)].into();
        vm.funcs.reserve_exact(vm.x.funcs + 16);
        vm.funcs
            .resize_with(vm.x.funcs, || Func::new(call::unset, spill, 0));
        for &(index, entry, quick, proto) in program.once {
            vm.funcs[index as usize] = Func::new(entry, quick, proto);
        }
        vm.cells.push(NIL);
        vm.stack = vec![NIL; 1024].into();
        vm.s = vec![NIL; program.statics].into();
        vm.n = vec![0; program.ints].into();
        let opened = lib::open(&mut vm).and_then(|()| match program.loading {
            Some(loading) => (loading.open)(&mut vm),
            None => Ok(()),
        });
        assert!(opened.is_ok(), "nothing limits a new state");
        (program.open)(&mut vm);
        vm.tables[GLOBALS.at()].layout = program.global_layout;
        if let Some(loading) = program.loading {
            let library = vm.tables.iter_mut().zip(loading.watched.library);
            library.for_each(|(table, number)| table.layout = *number);
            if loading.watched.minding {
                vm.x.observers = gc::Observers::None;
            }
            if vm.tables[GLOBALS.at()].has_slots() {
                vm.init_globals_order();
            }
        }
        vm.x.account.aside += vm.measure() - vm.held();
        vm
    }

    /// What the program may take from here on, and how it computes.
    pub fn set_limits(&mut self, limits: &Limits) {
        self.x.math = limits.math_mode;
        self.x.limits = *limits;
        self.limit_memory(limits);
    }

    /// A state with nothing in it, to stand where the real one was taken from.
    fn hollow() -> Vm {
        let cold = Cold {
            program: &HOLLOW,
            free: Free::default(),
            interner: string::Interner::default(),
            err: NIL,
            pending: error::Pending::None,
            thrown: error::Kind::Overflow,
            deep: false,
            err_depth: u32::MAX,
            route: Vec::new(),
            string_meta: NIL,
            caller: NIL,
            roots: Vec::new(),
            users: Vec::new(),
            opaque_userdata_bytes: 0,
            serial: 0,
            threads: Vec::new(),
            spare: table::Spare::default(),
            current: 0,
            nesting: 0,
            base_depth: 0,
            resume_base: 0,
            c_depth: 0,
            transfer: Args { base: 0, n: 0 },
            place: None,
            home: None,
            cells: Vec::new(),
            stacks: Vec::new(),
            random: luagee_core::Random::new(0),
            math: MathMode::Deterministic,
            limits: Limits::DEFAULT,
            pattern_cache: [const { None }; 8],
            is_process: false,
            out: Vec::new(),
            sink: None,
            table_reads: None,
            table_reads_gen: 0,
            in_flight_misses: InFlightMisses::default(),
            scratch: Vec::new(),
            args: Vec::new(),
            constants: 0,
            tables: 0,
            funcs: 0,
            cell_marks: Vec::new(),
            epoch: 1,
            round: 1,
            base: gc::FLOOR,
            condemned: std::collections::VecDeque::new(),
            hosted: crate::host::Hosted::default(),
            texts: crate::host::Texts::default(),
            pins: Vec::new(),
            hosting: 0,
            retired: false,
            collecting: false,
            finalizing: 0,
            loads: dynamic::Loads::default(),
            trace: trace::Trace::default(),
            traces: Vec::new(),
            stress: false,
            account: memory::Account::default(),
            watch: None,
            began: false,
            orders: facts::Orders::default(),
            waitlist: gc::EphemeronWaitlist::default(),
            broken: false,
            observers: gc::Observers::Expected,
            unordered: false,
            marks: facts::UNMARKED,
            leave_every: 0,
            stack_floor: 0,
            stack_unit: 0,
            host_stack_bytes: None,
            host_stack_top: None,
            stack_thread: None,
            until_left: 0,
            explaining: explain::Explaining::Off,
            maker: 0,
            trust: call::Trust::None,
            told: 0,
            said: call::Said::Nothing,
            vouched: 0,
            given: Args { base: 0, n: 0 },
        };
        Vm {
            tables: Vec::new(),
            funcs: Vec::new(),
            cells: Vec::new(),
            strs: Vec::new(),
            stack: Box::default(),
            top: 0,
            debt: -gc::FLOOR,
            fuel: fuel::Tank::new(),
            s: Box::default(),
            n: Box::default(),
            seed: Seed(0),
            depth: 0,
            stack_depth: 0,
            x: Box::new(cold),
        }
    }

    /// Checks that one more native/builtin call fits inside [`MAX_C_DEPTH`], raising `"C stack overflow"` past it.
    #[inline(always)]
    pub fn check_c_depth(&mut self) -> R<()> {
        if self.x.c_depth >= MAX_C_DEPTH {
            return Err(self.error("C stack overflow"));
        }
        Ok(())
    }

    /// Enters one native-reentry level, raising `"C stack overflow"` past [`MAX_C_DEPTH`].
    #[inline(always)]
    pub fn enter_c(&mut self) -> R<()> {
        if self.x.c_depth >= MAX_C_DEPTH {
            return Err(self.error("C stack overflow"));
        }
        self.x.c_depth += 1;
        Ok(())
    }

    /// Leaves one native-reentry level entered with [`Self::enter_c`].
    #[inline(always)]
    pub fn leave_c(&mut self) {
        self.x.c_depth -= 1;
    }

    /// Runs `f` inside one native-reentry level guarded against [`MAX_C_DEPTH`].
    #[inline]
    pub fn with_c<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        self.enter_c()?;
        let res = f(self);
        self.leave_c();
        res
    }

    /// Packs logical call depth (low 32 bits) and cumulative native stack depth (high 32 bits) into one register.
    #[inline(always)]
    pub fn depth_pack(&self) -> u64 {
        u64::from(self.depth) | (u64::from(self.stack_depth) << 32)
    }

    /// Stores packed `(lua_depth, stack_depth)` back to `self` before a dynamic call or runtime helper.
    #[inline(always)]
    pub fn set_depth(&mut self, d: u64) {
        self.depth = d as u32;
        self.stack_depth = (d >> 32) as u32;
    }

    /// Stores packed `(lua_depth, stack_depth)` before a dynamic tail call: reduces logical depth and native frame
    /// cost whenever `called` (after resolving `__call`) eliminates the caller's logical frame, while charging `price`
    /// native units for the retained Rust frame.
    #[inline(always)]
    pub fn set_tail_depth(&mut self, called: Value, d: u64, price: u32) {
        let lua_depth = d as u32;
        let native_depth = (d >> 32) as u32;
        let reduces = self.tail_reduces_depth(called);
        self.depth = if reduces {
            lua_depth.saturating_sub(CALL)
        } else {
            lua_depth
        };
        self.stack_depth = if reduces {
            native_depth.saturating_sub(CALL).saturating_add(price)
        } else {
            native_depth
        };
    }

    /// Whether the current native stack pointer has reached or crossed the active stack floor.
    #[inline(always)]
    pub fn stack_below_floor(&self) -> bool {
        let here = 0u8;
        std::ptr::from_ref(&here).addr() <= self.x.stack_floor
    }

    /// Optional `(floor, check)` guard passed to `luagee_syntax` and `luagee_core::pattern`
    /// so recursive parsing, semantic validation, and pattern matching never cross `stack_floor`.
    #[inline(always)]
    pub(crate) fn stack_floor_guard(&self) -> luagee_core::pattern::StackGuard {
        (self.x.stack_floor != 0).then_some((self.x.stack_floor, sp_below_floor))
    }

    /// Raises the native stack charge in `d`'s upper half when real remaining stack headroom
    /// falls below what the remaining native budget could consume, or overflows immediately when
    /// the stack pointer has reached `stack_floor`.
    #[inline]
    pub fn adjust_stack_depth(&self, d: u64) -> u64 {
        let here = 0u8;
        let sp = std::ptr::from_ref(&here).addr();
        if sp <= self.x.stack_floor {
            return (u64::from(STACK_LIMIT + 1) << 32) | u64::from(d as u32);
        }
        if self.x.stack_unit == 0 {
            return d;
        }
        let left = sp - self.x.stack_floor;
        let remaining = (STACK_LIMIT + 1).saturating_sub((d >> 32) as u32) as usize;
        let needed = remaining.saturating_mul(self.x.stack_unit);
        if left >= needed {
            d
        } else {
            self.raise_stack_depth(d, left)
        }
    }

    /// Recomputes `d`'s native stack charge from the remaining stack headroom `left`.
    #[cold]
    #[inline(never)]
    fn raise_stack_depth(&self, d: u64, left: usize) -> u64 {
        let units = (left / self.x.stack_unit).min(STACK_LIMIT as usize) as u32;
        (u64::from(STACK_LIMIT + 1 - units) << 32) | u64::from(d as u32)
    }

    #[inline(always)]
    pub(crate) fn stack_guard(&self) -> StackGuard {
        StackGuard {
            floor: self.x.stack_floor,
            unit: self.x.stack_unit,
            thread: self.x.stack_thread,
        }
    }

    #[inline(always)]
    fn install_stack_floor(&mut self, floor: usize, unit: usize, thread: Option<StackThread>) {
        if floor == 0 {
            self.x.stack_floor = 0;
            self.x.stack_unit = 0;
            self.x.stack_thread = None;
        } else {
            self.x.stack_floor = floor;
            self.x.stack_unit = unit;
            self.x.stack_thread = thread;
        }
    }

    /// Sets the native stack floor for a thread with `bytes` of stack from here down and
    /// `per_call` bytes reserved per call frame, reserving a 5% guard margin. Disabled (`0`) on
    /// `wasm` targets or when `bytes == 0`. Returns the previous guard for restoration on exit.
    #[inline(never)]
    pub(crate) fn set_stack_floor(&mut self, bytes: usize, per_call: usize) -> StackGuard {
        let prev = self.stack_guard();
        let unit = stack_unit_for(per_call);
        if bytes == 0 || unit == 0 || cfg!(target_family = "wasm") {
            self.install_stack_floor(0, 0, None);
        } else {
            let here = 0u8;
            let room = bytes - bytes / 20;
            let floor = std::ptr::from_ref(&here).addr().saturating_sub(room);
            self.install_stack_floor(floor, unit, Some(this_thread()));
        }
        prev
    }

    /// Keeps an existing native stack floor only when the current thread and stack pointer lie
    /// within its `[floor - margin, top]` range; otherwise installs a fresh floor for the current
    /// thread. Returns the previous guard for restoration on exit.
    #[inline(never)]
    pub(crate) fn ensure_stack_floor(&mut self, bytes: usize, per_call: usize) -> StackGuard {
        let prev = self.stack_guard();
        let unit = stack_unit_for(per_call);
        if bytes > 0 && unit > 0 && !cfg!(target_family = "wasm") {
            let here = 0u8;
            let here = std::ptr::from_ref(&here).addr();
            let margin = bytes / 20;
            let room = bytes - margin;
            let thread = this_thread();
            let same_stack = prev.floor != 0
                && prev.thread == Some(thread)
                && (prev.floor.saturating_sub(margin)..=prev.floor.saturating_add(room))
                    .contains(&here);
            if !same_stack {
                self.install_stack_floor(here.saturating_sub(room), unit, Some(thread));
            }
        }
        prev
    }

    #[inline(never)]
    pub(crate) fn note_stack_top(&mut self) {
        let here = 0u8;
        self.x.host_stack_top = Some((std::ptr::from_ref(&here).addr(), this_thread()));
    }

    pub(crate) fn clear_stack_top(&mut self) {
        self.x.host_stack_top = None;
    }

    /// The highest address the budget may be counted from: never the frame of a call made deep in the stack.
    fn stack_top(&self, here: usize) -> usize {
        match self.x.host_stack_top {
            Some((top, thread)) if thread == this_thread() && top > here => top,
            _ => here,
        }
    }

    /// Installs a top-level host stack guard from `host_stack_bytes` when configured, or from
    /// `host::stack_size(limits)` otherwise. Returns the previous guard for restoration on exit.
    #[inline(never)]
    pub(crate) fn set_host_stack_floor(&mut self, limits: &Limits) -> StackGuard {
        let default_bytes = crate::host::stack_size(limits);
        let Some(bytes) = self.x.host_stack_bytes else {
            return self.set_stack_floor(default_bytes, crate::host::CALL_STACK);
        };
        let prev = self.stack_guard();
        if cfg!(target_family = "wasm") {
            self.install_stack_floor(0, 0, None);
        } else {
            let (room, _margin, unit) = host_stack_params(bytes, default_bytes);
            let here = 0u8;
            let top = self.stack_top(std::ptr::from_ref(&here).addr());
            self.install_stack_floor(top.saturating_sub(room).max(1), unit, Some(this_thread()));
        }
        prev
    }

    /// Keeps an active in-range stack floor on the current thread, or installs a fresh one from
    /// `host_stack_bytes` / `host::stack_size(&self.x.limits)`. Returns the previous guard.
    #[inline(never)]
    pub(crate) fn ensure_host_stack_floor(&mut self) -> StackGuard {
        let default_bytes = crate::host::stack_size(&self.x.limits);
        let Some(bytes) = self.x.host_stack_bytes else {
            return self.ensure_stack_floor(default_bytes, crate::host::CALL_STACK);
        };
        let prev = self.stack_guard();
        if !cfg!(target_family = "wasm") {
            let (room, margin, unit) = host_stack_params(bytes, default_bytes);
            let here = 0u8;
            let here = std::ptr::from_ref(&here).addr();
            let thread = this_thread();
            let same_stack = prev.floor != 0
                && prev.thread == Some(thread)
                && (prev.floor.saturating_sub(margin)..=prev.floor.saturating_add(room))
                    .contains(&here);
            if !same_stack {
                let top = self.stack_top(here);
                self.install_stack_floor(top.saturating_sub(room).max(1), unit, Some(thread));
            }
        }
        prev
    }

    /// Restores a previously saved native stack guard.
    #[inline(always)]
    pub(crate) fn restore_stack_floor(&mut self, prev: StackGuard) {
        self.x.stack_floor = prev.floor;
        self.x.stack_unit = prev.unit;
        self.x.stack_thread = prev.thread;
    }

    /// Records the innermost logical call depth where a Lua runtime error was raised (for `xpcall` handlers).
    #[cold]
    #[inline(always)]
    pub fn note_err_depth(&mut self, d: u64) {
        if self.x.err_depth == u32::MAX
            && !matches!(self.x.thrown, error::Kind::Left | error::Kind::Limit(_))
        {
            self.x.err_depth = d as u32;
        }
    }

    /// Records `d` as the error-raise logical depth and returns `e` unchanged (cold error-path helper).
    #[cold]
    #[inline(always)]
    pub fn err_at_depth(&mut self, e: Thrown, d: u64) -> Thrown {
        self.note_err_depth(d);
        e
    }

    /// Clears recorded error-raise depth and overflow-deep state when an error leaves a host callback,
    /// matching the interpreter's frame truncation at `call_callback` so outer `xpcall` handlers run
    /// at the enclosing Lua caller's depth.
    #[cold]
    #[inline(always)]
    pub(crate) fn clear_err_depth(&mut self) {
        self.x.err_depth = u32::MAX;
        self.x.deep = false;
    }

    /// Packed `(lua_offset, stack_offset)` of `d` above the current coroutine resume base.
    #[inline(always)]
    pub fn resume_offset(&self, d: u64) -> u64 {
        let lua_off = (d as u32).saturating_sub(self.x.resume_base as u32);
        let stack_off = ((d >> 32) as u32).saturating_sub((self.x.resume_base >> 32) as u32);
        u64::from(lua_off) | (u64::from(stack_off) << 32)
    }

    /// Recomputes packed `(lua_depth, stack_depth)` from `offset` relative to the active coroutine resume base.
    #[inline(always)]
    pub fn sync_resumed_depth(&self, offset: u64) -> u64 {
        let lua = (self.x.resume_base as u32).saturating_add(offset as u32);
        let stack = ((self.x.resume_base >> 32) as u32).saturating_add((offset >> 32) as u32);
        u64::from(lua) | (u64::from(stack) << 32)
    }

    #[inline(always)]
    pub fn t(&self, t: Value) -> &Table {
        let table = &self.tables[t.at()];
        debug_assert!(
            table.mark != gc::FREE,
            "a table used after it was collected"
        );
        table
    }

    #[inline(always)]
    pub fn tm(&mut self, t: Value) -> &mut Table {
        let table = &mut self.tables[t.at()];
        debug_assert!(
            table.mark != gc::FREE,
            "a table used after it was collected"
        );
        table
    }

    /// An empty table.
    #[inline(always)]
    pub fn new_table(&mut self, layout: u32) -> Value {
        self.allocated(TABLE_SIZE);
        let index = self.x.free.tables.next;
        let Some(t) = self.tables.get_mut(index as usize).filter(|_| index != 0) else {
            let table = Table::new(layout);
            memory::push(
                &mut self.tables,
                table,
                TABLE_SIZE,
                &mut self.x,
                &mut self.debt,
            );
            return Value::table(self.tables.len() as u32 - 1);
        };
        self.x.free.tables.next = std::mem::take(&mut t.meta);
        t.mark = 0;
        t.layout = layout;
        t.slots = [NIL; SLOTS];
        Value::table(index)
    }

    /// An empty table with room for `array` items and `keys` other keys.
    pub fn table_with(&mut self, array: usize, keys: usize) -> R<Value> {
        let items = array.saturating_mul(size_of::<Value>());
        let hash_cap = if keys == 0 {
            0
        } else {
            keys.checked_next_power_of_two()
                .map_or(usize::MAX, |cap| cap.max(4))
        };
        let entries = hash_cap.saturating_mul(size_of::<table::Entry>());
        self.admit(items.saturating_add(entries))?;
        let t = self.new_table(0);
        let table = &mut self.tables[t.at()];
        if table.arr.capacity() < array {
            table.arr = Vec::with_capacity(array);
        }
        table.hash = self.x.spare.hash(keys);
        let storage = table.storage();
        self.allocated(storage);
        Ok(t)
    }

    /// The same for a table that the library makes for its caller.
    pub fn table_made(&mut self, array: usize, keys: usize) -> R<Value> {
        let t = self.table_with(array, keys)?;
        self.tables[t.at()].layout = self.x.maker;
        Ok(t)
    }

    /// Runs a function of the library that makes such tables: no later one is of the same class unless told so.
    pub fn making<T>(&mut self, make: impl FnOnce(&mut Vm) -> R<T>) -> R<T> {
        let made = make(self);
        self.x.maker = 0;
        made
    }

    /// A table holding `items` at 1..n.
    #[inline]
    pub fn table_of(&mut self, items: &[Value]) -> Value {
        let t = self.new_table(0);
        self.allocated(size_of_val(items) as isize);
        let arr = &mut self.tm(t).arr;
        if arr.capacity() < items.len() {
            *arr = Vec::with_capacity(items.len());
        }
        arr.extend_from_slice(items);
        t
    }

    /// The same for a table of a class that has a number.
    #[inline]
    pub fn table_in(&mut self, number: u32, items: &[Value]) -> Value {
        let t = self.table_of(items);
        self.tables[t.at()].layout = number;
        t
    }

    #[inline]
    pub fn new_func(&mut self, f: Func) -> Value {
        self.allocated(FUNC_SIZE + memory::bytes_of(&f.more));
        let index = self.x.free.funcs.next;
        if index == 0 {
            memory::push(&mut self.funcs, f, FUNC_SIZE, &mut self.x, &mut self.debt);
            return Value::func(self.funcs.len() as u32 - 1);
        }
        self.x.free.funcs.next = self.funcs[index as usize].proto;
        self.funcs[index as usize] = f;
        Value::func(index)
    }

    #[inline]
    pub fn new_cell(&mut self, value: Value) -> Value {
        self.allocated(CELL_SIZE);
        let index = self.x.free.cells.next;
        if index == 0 {
            memory::push(
                &mut self.cells,
                value,
                CELL_SIZE,
                &mut self.x,
                &mut self.debt,
            );
            return Value::cell(self.cells.len() as u32 - 1);
        }
        self.x.free.cells.next = self.cells[index as usize].0 as u32;
        self.x.cell_marks[index as usize] = 0;
        self.cells[index as usize] = value;
        Value::cell(index)
    }

    /// A userdata that holds so many bytes besides.
    pub fn new_user(&mut self, meta: u32, data: UserData, held: usize) -> R<Value> {
        self.admit(held)?;
        let held = held as isize;
        self.allocated(USER_SIZE + held);
        self.x.serial += 1;
        let user = User {
            meta,
            data,
            held,
            serial: self.x.serial,
            finalize: true,
            mark: 0,
        };
        self.x.opaque_userdata_bytes += user.opaque_bytes();
        let index = self.x.free.users.next;
        if index == 0 {
            let mut users = std::mem::take(&mut self.x.users);
            memory::push(&mut users, user, USER_SIZE, &mut self.x, &mut self.debt);
            self.x.users = users;
            return Ok(Value::user(self.x.users.len() as u32 - 1));
        }
        self.x.free.users.next = self.x.users[index as usize].meta;
        self.x.users[index as usize] = user;
        Ok(Value::user(index))
    }

    /// Opens `n` slots of the shadow stack for the objects a function holds across calls that may collect.
    #[inline(always)]
    pub fn enter(&mut self, n: usize) -> R<usize> {
        let base = self.top;
        self.top = base + n;
        if self.top + MARGIN > self.stack.len() {
            self.grow_stack(0)?;
        }
        self.stack[base..base + n].fill(NIL);
        Ok(base)
    }

    /// Runs code of the runtime that calls back, with what only that code holds on the stack: from the place it is
    /// given on. A value it goes on with later belongs there before anything is called.
    #[inline(always)]
    pub fn holding<T>(
        &mut self,
        values: &[Value],
        work: impl FnOnce(&mut Vm, usize) -> R<T>,
    ) -> R<T> {
        self.reserve(values.len())?;
        let base = self.top;
        self.top = base + values.len();
        self.stack[base..self.top].copy_from_slice(values);
        let outcome = work(self, base);
        self.top = base;
        outcome
    }

    /// Makes room for `n` values above `top`.
    #[inline(always)]
    pub fn reserve(&mut self, n: usize) -> R<()> {
        if self.top + n + MARGIN > self.stack.len() {
            return self.grow_stack(n);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn grow_stack(&mut self, n: usize) -> R<()> {
        self.stretch(self.top + n)
    }

    /// Makes the stack reach over `end`.
    #[cold]
    #[inline(never)]
    pub fn stretch(&mut self, end: usize) -> R<()> {
        let len = longer(&self.stack, end);
        let more = (len - self.stack.len()) * size_of::<Value>();
        self.admit(more)?;
        stretch(&mut self.stack, len);
        self.stack_grew(more as isize);
        Ok(())
    }

    /// A coroutine may be garbage, and its stack with it; the program's own never is.
    fn stack_grew(&mut self, bytes: isize) {
        if self.x.current == 0 {
            self.count_aside(bytes);
        } else {
            self.debt += bytes;
        }
    }

    /// Whether table arena slot `idx` is currently on the collector's free list.
    #[inline]
    pub(crate) fn is_table_free(&self, idx: usize) -> bool {
        self.tables[idx].mark == gc::FREE
    }

    /// Installs or clears the missing-read observer without touching script tables or fuel.
    pub(crate) fn set_table_reads(
        &mut self,
        tables: &[crate::host::TableId],
        observer: Option<crate::host::MissingReadObserver>,
    ) {
        let next = self.x.table_reads_gen.wrapping_add(1);
        self.x.table_reads_gen = if next == 0 { 1 } else { next };
        self.x.table_reads = observer.map(|observer| {
            Box::new(TableReads {
                tables: tables.iter().map(|t| t.0).collect(),
                generation: self.x.table_reads_gen,
                observer,
                reporting: Cell::new(false),
            })
        });
    }

    /// Returns `(table_index, observer_generation)` if `table` is currently watched for missing reads.
    #[inline]
    pub(crate) fn missing_namespace(&self, table: Value) -> (u32, u64) {
        let Some(reads) = &self.x.table_reads else {
            return (0, 0);
        };
        if reads.tables.contains(&table) {
            (table.at() as u32, reads.generation)
        } else {
            (0, 0)
        }
    }

    /// Captures a pending missing-read report before invoking a function `__index` metamethod.
    #[inline]
    pub(crate) fn capture_observed_miss(
        &mut self,
        watched: (u32, u64),
        key: Value,
    ) -> Option<ObservedMiss> {
        if watched.1 == 0 || !key.is_str() {
            return None;
        }
        let (slot, id) = self.x.in_flight_misses.insert(watched.0, self.x.current);
        Some(ObservedMiss {
            id,
            slot,
            table: crate::host::TableId(Value::table(watched.0)),
            generation: watched.1,
            key,
        })
    }

    /// Drops an in-flight observed-miss entry without notifying the observer (used on host-panic unwind).
    #[cold]
    #[inline(never)]
    pub(crate) fn drop_observed_miss(&mut self, miss: ObservedMiss) {
        let _ = self.x.in_flight_misses.remove(miss.slot, miss.id.get());
    }

    /// Completes a previously captured missing-read report after its function `__index` returns or
    /// raises. Removes the in-flight tracking entry in O(1); when `report` is true, notifies the
    /// currently active observer if it still matches (including when replaced during `__index` on
    /// the same live table, while rejecting tables whose slot was collected and recycled).
    #[cold]
    #[inline(never)]
    pub(crate) fn finish_observed_miss(&mut self, miss: ObservedMiss, report: bool) {
        let was_swept = self
            .x
            .in_flight_misses
            .remove(miss.slot, miss.id.get())
            .unwrap_or(false);
        if !report {
            return;
        }
        let Some(reads) = &self.x.table_reads else {
            return;
        };
        let should_fire = if reads.generation == miss.generation {
            true
        } else {
            !was_swept && reads.tables.contains(&miss.table.0)
        };
        if should_fire {
            let mut scratch = [0; 8];
            let bytes = self.bytes(miss.key, &mut scratch);
            reads.report(miss.table, bytes);
        }
    }

    /// Fires a missing-read notification for an already-matched `(table_index, generation)` and `key`.
    #[cold]
    #[inline(never)]
    pub(crate) fn observe_miss_direct(&self, watched: (u32, u64), key: Value) {
        if watched.1 == 0 || !key.is_str() {
            return;
        }
        if let Some(reads) = &self.x.table_reads
            && reads.generation == watched.1
        {
            let mut scratch = [0; 8];
            let bytes = self.bytes(key, &mut scratch);
            reads.report(crate::host::TableId(Value::table(watched.0)), bytes);
        }
    }

    /// Reports a missing string-key lookup on a single table (`rawget` or metatable-free table read).
    /// Fast path is a single predicted-not-taken null check when no observer is installed.
    #[inline(always)]
    pub fn observe_miss_raw(&self, table: Value, key: Value) {
        if self.x.table_reads.is_some() {
            self.observe_miss_raw_cold(table, key);
        }
    }

    #[cold]
    #[inline(never)]
    fn observe_miss_raw_cold(&self, table: Value, key: Value) {
        if !key.is_str() || !table.is_table() {
            return;
        }
        if let Some(reads) = &self.x.table_reads
            && reads.tables.contains(&table)
        {
            let mut scratch = [0; 8];
            let bytes = self.bytes(key, &mut scratch);
            reads.report(crate::host::TableId(table), bytes);
        }
    }

    /// Reports a missing string-key lookup on a table whose `__index` chain may cross watched tables.
    /// Fast path is a single predicted-not-taken null check when no observer is installed.
    #[inline(always)]
    pub fn observe_miss_walk(&self, table: Value, key: Value) {
        if self.x.table_reads.is_some() {
            self.observe_miss_walk_cold(table, key);
        }
    }

    #[cold]
    #[inline(never)]
    fn observe_miss_walk_cold(&self, mut o: Value, key: Value) {
        if !key.is_str() {
            return;
        }
        let Some(reads) = &self.x.table_reads else {
            return;
        };
        for _ in 0..ops::CHAIN {
            if o.is_table() && reads.tables.contains(&o) {
                let mut scratch = [0; 8];
                let bytes = self.bytes(key, &mut scratch);
                reads.report(crate::host::TableId(o), bytes);
                return;
            }
            let next = self.metamethod(o, Tm::Index);
            if !next.is_table() {
                return;
            }
            o = next;
        }
    }

    /// Lua `rawget(t, key)`, notifying any missing-read observer on a missing string key.
    #[inline]
    pub fn rawget(&self, t: Value, key: Value) -> Value {
        let value = self.get(t, key);
        if value == NIL {
            self.observe_miss_raw(t, key);
        }
        value
    }

    /// The metatable of a value; 0 is none.
    #[inline]
    pub fn meta(&self, v: Value) -> u32 {
        if v.is_table() {
            self.tables[v.at()].meta
        } else if v.is_user() {
            self.x.users[v.at()].meta
        } else if v.is_str() && self.x.string_meta != NIL {
            self.x.string_meta.at() as u32
        } else {
            0
        }
    }

    #[inline]
    pub fn metamethod_of(&self, meta: u32, tm: Tm) -> Value {
        let t = &self.tables[meta as usize];
        let bit = 1u16.checked_shl(tm as u32).unwrap_or(0);
        if t.absent.get() & bit != 0 {
            return NIL;
        }
        let found = self.get_entry(Value::table(meta), tm.name()).0;
        if found == NIL {
            t.absent.set(t.absent.get() | bit);
        }
        found
    }

    #[inline]
    pub fn metamethod(&self, v: Value, tm: Tm) -> Value {
        match self.meta(v) {
            0 => NIL,
            meta => self.metamethod_of(meta, tm),
        }
    }

    pub fn set_meta(&mut self, t: Value, meta: Value) {
        self.tm(t).meta = if meta == NIL { 0 } else { meta.at() as u32 };
    }
}

/// Returns `true` when the current native stack pointer has reached or crossed `floor`.
#[inline(never)]
pub(crate) fn sp_below_floor(floor: usize) -> bool {
    let here = 0u8;
    std::ptr::from_ref(&here).addr() <= floor
}

/// The thread this runs on. Without the feature `send` (or on wasm) a state never leaves its thread,
/// so there is nothing to ask.
#[inline(always)]
fn this_thread() -> StackThread {
    #[cfg(all(feature = "send", not(target_family = "wasm")))]
    return std::thread::current().id();
    #[cfg(not(all(feature = "send", not(target_family = "wasm"))))]
    StackThread
}

#[cfg(all(feature = "send", not(target_family = "wasm")))]
type StackThread = std::thread::ThreadId;

/// The only thread there is for a state without the feature `send` (or on wasm).
#[cfg(not(all(feature = "send", not(target_family = "wasm"))))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct StackThread;

/// Saved native stack floor state for restoration across nested calls and thread hops.
#[derive(Clone, Copy)]
pub(crate) struct StackGuard {
    floor: usize,
    unit: usize,
    thread: Option<StackThread>,
}

/// Minimum native stack headroom reserved when a host supplies a thread stack smaller than
/// `host::stack_size(&limits)`: covers pre-existing host frames on the thread stack, one large
/// compiled Lua frame, and `pcall`/error-formatting unwind space above the OS guard page.
const HOST_STACK_HEADROOM: usize = 2 << 20;

/// Computes `(room, margin, unit)` for a host-supplied thread stack `bytes` against `default_bytes`.
/// When `bytes < default_bytes`, reserves a conservative headroom margin and uses direct stack-floor
/// guarding (`unit = 0`) so normal recursion is not prematurely capped by per-call `CALL_STACK`
/// estimates while every depth-checked frame still triggers `"stack overflow"` before the guard page.
const fn host_stack_params(bytes: usize, default_bytes: usize) -> (usize, usize, usize) {
    if bytes >= default_bytes {
        let margin = default_bytes / 20;
        let room = default_bytes - margin;
        (room, margin, stack_unit_for(crate::host::CALL_STACK))
    } else {
        let eighth = bytes / 8;
        let half = bytes / 2;
        let at_least = if eighth > HOST_STACK_HEADROOM {
            eighth
        } else {
            HOST_STACK_HEADROOM
        };
        let margin = if at_least < half { at_least } else { half };
        (bytes - margin, margin, 0)
    }
}

/// Bytes of native stack charged per unit of `d`'s upper half (7/8 of `per_call / CALL`),
/// staying above small-body frame usage while leaving cushion below the guarded stack room.
const fn stack_unit_for(per_call: usize) -> usize {
    per_call / CALL as usize * 7 / 8
}

/// How long a stack becomes that is to have room up to an end, and a margin above it.
fn longer(stack: &[Value], end: usize) -> usize {
    (end + MARGIN).next_power_of_two().max(stack.len() * 2)
}

fn stretch(stack: &mut Box<[Value]>, len: usize) {
    let mut longer = std::mem::take(stack).into_vec();
    longer.resize(len, NIL);
    *stack = longer.into();
}

impl Func {
    pub fn new(entry: Entry, quick: Quick, proto: u32) -> Func {
        Func {
            entry,
            quick,
            up: [NIL; 3],
            more: Box::default(),
            proto,
            env: GLOBALS.at() as u32,
            mark: 0,
            fresh: false,
            vetted: 0,
            takes_anything: false,
            waits: false,
        }
    }

    /// A closure over captured values.
    #[inline(always)]
    pub fn closure(
        entry: Entry,
        quick: Quick,
        proto: u32,
        up: [Value; 3],
        more: Box<[Value]>,
    ) -> Func {
        Func {
            up,
            more,
            ..Func::new(entry, quick, proto)
        }
    }

    #[inline(always)]
    pub fn upvalue(&self, i: usize) -> Value {
        if i < 3 { self.up[i] } else { self.more[i - 3] }
    }
}
