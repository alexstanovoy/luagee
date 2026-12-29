//! The interpreter: the dispatch loop, calls, metamethods, continuations, errors, coroutines and the collector.
//!
//! Lua calls, metamethods, protected calls, and resumable standard-library callbacks are frames/continuations on
//! the interpreter's own heap, never Rust recursion, so coroutines can yield and resume cleanly across them.
//! Host Rust callbacks, C-API callbacks, and `__gc` finalizers still enforce a bounded native nesting depth and
//! refuse yields across the native boundary.

mod call;
mod cont;
mod coroutine;
mod gc;
mod interp;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_gc;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::Limit;
use crate::Limits;
use crate::heap::{Heap, Phase};
use crate::number;
use crate::proto::Proto;
use crate::value::{
    FuncId, LocalHandle, SLOT_BYTES, SlotKind, SlotVal, StrId, TableId, ThreadId, Value,
};

use cont::{CONT_BYTES, Continuation};
#[cfg(test)]
use gc::TRACE_PIECE;
use gc::{AtomicStage, EphemeronCursor, GC_STEP, MIN_THRESHOLD, SweepArena, WeakClearCursor};

/// Error raised when a coroutine attempts to yield across a non-resumable native/C/finalizer boundary.
pub(crate) const YIELD_BOUNDARY_ERROR: &str = luagee_core::base::ERR_YIELD_BOUNDARY;

/// How deeply native functions may nest Lua calls ("C stack overflow" past it), as Lua 5.1's C calls do.
/// Mixed nesting, parsing and pattern matching are checked on a 1 MiB native stack, and under wasmtime with a
/// 448 KiB engine stack and a 512 KiB module stack (`tests/hostile/deepest_native_nesting_*.lua`). Frame sizes
/// depend on the toolchain and engine instrumentation; embedders must budget their own callback frames too.
pub(crate) const MAX_NATIVE_DEPTH: u32 = 200;
/// How many frames a traceback keeps.
const TRACEBACK_FRAMES: usize = 16;
/// The bytes a frame is counted as.
const FRAME_BYTES: usize = 112;
/// The bytes a coroutine is counted as, beyond its stack.
pub(crate) const THREAD_BYTES: usize = 256;
const _: () = assert!(std::mem::size_of::<Frame>() <= FRAME_BYTES);

/// The fuel an allocation costs beyond its instruction (a string, table or closure: made, counted, collected later).
pub(crate) const ALLOCATION_FUEL: u64 = 4;
/// The values copied for one unit of fuel, where one instruction moves many (calls, returns, `...`, constructors).
pub(crate) const VALUES_PER_FUEL: usize = luagee_core::fuel::VALUES_PER_FUEL;
/// The objects the collector traces or sweeps for one unit of fuel.
pub(crate) const GC_OBJECTS_PER_FUEL: usize = 4;

/// Why a call ended early, inside the interpreter: what host functions return to raise an error.
/// Formatting includes primitive error values and the traceback. Resolve a string value with the originating
/// [`Vm::bytes`] or [`crate::Lua::bytes`] when its message is needed.
///
/// ```compile_fail
/// use luagee::LuaError;
/// fn handle(error: LuaError) {
///     match error {
///         LuaError::Runtime(_) => (),
///         LuaError::Limit(_) => (),
///     }
/// }
/// ```
#[derive(Clone, Debug)]
#[must_use]
#[non_exhaustive]
pub enum LuaError {
    /// A Lua error, catchable by `pcall`. Boxed: every `Result` the interpreter returns carries an error's size, and
    /// the dispatch loop, which native calls back into Lua nest, holds dozens of them; a small error keeps that
    /// nesting cheap on a small native stack (wasm's).
    Runtime(Box<Thrown>),
    /// A limit was crossed: nothing in the script can catch it.
    Limit(Limit),
}

/// A Lua error on its way to the `pcall` that catches it, or to the host.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Thrown {
    /// The error value.
    pub value: Value,
    /// Where the Lua calls stood when it was raised.
    pub traceback: Traceback,
    /// Whether the error position is already in the message (or must not be added).
    pub located: bool,
}

impl LuaError {
    /// A Lua error with this value.
    pub fn runtime(value: Value, traceback: Traceback, located: bool) -> LuaError {
        LuaError::Runtime(Box::new(Thrown {
            value,
            traceback,
            located,
        }))
    }
}

impl std::fmt::Display for LuaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LuaError::Limit(limit) => write!(f, "{limit}"),
            LuaError::Runtime(thrown) => {
                match thrown.value {
                    Value::Nil => f.write_str("nil")?,
                    Value::Boolean(value) => write!(f, "{value}")?,
                    Value::Number(value) => f.write_str(&crate::number::format(value))?,
                    value => write!(f, "Lua runtime error ({} value)", value.type_name())?,
                }
                for (proto, pc) in &thrown.traceback.0 {
                    write!(f, "\n\tin {}", Vm::position(proto, *pc))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for LuaError {}

// The error stays two words, so that a `Result<Value, LuaError>` stays three.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<LuaError>() <= 16);

/// Where the Lua calls running at an error stood, innermost first: kept as functions and instruction indexes, and
/// turned into text only when the error reaches the host (most errors are caught and never shown).
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Traceback(Vec<(Arc<Proto>, usize)>);

impl Traceback {
    /// `chunk:line` per frame, innermost first.
    pub(crate) fn lines(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|(proto, pc)| Vm::position(proto, *pc))
            .collect()
    }
}

/// A native function's arguments: `count` values on the stack from `base`.
#[derive(Clone, Copy, Debug)]
pub struct Args {
    pub(crate) owner: u64,
    pub(crate) serial: u64,
    pub(crate) base: usize,
    pub(crate) count: usize,
}

/// Frame flag: returning from this frame ends the active `execute` boundary (top-level / coroutine / native re-entry).
pub(crate) const FRAME_BOUNDARY: u8 = 1 << 0;
/// Frame flag: a VM continuation waits on `Vm::conts` at the frame depth below this frame.
pub(crate) const FRAME_CONT: u8 = 1 << 1;
/// Frame flag: this frame was entered from a native/protected/stdlib continuation (not directly from Lua code).
pub(crate) const FRAME_NATIVE: u8 = 1 << 2;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    pub(crate) function: LocalHandle,
    pub(crate) pc: usize,
    pub(crate) base: usize,
    /// Where the function sat: its results go there.
    pub(crate) slot: usize,
    /// The results the caller wants, -1 for all.
    pub(crate) want: i32,
    pub(crate) registers: u8,
    /// Packed `FRAME_*` flags; zero for ordinary Lua-to-Lua calls (fast-path return checks `flags == 0`).
    pub(crate) flags: u8,
    /// Number of active non-resumable native C frames on this thread when this Lua frame was entered.
    pub(crate) native_c_depth: u16,
    pub(crate) varargs: (usize, usize),
    /// Set when an instruction of the frame below set this function off as a metamethod handler: its caller is
    /// Lua code, which is where its errors at level 2 point.
    pub(crate) metamethod: Option<&'static str>,
    /// Number of consecutive Lua-called frames ending at this frame (enables O(1) `error(msg, level)` lookup).
    pub(crate) lua_chain: u32,
    /// 1-based bottom-up `getfenv`/`setfenv` level of this frame (enables O(log depth) level resolution).
    pub(crate) env_level: u32,
}

impl Frame {
    #[inline(always)]
    pub(crate) fn is_boundary(self) -> bool {
        self.flags & FRAME_BOUNDARY != 0
    }

    #[inline(always)]
    pub(crate) fn has_cont(self) -> bool {
        self.flags & FRAME_CONT != 0
    }

    #[inline(always)]
    pub(crate) fn is_native_caller(self) -> bool {
        self.flags & FRAME_NATIVE != 0
    }

    /// Whether this frame was called directly from Lua code (so `error(msg, 2)` and tail-call errors walk up).
    #[inline(always)]
    pub(crate) fn has_lua_caller(self) -> bool {
        (!self.is_boundary() || self.metamethod.is_some()) && !self.is_native_caller()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThreadStatus {
    Fresh,
    Suspended,
    Running,
    Normal,
    Dead,
}

/// Public coroutine status reported to host embeddings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThreadStatusKind {
    /// Created and not yet resumed.
    Fresh,
    /// Suspended via `yield`.
    Suspended,
    /// Currently running.
    Running,
    /// Waiting on a nested resumed coroutine.
    Normal,
    /// Finished returning normally.
    Dead,
    /// Terminated with a runtime error or limit exhaustion.
    Error,
}

/// Outcome of a protected call with an optional error handler.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum PcallOutcome {
    /// Completed normally with these results.
    Ok(Vec<Value>),
    /// Raised a Lua runtime error; holds the error value (after any handler).
    Err(Value),
    /// The error handler itself raised an error (`"error in error handling"`).
    HandlerErr(Value),
}

/// Outcome of resuming a coroutine from host code.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ResumeOutcome {
    /// The coroutine yielded these values.
    Yielded(Vec<Value>),
    /// The coroutine finished and returned these values.
    Returned(Vec<Value>),
    /// The coroutine failed with this Lua runtime error value.
    Error(Value),
}

/// Debug activation / function metadata returned to host embeddings.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DebugInfo {
    /// `"Lua"`, `"C"`, or `"main"`.
    pub what: &'static str,
    /// Raw source name (`@file`, `=name`, or `=[C]`).
    pub source: String,
    /// Shortened chunk name (up to 60 bytes).
    pub short_src: String,
    /// Line where function is defined (`0` for main chunk, `-1` for C).
    pub linedefined: i32,
    /// Line of the function's closing `end`, the chunk's end of input, or `-1` for C.
    pub lastlinedefined: i32,
    /// Current executing line (`-1` if unavailable).
    pub currentline: i32,
    /// Number of upvalues.
    pub nups: usize,
    /// Function value if available.
    pub func: Option<Value>,
}

#[derive(Debug)]
pub(crate) struct ThreadState {
    pub(crate) stack: Vec<SlotVal>,
    pub(crate) frames: Vec<Frame>,
    pub(crate) conts: Vec<Continuation>,
    pub(crate) top: usize,
    pub(crate) status: ThreadStatus,
    pub(crate) errored: bool,
    /// Active non-resumable native C frames on this thread (for exact `getfenv`/`setfenv` levels).
    pub(crate) native_c_frames: u16,
    /// Where a suspended coroutine's yield left its values and where the values a resume passes in go.
    pub(crate) pending: Option<Pending>,
    /// The native nesting when this coroutine was last resumed.
    pub(crate) depth: u32,
    /// Extra heap bytes currently held by boxed payloads inside `conts`.
    pub(crate) cont_extra: usize,
    /// The bytes of this coroutine's stack, frames, and continuations already counted against the memory cap
    /// (while it runs, `Vm::stack_charged` holds them).
    pub(crate) charged: usize,
    /// Per-coroutine global environment (`None` on main thread, which uses `Vm::globals`).
    pub(crate) env: Option<LocalHandle>,
}

const _: () = assert!(std::mem::size_of::<ThreadState>() <= THREAD_BYTES);

impl ThreadState {
    /// The counted bytes of a coroutine out of its slot's storage: its stack, frames, and continuations.
    fn bytes(&self) -> usize {
        THREAD_BYTES
            + self.stack.capacity() * SLOT_BYTES
            + self.frames.capacity() * FRAME_BYTES
            + self.conts.capacity() * CONT_BYTES
            + self.cont_extra
    }

    fn new() -> ThreadState {
        ThreadState {
            stack: Vec::new(),
            frames: Vec::new(),
            conts: Vec::new(),
            top: 0,
            status: ThreadStatus::Fresh,
            errored: false,
            native_c_frames: 0,
            pending: None,
            depth: 0,
            cont_extra: 0,
            charged: 0,
            env: None,
        }
    }
}

/// Target resolved by `getfenv`/`setfenv` stack-level or function inspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvTarget {
    /// Level 0: the running thread's environment table.
    Thread,
    /// A Lua function whose environment table may be read or replaced.
    LuaFunc(LocalHandle),
    /// A native/C function (reads the thread's environment; `setfenv` rejects it).
    Native,
}

/// A yield waiting for its resume.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pending {
    /// Where the yielded values start.
    pub(crate) values: usize,
    /// Where the resume's values go, as the yield call's results.
    pub(crate) slot: usize,
    pub(crate) want: i32,
}

/// How the running native was called: what its argument errors name it, and where its errors say it was called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallSite {
    /// No native runs: Lua code runs its instructions.
    None,
    /// By a call instruction of the running Lua function, of the function in this register.
    Call { register: u8 },
    /// By a tail call of the running Lua function. As in LuaJIT, the function that made the call is gone: the native
    /// reports from that function's caller.
    Tail,
    /// As the handler of a metamethod an instruction of the running Lua function set off.
    Meta { event: &'static str },
    /// By another native.
    Native,
}

impl CallSite {
    /// Whether Lua code called the native (so its errors have a position).
    pub(crate) fn is_from_lua(self) -> bool {
        matches!(
            self,
            CallSite::Call { .. } | CallSite::Tail | CallSite::Meta { .. }
        )
    }
}

/// The collector's test modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcStress {
    /// Collect when memory says so.
    Off,
    /// A whole collection at every one of the collector's points.
    Full,
    /// Always an incremental collection under way, a few values traced or slots swept per point: the most interleaving that still lets a collection end.
    Incremental,
}

impl GcStress {
    fn step(self) -> usize {
        if self == GcStress::Incremental {
            8
        } else {
            GC_STEP
        }
    }
}

/// How the loop stopped.
pub(crate) enum Exec {
    Returned,
    Yielded,
}

/// The metamethod names, interned once.
pub(crate) struct Names {
    pub(crate) index: LocalHandle,
    pub(crate) newindex: LocalHandle,
    pub(crate) call: LocalHandle,
    pub(crate) add: LocalHandle,
    pub(crate) sub: LocalHandle,
    pub(crate) mul: LocalHandle,
    pub(crate) div: LocalHandle,
    pub(crate) modulo: LocalHandle,
    pub(crate) pow: LocalHandle,
    pub(crate) unm: LocalHandle,
    pub(crate) concat: LocalHandle,
    pub(crate) len: LocalHandle,
    pub(crate) eq: LocalHandle,
    pub(crate) lt: LocalHandle,
    pub(crate) le: LocalHandle,
    pub(crate) tostring: LocalHandle,
    pub(crate) metatable: LocalHandle,
    pub(crate) mode: LocalHandle,
    pub(crate) name: LocalHandle,
    pub(crate) gc: LocalHandle,
    pub(crate) empty: LocalHandle,
}

impl Names {
    fn new(heap: &mut Heap) -> Result<Self, LuaError> {
        let mut intern = |s: &str| heap.intern(s.as_bytes());
        Ok(Self {
            index: intern("__index")?,
            newindex: intern("__newindex")?,
            call: intern("__call")?,
            add: intern("__add")?,
            sub: intern("__sub")?,
            mul: intern("__mul")?,
            div: intern("__div")?,
            modulo: intern("__mod")?,
            pow: intern("__pow")?,
            unm: intern("__unm")?,
            concat: intern("__concat")?,
            len: intern("__len")?,
            eq: intern("__eq")?,
            lt: intern("__lt")?,
            le: intern("__le")?,
            tostring: intern("__tostring")?,
            metatable: intern("__metatable")?,
            mode: intern("__mode")?,
            name: intern("__name")?,
            gc: intern("__gc")?,
            empty: intern("")?,
        })
    }

    fn retired_shell() -> Self {
        let dummy = LocalHandle::new(crate::value::TAG_STRING, 1, 0);
        Self {
            index: dummy,
            newindex: dummy,
            call: dummy,
            add: dummy,
            sub: dummy,
            mul: dummy,
            div: dummy,
            modulo: dummy,
            pow: dummy,
            unm: dummy,
            concat: dummy,
            len: dummy,
            eq: dummy,
            lt: dummy,
            le: dummy,
            tostring: dummy,
            metatable: dummy,
            mode: dummy,
            name: dummy,
            gc: dummy,
            empty: dummy,
        }
    }

    pub(super) fn all(&self) -> [LocalHandle; 21] {
        [
            self.index,
            self.newindex,
            self.call,
            self.add,
            self.sub,
            self.mul,
            self.div,
            self.modulo,
            self.pow,
            self.unm,
            self.concat,
            self.len,
            self.eq,
            self.lt,
            self.le,
            self.tostring,
            self.metatable,
            self.mode,
            self.name,
            self.gc,
            self.empty,
        ]
    }

    #[inline(always)]
    pub(crate) fn tm_bit(&self, name: LocalHandle) -> Option<u8> {
        use crate::table::*;
        if name == self.index {
            Some(TM_INDEX)
        } else if name == self.newindex {
            Some(TM_NEWINDEX)
        } else if name == self.call {
            Some(TM_CALL)
        } else if name == self.eq {
            Some(TM_EQ)
        } else if name == self.tostring {
            Some(TM_TOSTRING)
        } else if name == self.add {
            Some(TM_ADD)
        } else if name == self.sub {
            Some(TM_SUB)
        } else if name == self.mul {
            Some(TM_MUL)
        } else if name == self.div {
            Some(TM_DIV)
        } else if name == self.modulo {
            Some(TM_MOD)
        } else if name == self.pow {
            Some(TM_POW)
        } else if name == self.unm {
            Some(TM_UNM)
        } else if name == self.concat {
            Some(TM_CONCAT)
        } else if name == self.len {
            Some(TM_LEN)
        } else if name == self.lt {
            Some(TM_LT)
        } else if name == self.le {
            Some(TM_LE)
        } else {
            None
        }
    }
}

/// The host's sink for `print`.
pub type PrintSink = Box<dyn FnMut(&[u8]) + Send>;

pub(crate) const PROTO_CACHE_LEN: usize = 64;
pub(crate) const HOST_CACHE_LEN: usize = 64;

/// Heap-allocated per-VM dispatch cache avoiding `Arc` refcount traffic on hot Lua/host calls
/// without bloating recursive `Vm::run` stack frames.
pub(crate) struct RunCache {
    pub(crate) protos: [Option<Arc<Proto>>; PROTO_CACHE_LEN],
    pub(crate) hosts: [Option<Arc<crate::heap::HostFn>>; HOST_CACHE_LEN],
    pub(crate) epoch: u64,
}

impl RunCache {
    #[cold]
    #[inline(never)]
    pub(crate) fn boxed(epoch: u64) -> Box<Self> {
        Box::new(Self {
            protos: [const { None }; PROTO_CACHE_LEN],
            hosts: [const { None }; HOST_CACHE_LEN],
            epoch,
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn clear(&mut self, epoch: u64) {
        self.protos.fill(None);
        self.hosts.fill(None);
        self.epoch = epoch;
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn store_proto(slot: &mut Option<Arc<Proto>>, proto: &Arc<Proto>) {
        *slot = Some(Arc::clone(proto));
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn store_host(
        slot: &mut Option<Arc<crate::heap::HostFn>>,
        host: &Arc<crate::heap::HostFn>,
    ) {
        *slot = Some(Arc::clone(host));
    }
}

/// The interpreter's state; host functions get it to read their arguments and push their results.
pub struct Vm {
    pub(crate) owner: u64,
    pub(crate) retired: bool,
    pub(crate) heap: Heap,
    pub(crate) stack: Vec<SlotVal>,
    pub(crate) frames: Vec<Frame>,
    pub(crate) conts: Vec<Continuation>,
    /// The end of the values an open call or `...` left.
    pub(crate) top: usize,
    pub(crate) current: LocalHandle,
    pub(crate) main: LocalHandle,
    pub(crate) globals: LocalHandle,
    pub(crate) table_reads: Option<crate::table_reads::TableReads>,
    /// Modules `require` has loaded (`package.loaded`).
    pub(crate) loaded: LocalHandle,
    pub(crate) string_meta: Option<LocalHandle>,
    pub(crate) names: Names,
    /// Values the host keeps across calls.
    pub(crate) pinned: Vec<SlotVal>,
    /// Temporary GC roots held across re-entrant native calls via [`RootGuard`].
    pub(crate) temp_roots: Vec<SlotVal>,
    /// O(1) indexed host root slab with intrusive free list (empty unless host allocates root slots).
    pub(crate) root_slots: crate::root::RootSlots,
    pub(crate) limits: Limits,
    pub(crate) tick_fuel: u64,
    pub(crate) native_depth: u32,
    pub(crate) host_depth: u32,
    /// Active non-resumable native C frames on the running thread (swapped across coroutine switches).
    pub(crate) native_c_frames: u16,
    /// Deepest `native_c_frames` observed while unwinding an uncaught runtime error (preserved for `xpcall` handlers).
    pub(crate) err_native_c_frames: u16,
    /// Cumulative logical Lua call depth of caller threads waiting on active coroutine resumes.
    pub(crate) resumed_depth: usize,
    /// Depth of active `__gc` finalizer invocations (prevents automatic GC steps from preempting a running finalizer).
    pub(crate) finalizer_depth: u32,
    /// Depth of active `Vm::unmetered` scopes (guards finalizer/Lua execution from ever running with `u64::MAX` fuel).
    pub(crate) unmetered_depth: u32,
    /// Fuel state saved when entering the outermost `Vm::unmetered` scope (preserves callback budgets across nested ops).
    pub(crate) unmetered_saved_fuel: (u64, Limit),
    pub(crate) active_serial: u64,
    pub(super) next_serial: u64,
    /// How the running native was called.
    pub(crate) call_site: CallSite,
    pub(crate) yielding: bool,
    pub(crate) gc_threshold: usize,
    pub(crate) gc_epoch: u64,
    pub(crate) gc_requested: bool,
    pub(crate) gc_shrink: bool,
    /// Set during explicit `collect()` or emergency pre-OOM recovery so `gc_end_sweep` aggressively reclaims
    /// empty arena pages and free-list slack.
    gc_reclaim_slack: bool,
    /// Set during explicit `collect()` and host call boundaries so `gc_end_sweep` enforces `live <= cap` strictly.
    gc_strict_cap: bool,
    /// Guards against recursive emergency OOM recovery while a collection is already running.
    gc_in_oom_retry: bool,
    /// Set during `gc_end_marking` when the active cycle cleared at least one weak-table entry,
    /// so a tight-cap follow-up collection can immediately reclaim now-unreachable keys of weak-valued entries.
    gc_cleared_weak: bool,
    /// Prevents repeated emergency pre-OOM collections within `< max(gc_last_live / 16, 4096)` of allocation traffic
    /// when retained memory stays above `cap`.
    gc_oom_recovered: bool,
    /// Live bytes measured at the end of the last completed GC cycle (cap-independent OOM runway floor).
    gc_last_live: usize,
    /// Zero-allocation inline root stack used by `retry_oom_roots` and `OomRootGuard` to protect in-flight
    /// handles across emergency collections (supports safe nesting).
    oom_roots: [SlotVal; 16],
    oom_roots_len: u8,
    /// Temporary zero-allocation swap buffer for rooting arbitrary-length result slices across stack growth.
    pub(crate) oom_root_vec: Vec<SlotVal>,
    /// True only while executing explicit `collectgarbage("collect"|"step")`; automatic GC is zero-fuel.
    pub(crate) gc_charge_fuel: bool,
    /// Test-only switch forcing an emergency collection at OOM-retry allocation sites to catch missing roots.
    #[cfg(test)]
    pub(crate) gc_force_oom_collect: bool,
    /// Test-only stride for `gc_force_oom_collect` (`0` or `1` = every site, `N` = every Nth site).
    #[cfg(test)]
    pub(crate) gc_force_oom_stride: usize,
    #[cfg(test)]
    gc_force_oom_counter: usize,
    /// The arena the sweep is in.
    gc_arena: SweepArena,
    /// The counted bytes the sweep kept so far (live objects plus empty arena storage).
    gc_kept: usize,
    /// The bytes of compiled code the current collection found alive.
    pub(crate) gc_protos: usize,
    /// Current stage inside `gc_end_marking` (atomic mark end, finalizer separation, remark, weak clear).
    gc_atomic_stage: AtomicStage,
    /// Resumable cursor for ephemeron convergence inside `gc_end_marking`.
    gc_ephemeron: Option<EphemeronCursor>,
    /// Resumable cursor for weak-table clearing inside `gc_end_marking`.
    gc_weak_clear: Option<WeakClearCursor>,
    /// Starting index in `heap.finalizers` of the current cycle's unremarked committed batch (excluded from `push_roots`
    /// until `AtomicStage::RemarkFinalizers` grays the complete batch).
    gc_commit_base: Option<usize>,
    /// A test mode that collects far more often than needed, to find a root or a barrier missing.
    pub(crate) gc_stress: GcStress,
    pub(crate) cont_extra: usize,
    pub(super) exec_frame_base: usize,
    pub(super) exec_cont_base: usize,
    pub(crate) stack_charged: usize,
    pub(crate) scripts_loaded: usize,
    pub(crate) modules_loaded: u32,
    /// Fixed-size untraced cache of inline-bounded analyzed patterns keyed by `(pattern_id, anchors)`;
    /// dead entries are cleared at `gc_end_marking` so stale 16-bit handles can never alias a wrapped slot.
    pub(crate) pattern_cache: [Option<(
        LocalHandle,
        bool,
        Arc<luagee_core::pattern::AnalyzedPattern>,
    )>; 16],
    pub(crate) random: luagee_core::Random,
    pub(crate) print: Option<PrintSink>,
    pub(crate) loader: Option<Box<dyn crate::Loader>>,
    pub(crate) run_cache: Option<Box<RunCache>>,
    /// Compiled prototypes split out of `Heap` so `run_hot_loop` can index `Proto`s by stable
    /// `pool_id` with disjoint borrows across `Heap`/`stack`/`frames` at any `native_depth`.
    pub(crate) proto_pool: Vec<Option<Arc<Proto>>>,
    /// `gc_epoch` when each `proto_pool` slot was registered (guards newly compiled protos from
    /// eviction at the end of an in-flight collection).
    pub(crate) proto_epochs: Vec<u64>,
    pub(crate) proto_free: Vec<u32>,
    /// Untraced cached handles of the builtin `next` and `ipairs_aux` functions; cleared at
    /// `gc_end_marking` if collected so stale 16-bit handles can never alias a wrapped slot.
    pub(crate) next_fn: Option<LocalHandle>,
    pub(crate) ipairs_fn: Option<LocalHandle>,
    /// Mutation generation observed independently by each active interpreter loop.
    pub(crate) frame_cache_epoch: u64,
}

/// Marks an interpreter unusable if Rust unwinding crosses an execution boundary, even when its caller catches it.
struct UnwindScope<'a> {
    vm: &'a mut Vm,
    completed: bool,
}

impl Drop for UnwindScope<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.vm.retired = true;
            self.vm.heap.fuel.left = 0;
            self.vm.heap.refresh_arena_slack();
        }
    }
}

/// RAII guard that keeps temporary `Value`s rooted in `Vm::temp_roots` across re-entrant Lua calls and drops them
/// automatically on return, error, or unwind.
pub(crate) struct RootGuard<'a> {
    vm: &'a mut Vm,
    saved: usize,
}

/// Pushes a GC root into `roots`, charging memory (and optionally fuel) before growing storage, behind the barrier.
pub(crate) fn push_root_vec(
    heap: &mut Heap,
    roots: &mut Vec<SlotVal>,
    value: SlotVal,
    charge_growth_fuel: bool,
) -> Result<usize, LuaError> {
    if roots.len() == roots.capacity() {
        let growth = roots.capacity().max(4);
        if charge_growth_fuel {
            heap.fuel
                .spend(1 + roots.len() as u64 / 8)
                .map_err(LuaError::Limit)?;
        }
        heap.charge(
            growth
                .checked_mul(SLOT_BYTES)
                .ok_or(LuaError::Limit(Limit::Memory))?,
        )?;
        roots.reserve_exact(growth);
    }
    heap.barrier(value);
    let slot = roots.len();
    roots.push(value);
    Ok(slot)
}

impl RootGuard<'_> {
    /// Roots `value` for the lifetime of this guard and returns its slot index for [`set_root`](Self::set_root).
    pub(crate) fn push_root(&mut self, value: SlotVal) -> Result<usize, LuaError> {
        push_root_vec(&mut self.vm.heap, &mut self.vm.temp_roots, value, false)
    }

    /// Replaces a previously pushed temporary root slot, maintaining the GC write barrier.
    pub(crate) fn set_root(&mut self, slot: usize, value: SlotVal) {
        self.vm.heap.barrier(value);
        self.vm.temp_roots[slot] = value;
    }
}

impl Drop for RootGuard<'_> {
    fn drop(&mut self) {
        self.vm.temp_roots.truncate(self.saved);
    }
}

impl std::ops::Deref for RootGuard<'_> {
    type Target = Vm;
    fn deref(&self) -> &Vm {
        self.vm
    }
}

impl std::ops::DerefMut for RootGuard<'_> {
    fn deref_mut(&mut self) -> &mut Vm {
        self.vm
    }
}

/// RAII guard that roots in-flight values in the inline `Vm::oom_roots` stack (spilling to `Vm::oom_root_vec`
/// only when nesting exceeds 16 live GC objects) across nested allocation/OOM-retry operations, automatically
/// popping and releasing any overflow buffer on drop.
pub(crate) struct OomRootGuard<'a> {
    vm: &'a mut Vm,
    saved_len: u8,
    saved_vec: usize,
}

impl Drop for OomRootGuard<'_> {
    fn drop(&mut self) {
        self.vm.oom_roots_len = self.saved_len;
        if self.saved_vec == 0 {
            if self.vm.oom_root_vec.capacity() > 0 {
                self.vm.oom_root_vec = Vec::new();
            }
        } else {
            self.vm.oom_root_vec.truncate(self.saved_vec);
        }
    }
}

impl std::ops::Deref for OomRootGuard<'_> {
    type Target = Vm;
    fn deref(&self) -> &Vm {
        self.vm
    }
}

impl std::ops::DerefMut for OomRootGuard<'_> {
    fn deref_mut(&mut self) -> &mut Vm {
        self.vm
    }
}

/// Byte buffer that enforces `vm.limits.string_length`, charges copy fuel (1 fuel per 16 bytes),
/// and reserves transient bytes against the VM memory ceiling BEFORE extending storage.
pub(crate) struct VmBuf {
    bytes: Vec<u8>,
    fuel: luagee_core::fuel::ByteFuel,
    reserved: usize,
}

impl VmBuf {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            fuel: luagee_core::fuel::ByteFuel::new(),
            reserved: 0,
        }
    }

    fn charge(&mut self, vm: &mut Vm, added: usize) -> Result<(), LuaError> {
        let total = self
            .bytes
            .len()
            .checked_add(added)
            .ok_or_else(|| vm.string_overflow())?;
        if total > vm.limits.string_length {
            return Err(vm.string_overflow());
        }
        if total > isize::MAX as usize {
            return Err(LuaError::Limit(Limit::Memory));
        }
        let mut next_fuel = self.fuel;
        let fuel = next_fuel.add(added);
        if fuel > 0 {
            vm.charge_fuel(fuel)?;
        }
        if total > self.reserved {
            let preferred = self.reserved.saturating_mul(2).max(8);
            let old_reserved = self.reserved;
            let capacity = vm.retry_oom(|vm| {
                let room = vm.heap.room_to_ceiling();
                let capacity = preferred
                    .min(vm.limits.string_length)
                    .min(isize::MAX as usize)
                    .min(old_reserved.saturating_add(room))
                    .max(total);
                vm.heap.add_transient(capacity - old_reserved)?;
                Ok(capacity)
            })?;
            self.bytes.reserve_exact(capacity - self.bytes.len());
            self.reserved = capacity;
        }
        self.fuel = next_fuel;
        Ok(())
    }

    /// Reserves exact byte capacity for a known total concatenation length (avoiding doubling past it).
    pub(crate) fn reserve_exact(&mut self, vm: &mut Vm, total: usize) -> Result<(), LuaError> {
        if total > vm.limits.string_length {
            return Err(vm.string_overflow());
        }
        if total > isize::MAX as usize {
            return Err(LuaError::Limit(Limit::Memory));
        }
        if total > self.reserved {
            let old_reserved = self.reserved;
            vm.retry_oom(|vm| {
                vm.heap.add_transient(total - old_reserved)?;
                Ok(())
            })?;
            self.bytes.reserve_exact(total - self.bytes.len());
            self.reserved = total;
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, vm: &mut Vm, byte: u8) -> Result<(), LuaError> {
        self.charge(vm, 1)?;
        self.bytes.push(byte);
        Ok(())
    }

    pub(crate) fn extend(&mut self, vm: &mut Vm, slice: &[u8]) -> Result<(), LuaError> {
        self.charge(vm, slice.len())?;
        self.bytes.extend_from_slice(slice);
        Ok(())
    }

    /// Checks `string_length`, reserves memory, and charges fuel once for all `parts` before appending them.
    pub(crate) fn extend_parts(&mut self, vm: &mut Vm, parts: &[&[u8]]) -> Result<(), LuaError> {
        let added = parts
            .iter()
            .try_fold(0usize, |acc, part| acc.checked_add(part.len()))
            .ok_or_else(|| vm.string_overflow())?;
        self.charge(vm, added)?;
        for part in parts {
            self.bytes.extend_from_slice(part);
        }
        Ok(())
    }

    pub(crate) fn extend_number(&mut self, vm: &mut Vm, number: f64) -> Result<(), LuaError> {
        let mut buffer = [0; 24];
        if let Some(bytes) = number::format_int_bytes(number, &mut buffer) {
            return self.extend(vm, bytes);
        }
        let text = vm.format_number(number)?;
        self.extend(vm, text.as_bytes())
    }

    /// Appends a string or number value; returns `Ok(false)` for any other value.
    pub(crate) fn extend_value(&mut self, vm: &mut Vm, value: SlotVal) -> Result<bool, LuaError> {
        match value.decode() {
            SlotKind::String(s) => {
                let len = vm.heap.string(s).len();
                let mut vm = vm.oom_root_guard(&[value]);
                self.charge(&mut vm, len)?;
                self.bytes.extend_from_slice(vm.heap.string(s));
                Ok(true)
            }
            SlotKind::Number(n) => {
                self.extend_number(vm, n)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }
}

impl Vm {
    /// Runs `f` with a transient [`VmBuf`], releasing its memory reservation on return or error.
    pub(crate) fn with_buf<T>(
        &mut self,
        f: impl FnOnce(&mut Vm, &mut VmBuf) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        let mut buf = VmBuf::new();
        let result = f(self, &mut buf);
        self.heap.release_transient(buf.reserved);
        result
    }

    /// Reserves `bytes` of transient scratch memory against the VM ceiling, retrying after emergency GC
    /// at GC-safe Lua boundaries.
    #[inline]
    pub(crate) fn add_transient(&mut self, bytes: usize) -> Result<(), LuaError> {
        self.retry_oom(|vm| vm.heap.add_transient(bytes))
    }

    /// Reserves `bytes` of transient scratch memory for the duration of `f`, releasing on return or unwind.
    pub(crate) fn with_transient<T>(
        &mut self,
        bytes: usize,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        self.add_transient(bytes)?;
        struct TransientScope<'a> {
            vm: &'a mut Vm,
            bytes: usize,
        }
        impl Drop for TransientScope<'_> {
            fn drop(&mut self) {
                self.vm.heap.release_transient(self.bytes);
            }
        }
        let scope = TransientScope { vm: self, bytes };
        f(scope.vm)
    }

    /// Pushes non-primitive values from `roots` onto the inline `oom_roots` stack (spilling to `oom_root_vec`
    /// only past 16 live entries) for the lifetime of the guard.
    #[inline]
    pub(crate) fn oom_root_guard(&mut self, roots: &[SlotVal]) -> OomRootGuard<'_> {
        let saved_len = self.oom_roots_len;
        let saved_vec = self.oom_root_vec.len();
        let mut len = usize::from(saved_len);
        for &root in roots {
            if root.is_gc_object() {
                if len < self.oom_roots.len() {
                    self.oom_roots[len] = root;
                    len += 1;
                } else {
                    self.oom_root_vec.push(root);
                }
            }
        }
        self.oom_roots_len = len as u8;
        OomRootGuard {
            vm: self,
            saved_len,
            saved_vec,
        }
    }

    /// Starts an RAII scope for temporary GC roots held across re-entrant native calls.
    pub(crate) fn root_guard(&mut self) -> RootGuard<'_> {
        let saved = self.temp_roots.len();
        RootGuard { vm: self, saved }
    }

    /// Active call+tick fuel budget (`min(fuel_per_call, tick_fuel)` and its corresponding [`Limit`]).
    #[inline]
    pub(crate) fn active_call_fuel(&self) -> (u64, Limit) {
        let budget = self.limits.fuel_per_call.min(self.tick_fuel);
        let limit = if self.limits.fuel_per_call <= self.tick_fuel {
            Limit::FuelPerCall
        } else {
            Limit::FuelPerTick
        };
        (budget, limit)
    }

    /// Runs a trusted host operation outside script fuel accounting, restoring the fuel counter on return or unwind.
    pub(crate) fn unmetered<T>(&mut self, f: impl FnOnce(&mut Vm) -> T) -> T {
        struct FuelGuard<'a> {
            vm: &'a mut Vm,
            fuel: u64,
            outermost: bool,
        }
        impl Drop for FuelGuard<'_> {
            fn drop(&mut self) {
                self.vm.unmetered_depth = self.vm.unmetered_depth.saturating_sub(1);
                if !self.vm.retired {
                    if self.outermost && self.vm.host_depth > 0 {
                        self.vm.heap.fuel.left = self.vm.unmetered_saved_fuel.0;
                        self.vm.heap.fuel.limit = self.vm.unmetered_saved_fuel.1;
                    } else {
                        self.vm.heap.fuel.left = self.fuel;
                    }
                }
            }
        }
        let outermost = self.unmetered_depth == 0;
        if outermost {
            self.unmetered_saved_fuel = (self.heap.fuel.left, self.heap.fuel.limit);
        }
        self.unmetered_depth += 1;
        let fuel = std::mem::replace(&mut self.heap.fuel.left, u64::MAX);
        let guard = FuelGuard {
            vm: self,
            fuel,
            outermost,
        };
        f(guard.vm)
    }

    /// Clamps `u64::MAX` unmetered fuel down to the active call+tick budget before entering Lua (e.g. from
    /// `Lua::with_host_op`), zeroing `unmetered_depth` for the duration so nested Lua/finalizer calls share one
    /// budget, deducting spent fuel on exit, and restoring the outer unmetered state.
    pub(crate) fn with_metered_lua_fuel<T>(&mut self, f: impl FnOnce(&mut Vm) -> T) -> T {
        if self.unmetered_depth == 0 {
            return f(self);
        }
        struct MeteredGuard<'a> {
            vm: &'a mut Vm,
            prev_unmetered: u32,
            prev_fuel: (u64, Limit),
            budget: u64,
            in_callback: bool,
        }
        impl Drop for MeteredGuard<'_> {
            fn drop(&mut self) {
                self.vm.unmetered_depth = self.prev_unmetered;
                if !self.vm.retired {
                    if self.in_callback {
                        self.vm.unmetered_saved_fuel =
                            (self.vm.heap.fuel.left, self.vm.heap.fuel.limit);
                    } else {
                        let spent = self.budget.saturating_sub(self.vm.heap.fuel.left);
                        self.vm.tick_fuel = self.vm.tick_fuel.saturating_sub(spent);
                    }
                    self.vm.heap.fuel.left = self.prev_fuel.0;
                    self.vm.heap.fuel.limit = self.prev_fuel.1;
                }
            }
        }
        let prev_unmetered = self.unmetered_depth;
        let prev_fuel = (self.heap.fuel.left, self.heap.fuel.limit);
        let in_callback = self.host_depth > 0;
        let (budget, limit) = if in_callback {
            self.unmetered_saved_fuel
        } else {
            self.active_call_fuel()
        };
        self.unmetered_depth = 0;
        self.heap.fuel.left = budget;
        self.heap.fuel.limit = limit;
        let guard = MeteredGuard {
            vm: self,
            prev_unmetered,
            prev_fuel,
            budget,
            in_callback,
        };
        f(guard.vm)
    }

    #[inline(always)]
    pub(crate) fn to_value(&self, slot: SlotVal) -> Value {
        self.heap.to_value(slot, self.owner)
    }

    #[inline(always)]
    pub(crate) fn to_table_id(&self, id: LocalHandle) -> TableId {
        TableId(self.heap.tables.full_handle(id, self.owner))
    }

    #[inline(always)]
    pub(crate) fn to_str_id(&self, id: LocalHandle) -> StrId {
        StrId(self.heap.strings.full_handle(id, self.owner))
    }

    #[inline(always)]
    pub(crate) fn to_func_id(&self, id: LocalHandle) -> FuncId {
        FuncId(self.heap.functions.full_handle(id, self.owner))
    }

    #[inline(always)]
    pub(crate) fn to_thread_id(&self, id: LocalHandle) -> ThreadId {
        ThreadId(self.heap.threads.full_handle(id, self.owner))
    }

    /// Allocates a table pre-sized for `array` array slots and `hash` hash entries, charging canonical fuel
    /// (`luagee_core::fuel::table_new`) independent of Rust `size_of` and retrying after an emergency GC.
    pub(crate) fn allocate_table(
        &mut self,
        array: usize,
        hash: usize,
    ) -> Result<LocalHandle, LuaError> {
        self.allocate_table_priced(array, hash, luagee_core::fuel::table_new(array, hash))
    }

    /// Allocates a table with an explicit canonical fuel charge (e.g. `TABLE_COST` for `debug.getinfo`,
    /// `0` when already priced by a parent formula such as `buffer_dict_header`).
    pub(crate) fn allocate_table_priced(
        &mut self,
        array: usize,
        hash: usize,
        fuel_cost: u64,
    ) -> Result<LocalHandle, LuaError> {
        if fuel_cost > 0 {
            self.charge_fuel(fuel_cost)?;
        }
        self.retry_oom(|vm| vm.heap.new_table(array, hash))
    }

    pub(crate) fn new(limits: Limits, keys: crate::Keys, owner: u64) -> Result<Vm, LuaError> {
        assert_ne!(owner, 0, "an interpreter has a nonzero owner identity");
        let mut heap = Heap::new(limits.memory, keys.hash, owner);
        let names = Names::new(&mut heap)?;
        heap.set_mode_name(names.mode);
        heap.set_gc_name(names.gc);
        heap.set_empty_string(names.empty);
        let globals = heap.new_table(0, 64)?;
        let loaded = heap.new_table(0, 16)?;
        let main = heap.threads.insert(ThreadState::new());
        heap.refresh_arena_slack();
        heap.threads.get_mut(main).status = ThreadStatus::Running;
        heap.fuel.left = limits.fuel_per_call;
        Ok(Vm {
            owner,
            retired: false,
            heap,
            stack: Vec::new(),
            frames: Vec::new(),
            conts: Vec::new(),
            top: 0,
            current: main,
            main,
            globals,
            table_reads: None,
            loaded,
            string_meta: None,
            names,
            pinned: Vec::new(),
            temp_roots: Vec::new(),
            root_slots: crate::root::RootSlots::default(),
            limits,
            tick_fuel: limits.fuel_per_tick,
            native_depth: 0,
            host_depth: 0,
            native_c_frames: 0,
            err_native_c_frames: 0,
            resumed_depth: 0,
            finalizer_depth: 0,
            unmetered_depth: 0,
            unmetered_saved_fuel: (limits.fuel_per_call, Limit::FuelPerCall),
            active_serial: 0,
            next_serial: 0,
            call_site: CallSite::None,
            yielding: false,
            gc_threshold: MIN_THRESHOLD.min(limits.memory),
            gc_epoch: 0,
            gc_requested: false,
            gc_shrink: false,
            gc_reclaim_slack: false,
            gc_strict_cap: false,
            gc_in_oom_retry: false,
            gc_cleared_weak: false,
            gc_oom_recovered: false,
            gc_last_live: 0,
            oom_roots: [SlotVal::NIL; 16],
            oom_roots_len: 0,
            oom_root_vec: Vec::new(),
            gc_charge_fuel: false,
            #[cfg(test)]
            gc_force_oom_collect: false,
            #[cfg(test)]
            gc_force_oom_stride: 1,
            #[cfg(test)]
            gc_force_oom_counter: 0,
            gc_arena: SweepArena::Strings,
            gc_kept: 0,
            gc_protos: 0,
            gc_atomic_stage: AtomicStage::Mark,
            gc_ephemeron: None,
            gc_weak_clear: None,
            gc_commit_base: None,
            gc_stress: GcStress::Off,
            cont_extra: 0,
            exec_frame_base: 0,
            exec_cont_base: 0,
            stack_charged: 0,
            scripts_loaded: 0,
            modules_loaded: 0,
            pattern_cache: [const { None }; 16],
            random: luagee_core::Random::new(keys.random),
            print: None,
            loader: None,
            run_cache: None,
            proto_pool: Vec::new(),
            proto_epochs: Vec::new(),
            proto_free: Vec::new(),
            next_fn: None,
            ipairs_fn: None,
            frame_cache_epoch: 0,
        })
    }

    /// Allocation-free retired placeholder used while lending `&mut Vm` through [`Self::with_owned`].
    pub(crate) fn retired_shell() -> Vm {
        let dummy_thread = LocalHandle::new(crate::value::TAG_THREAD, 1, 0);
        let dummy_table = LocalHandle::new(crate::value::TAG_TABLE, 1, 0);
        Vm {
            owner: 0,
            retired: true,
            heap: Heap::retired_shell(),
            stack: Vec::new(),
            frames: Vec::new(),
            conts: Vec::new(),
            top: 0,
            current: dummy_thread,
            main: dummy_thread,
            globals: dummy_table,
            table_reads: None,
            loaded: dummy_table,
            string_meta: None,
            names: Names::retired_shell(),
            pinned: Vec::new(),
            temp_roots: Vec::new(),
            root_slots: crate::root::RootSlots::default(),
            limits: Limits::DEFAULT,
            tick_fuel: 0,
            native_depth: 0,
            host_depth: 0,
            native_c_frames: 0,
            err_native_c_frames: 0,
            resumed_depth: 0,
            finalizer_depth: 0,
            unmetered_depth: 0,
            unmetered_saved_fuel: (0, Limit::FuelPerCall),
            active_serial: 0,
            next_serial: 0,
            call_site: CallSite::None,
            yielding: false,
            gc_threshold: 0,
            gc_epoch: 0,
            gc_requested: false,
            gc_shrink: false,
            gc_reclaim_slack: false,
            gc_strict_cap: false,
            gc_in_oom_retry: false,
            gc_cleared_weak: false,
            gc_oom_recovered: false,
            gc_last_live: 0,
            oom_roots: [SlotVal::NIL; 16],
            oom_roots_len: 0,
            oom_root_vec: Vec::new(),
            gc_charge_fuel: false,
            #[cfg(test)]
            gc_force_oom_collect: false,
            #[cfg(test)]
            gc_force_oom_stride: 1,
            #[cfg(test)]
            gc_force_oom_counter: 0,
            gc_arena: SweepArena::Strings,
            gc_kept: 0,
            gc_protos: 0,
            gc_atomic_stage: AtomicStage::Mark,
            gc_ephemeron: None,
            gc_weak_clear: None,
            gc_commit_base: None,
            gc_stress: GcStress::Off,
            cont_extra: 0,
            exec_frame_base: 0,
            exec_cont_base: 0,
            stack_charged: 0,
            scripts_loaded: 0,
            modules_loaded: 0,
            pattern_cache: [const { None }; 16],
            random: luagee_core::Random::new(0),
            print: None,
            loader: None,
            run_cache: None,
            proto_pool: Vec::new(),
            proto_epochs: Vec::new(),
            proto_free: Vec::new(),
            next_fn: None,
            ipairs_fn: None,
            frame_cache_epoch: 0,
        }
    }

    /// Registers a single compiled prototype in `self.proto_pool`, returning its stable slot ID.
    pub(crate) fn register_proto(&mut self, proto: &Arc<Proto>) -> u32 {
        let existing = proto.pool_id.load(Ordering::Relaxed);
        if existing != u32::MAX {
            return existing;
        }
        let id = if let Some(slot) = self.proto_free.pop() {
            let idx = slot as usize;
            self.proto_pool[idx] = Some(Arc::clone(proto));
            self.proto_epochs[idx] = self.gc_epoch;
            slot
        } else {
            let idx = self.proto_pool.len();
            let Ok(slot) = u32::try_from(idx) else {
                return u32::MAX;
            };
            if slot == u32::MAX {
                return u32::MAX;
            }
            self.proto_pool.push(Some(Arc::clone(proto)));
            self.proto_epochs.push(self.gc_epoch);
            slot
        };
        proto.pool_id.store(id, Ordering::Relaxed);
        id
    }

    /// Iteratively registers a prototype and all of its nested child prototypes in `self.proto_pool`.
    pub(crate) fn register_proto_tree(&mut self, root: &Arc<Proto>) -> u32 {
        let root_id = self.register_proto(root);
        if !root.protos.is_empty() {
            let mut pending: Vec<&Arc<Proto>> = root.protos.iter().collect();
            while let Some(proto) = pending.pop() {
                self.register_proto(proto);
                pending.extend(proto.protos.iter());
            }
        }
        root_id
    }

    /// Ensures the Lua function's prototype tree is registered in `self.proto_pool`.
    #[cold]
    #[inline(never)]
    pub(crate) fn register_function_protos(&mut self, function: LocalHandle) -> u32 {
        let crate::heap::Function::Lua { proto, .. } = self.heap.functions.get(function) else {
            return u32::MAX;
        };
        let root = Arc::clone(proto);
        self.register_proto_tree(&root)
    }

    /// Evicts prototypes not visited in the completed GC cycle (and not registered during it).
    pub(crate) fn sweep_proto_pool(&mut self) {
        let epoch = self.gc_epoch;
        for i in 0..self.proto_pool.len() {
            let evict = match self.proto_pool[i].as_deref() {
                Some(p) => {
                    p.visited.load(Ordering::Relaxed) != epoch && self.proto_epochs[i] != epoch
                }
                None => false,
            };
            if evict {
                if let Some(p) = self.proto_pool[i].take() {
                    p.pool_id.store(u32::MAX, Ordering::Relaxed);
                }
                self.proto_free.push(i as u32);
            }
        }
        let before = self.proto_pool.len();
        while matches!(self.proto_pool.last(), Some(None)) {
            self.proto_pool.pop();
            self.proto_epochs.pop();
        }
        let after = self.proto_pool.len();
        if after < before {
            self.proto_free.retain(|&id| (id as usize) < after);
        }
        if self.gc_shrink
            || (self.proto_pool.capacity() > 64 && after * 4 < self.proto_pool.capacity())
        {
            self.proto_pool.shrink_to_fit();
            self.proto_epochs.shrink_to_fit();
            self.proto_free.shrink_to_fit();
        }
    }

    /// Temporarily lends this `Vm` as an owned [`Lua`](crate::Lua) value to `f`, restoring it when `f` returns.
    ///
    /// If `f` unwinds, returns `None`, or returns a different interpreter, this `Vm` remains retired.
    pub fn with_owned<R>(&mut self, f: impl FnOnce(crate::Lua) -> (Option<crate::Lua>, R)) -> R {
        let owner = self.owner;
        let owned = crate::Lua::from_vm(std::mem::replace(self, Vm::retired_shell()));
        let (returned, result) = f(owned);
        if let Some(lua) = returned {
            let vm = lua.into_vm();
            if owner != 0 && vm.owner == owner {
                *self = vm;
            }
        }
        result
    }

    // --- errors ----------------------------------------------------------------------------------------------

    /// A runtime error with a message; the position of the running Lua code is added where it is raised.
    pub fn error(&mut self, message: impl AsRef<[u8]>) -> LuaError {
        if self.heap.intern_size() == 0 {
            return LuaError::runtime(Value::Nil, Traceback::default(), true);
        }
        match self.intern_bytes(message.as_ref()) {
            Ok(s) => LuaError::runtime(
                self.to_value(SlotVal::string(s)),
                Traceback::default(),
                false,
            ),
            Err(e) => e,
        }
    }

    /// Lua's error for a string longer than the longest a script may build.
    pub(crate) fn string_overflow(&mut self) -> LuaError {
        self.error("string length overflow")
    }

    /// Rejects operations on an interpreter retired after a host unwind.
    #[inline]
    pub(crate) fn check_active(&mut self) -> Result<(), LuaError> {
        if self.retired {
            Err(self.error(luagee_core::RETIRED_MESSAGE))
        } else {
            Ok(())
        }
    }

    /// Spends fuel for work a native does (bytes copied, pattern steps).
    #[inline]
    pub fn charge_fuel(&mut self, amount: u64) -> Result<(), LuaError> {
        self.check_active()?;
        self.heap.fuel.spend(amount).map_err(LuaError::Limit)
    }

    pub(crate) fn unwind_scope<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        let mut scope = UnwindScope {
            vm: self,
            completed: false,
        };
        let result = run(&mut *scope.vm);
        scope.completed = true;
        scope.vm.check_active()?;
        result
    }

    /// `chunk:line` of a frame's current instruction.
    fn position(proto: &Proto, pc: usize) -> String {
        let line = proto.line_at(pc).unwrap_or(proto.line);
        format!("{}:{}", proto.chunk, line)
    }

    #[inline(always)]
    pub(crate) fn frame_proto(&self, function: LocalHandle) -> &Arc<Proto> {
        match self.heap.functions.get(function) {
            crate::heap::Function::Lua { proto, .. } => proto,
            crate::heap::Function::Native { .. } => unreachable!("a Lua frame"),
        }
    }

    #[inline(always)]
    pub(crate) fn frame_upvalues(&self, function: LocalHandle) -> &[SlotVal] {
        match self.heap.functions.get(function) {
            crate::heap::Function::Lua { upvalues, .. } => upvalues.as_slice(),
            crate::heap::Function::Native { .. } => unreachable!("a Lua frame"),
        }
    }

    /// Adds the position (of the running frame at `pc`, else its saved pc) and a traceback to an error not located yet.
    pub(crate) fn locate(&mut self, error: LuaError, pc: Option<usize>) -> LuaError {
        let position = self.frames.last().map(|&frame| {
            Self::position(
                self.frame_proto(frame.function),
                pc.unwrap_or(frame.pc).saturating_sub(1),
            )
        });
        self.locate_at(error, position, pc)
    }

    /// Locates an error a tail-called native raised: at its caller's caller, whose call made the frame now gone; with
    /// no position when a native made that call.
    pub(super) fn locate_tail(&mut self, error: LuaError) -> LuaError {
        if self.retired {
            return error;
        }
        let Some(&frame) = self.frames.last() else {
            return self.locate_nowhere(error);
        };
        if !frame.has_lua_caller() || self.frames.len() < 2 {
            return self.locate_nowhere(error);
        }
        let caller = self.frames[self.frames.len() - 2];
        let position = Self::position(
            self.frame_proto(caller.function),
            caller.pc.saturating_sub(1),
        );
        self.locate_at(error, Some(position), None)
    }

    fn locate_at(
        &mut self,
        error: LuaError,
        position: Option<String>,
        pc: Option<usize>,
    ) -> LuaError {
        if self.retired {
            return error;
        }
        let value = match &error {
            LuaError::Runtime(thrown) if !thrown.located => thrown.value,
            _ => return error,
        };
        let mut traceback = self.traceback();
        if let (Some(pc), Some((_, at))) = (pc, traceback.0.first_mut()) {
            *at = pc.saturating_sub(1);
        }
        let value = match (value, position) {
            (Value::String(s), Some(position)) => match self.prefixed(position, s.to_local()) {
                Ok(s) => self.to_value(SlotVal::string(s)),
                Err(e) => return e,
            },
            (value, _) => value,
        };
        LuaError::runtime(value, traceback, true)
    }

    /// An error message with its position in front, as a new string: copying and hashing the message (a script's
    /// string, of any length) is paid first, at sixteen bytes a fuel each.
    fn prefixed(
        &mut self,
        position: String,
        message: LocalHandle,
    ) -> Result<LocalHandle, LuaError> {
        let length = self.heap.string(message).len();
        self.charge_fuel(luagee_core::fuel::error_prefix(length))?;
        crate::work::visit(crate::work::Work::Bytes, length);
        let mut text = position.into_bytes();
        text.extend_from_slice(b": ");
        text.extend_from_slice(self.heap.string(message));
        self.intern_bytes(&text)
    }

    /// Prepends the caller position at `level` to a string or number error value (Lua 5.1's `error` / `coroutine.wrap`).
    pub(crate) fn prefix_error_value(
        &mut self,
        value: SlotVal,
        level: i64,
    ) -> Result<SlotVal, LuaError> {
        if level <= 0 || !(value.is_string() || value.is_number()) {
            return Ok(value);
        }
        let position = self.native_where(level);
        match value.decode() {
            SlotKind::String(_) if position.is_empty() => Ok(value),
            SlotKind::String(s) => {
                let length = self.heap.string(s).len();
                self.charge_fuel(luagee_core::fuel::error_prefix(length))?;
                crate::work::visit(crate::work::Work::Bytes, length);
                let mut text = position;
                text.extend_from_slice(self.heap.string(s));
                self.intern_string_value(&text)
            }
            SlotKind::Number(n) => {
                let mut text = position;
                text.extend_from_slice(self.format_number(n)?.as_bytes());
                self.intern_string_value(&text)
            }
            _ => unreachable!("a string or a number"),
        }
    }

    /// Marks an error as located without adding a position (raised by a native that no Lua code called directly).
    pub(crate) fn locate_nowhere(&mut self, error: LuaError) -> LuaError {
        if self.retired {
            return error;
        }
        match error {
            LuaError::Runtime(thrown) if !thrown.located => {
                LuaError::runtime(thrown.value, self.traceback(), true)
            }
            other => other,
        }
    }

    /// The `chunk:line: ` prefix of the function `level` calls up from the running native (1: its caller), or nothing
    /// when that is a native or there is none. A tail-called native's caller is its caller's caller: the calling
    /// frame is gone.
    pub(crate) fn native_where(&self, level: i64) -> Vec<u8> {
        let level = match self.call_site {
            CallSite::Call { .. } | CallSite::Meta { .. } => level,
            CallSite::Tail if level > 0 => level.saturating_add(1),
            CallSite::Tail => level,
            CallSite::Native | CallSite::None => level.saturating_sub(1),
        };
        if level <= 0 {
            return Vec::new();
        }
        match usize::try_from(level) {
            Ok(level) => self.where_(level),
            Err(_) => Vec::new(),
        }
    }

    /// The active Lua frame at 1-based call-stack `level` (1 is the innermost Lua caller), if any.
    pub(crate) fn frame_at_level(&self, level: i64) -> Option<Frame> {
        usize::try_from(level)
            .ok()
            .and_then(|level| level.checked_sub(1))
            .and_then(|index| self.frames.iter().rev().nth(index))
            .copied()
    }

    /// Number of C-continuations in `self.conts` at `cont.depth == depth`, in O(log `conts.len()`).
    #[inline]
    pub(crate) fn c_conts_at_depth(&self, depth: usize) -> u32 {
        if self.conts.is_empty() {
            return 0;
        }
        let lo = self.conts.partition_point(|c| c.depth < depth);
        if lo == self.conts.len() || self.conts[lo].depth != depth {
            return 0;
        }
        let hi = lo + self.conts[lo..].partition_point(|c| c.depth == depth);
        let before = if lo == 0 {
            0
        } else {
            self.conts[lo - 1].c_cont_prefix
        };
        self.conts[hi - 1].c_cont_prefix - before
    }

    /// Resolves a 1-based `getfenv`/`setfenv` stack level across Lua frames and native/continuation callers in
    /// O(log depth).
    pub(crate) fn env_target_at_level(&self, level: usize) -> Option<EnvTarget> {
        if level == 0 {
            return None;
        }
        let mut remaining = level;
        let frame_count = self.frames.len();
        match self.call_site {
            CallSite::Call { .. } | CallSite::Meta { .. } | CallSite::Tail => {}
            CallSite::Native | CallSite::None => {
                let top_c_conts = self.c_conts_at_depth(frame_count) as usize;
                let top_native_depth = self.frames.last().map_or(0, |f| f.native_c_depth);
                let top_natives = self
                    .native_c_frames
                    .saturating_sub(top_native_depth)
                    .saturating_sub(1) as usize;
                let total_top_c = top_c_conts + top_natives;
                if total_top_c > 0 {
                    if remaining <= total_top_c {
                        return Some(EnvTarget::Native);
                    }
                    remaining -= total_top_c;
                }
            }
        }

        if let Some(top) = self.frames.last() {
            let total = if self.call_site == CallSite::Tail {
                (top.env_level - 1) as usize
            } else {
                top.env_level as usize
            };
            if remaining <= total {
                let pos = (total + 1 - remaining) as u32;
                return match self.frames.binary_search_by_key(&pos, |f| f.env_level) {
                    Ok(idx) => Some(EnvTarget::LuaFunc(self.frames[idx].function)),
                    Err(_) => Some(EnvTarget::Native),
                };
            }
        }

        // The entry frame has no modeled Lua caller. Lua 5.1 exposes its environment to a
        // tail-called getfenv at level one, including when a wrapped coroutine returns.
        match self.frames.as_slice() {
            [entry] if self.call_site == CallSite::Tail && level == 1 => {
                Some(EnvTarget::LuaFunc(entry.function))
            }
            _ => None,
        }
    }

    /// The `chunk:line: ` prefix for `error(message, level)`: level 1 is the function calling `error`. O(1).
    pub(crate) fn where_(&self, level: usize) -> Vec<u8> {
        if level == 0 {
            return Vec::new();
        }
        let Some(top) = self.frames.last() else {
            return Vec::new();
        };
        if level > top.lua_chain as usize {
            return Vec::new();
        }
        let frame = &self.frames[self.frames.len() - level];
        format!(
            "{}: ",
            Self::position(self.frame_proto(frame.function), frame.pc.saturating_sub(1))
        )
        .into_bytes()
    }

    /// `debug.traceback`'s lines for the Lua frames from `level` (1 is the innermost), as LuaJIT's `luaL_traceback`
    /// writes them: `chunk:line: in function 'name'` (the name its caller's call gives it), `in main chunk`, or
    /// `in function <chunk:line>`; when there are more than 22, the first 12, `...` and the last 10. A frame that
    /// tail-called the running native is gone, as in LuaJIT.
    pub(crate) fn traceback_text(
        &mut self,
        level: usize,
        text: &mut VmBuf,
    ) -> Result<(), LuaError> {
        let gone = usize::from(self.call_site == CallSite::Tail);
        let skip = level.saturating_sub(1).saturating_add(gone);
        self.format_traceback_frames(None, skip, text)
    }

    /// Formats `debug.traceback` lines for a specific coroutine `thread` starting at `level`.
    pub(crate) fn thread_traceback_text(
        &mut self,
        thread: LocalHandle,
        level: usize,
        text: &mut VmBuf,
    ) -> Result<(), LuaError> {
        if thread == self.current {
            return self.traceback_text(level, text);
        }
        self.format_traceback_frames(Some(thread), level.saturating_sub(1), text)
    }

    fn format_traceback_frames(
        &mut self,
        thread: Option<LocalHandle>,
        skip: usize,
        text: &mut VmBuf,
    ) -> Result<(), LuaError> {
        const FIRST: usize = 12;
        const LAST: usize = 10;
        let total = match thread {
            Some(co) => self.heap.threads.get(co).frames.len(),
            None => self.frames.len(),
        };
        let count = total.saturating_sub(skip);
        let frames = (0..count).rev();
        if count <= FIRST + LAST {
            for k in frames {
                self.traceback_frame_for(thread, k, text)?;
            }
        } else {
            for k in frames.take(FIRST) {
                self.traceback_frame_for(thread, k, text)?;
            }
            text.extend(self, b"\n\t...")?;
            for k in (0..LAST).rev() {
                self.traceback_frame_for(thread, k, text)?;
            }
        }
        Ok(())
    }

    fn traceback_frame_for(
        &mut self,
        thread: Option<LocalHandle>,
        k: usize,
        text: &mut VmBuf,
    ) -> Result<(), LuaError> {
        let frame_fuel = luagee_core::fuel::debug_traceback_frame();
        self.charge_fuel(frame_fuel)?;
        crate::work::visit(crate::work::Work::Steps, frame_fuel as usize);
        let frame = match thread {
            Some(co) => self.heap.threads.get(co).frames[k],
            None => self.frames[k],
        };
        let proto = self.frame_proto(frame.function).clone();
        let at = Self::position(&proto, frame.pc.saturating_sub(1));
        text.extend(self, format!("\n\t{at}: ").as_bytes())?;
        let name = self.frame_name_for(thread, k);
        match name {
            Some(name) => {
                text.extend(self, b"in function '")?;
                text.extend(self, &name)?;
                text.push(self, b'\'')
            }
            None if proto.line == 0 => text.extend(self, b"in main chunk"),
            None => text.extend(
                self,
                format!("in function <{}:{}>", proto.chunk, proto.line).as_bytes(),
            ),
        }
    }

    /// The name the call that runs frame `k` gives its function, when a Lua call does.
    fn frame_name_for(&mut self, thread: Option<LocalHandle>, k: usize) -> Option<Vec<u8>> {
        let (frame, caller) = match thread {
            Some(co) => {
                let frames = &self.heap.threads.get(co).frames;
                let frame = frames[k];
                if let Some(event) = frame.metamethod {
                    return Some(event.as_bytes().to_vec());
                }
                if frame.flags != 0 {
                    return None;
                }
                (frame, frames[k.checked_sub(1)?])
            }
            None => {
                let frame = self.frames[k];
                if let Some(event) = frame.metamethod {
                    return Some(event.as_bytes().to_vec());
                }
                if frame.flags != 0 {
                    return None;
                }
                (frame, self.frames[k.checked_sub(1)?])
            }
        };
        let call = caller.pc.checked_sub(1)?;
        let proto = self.frame_proto(caller.function).clone();
        let op = proto.code[call];
        let (function, slot) = match op.op() {
            crate::proto::OP_CALL => (op.a(), op.a()),
            crate::proto::OP_FOREACH_CALL => (op.a(), op.a() + 3),
            _ => return None,
        };
        if caller.base + usize::from(slot) != frame.slot {
            return None;
        }
        self.describe_register(&proto, call, function)
            .ok()
            .flatten()
            .map(|(_, name)| name)
    }

    pub(crate) fn traceback(&self) -> Traceback {
        if self.conts.len() > self.exec_cont_base
            && matches!(
                self.conts.last().map(|c| &c.kind),
                Some(cont::ContKind::Protect { .. })
            )
        {
            return Traceback::default();
        }
        Traceback(
            self.frames
                .iter()
                .rev()
                .take(TRACEBACK_FRAMES)
                .map(|f| (self.frame_proto(f.function).clone(), f.pc.saturating_sub(1)))
                .collect(),
        )
    }

    // --- the stack -------------------------------------------------------------------------------------------

    /// Makes the stack exactly `len` long (new slots nil), charging capacity growth before reserving.
    #[inline]
    pub(crate) fn set_stack(&mut self, len: usize) -> Result<(), LuaError> {
        if len <= self.stack.len() {
            self.stack.truncate(len);
            return Ok(());
        }
        self.reserve_stack(len)?;
        self.stack.resize(len, SlotVal::NIL);
        Ok(())
    }

    /// Charges and reserves stack capacity for at least `len` slots before growing `self.stack`.
    #[inline]
    pub(crate) fn reserve_stack(&mut self, len: usize) -> Result<(), LuaError> {
        if len > self.stack.capacity() {
            let new_cap = len.max(self.stack.capacity().saturating_mul(2)).max(4);
            let bytes = new_cap
                .checked_mul(SLOT_BYTES)
                .and_then(|s| s.checked_add(self.frames.capacity().saturating_mul(FRAME_BYTES)))
                .and_then(|s| s.checked_add(self.conts.capacity().saturating_mul(CONT_BYTES)))
                .and_then(|s| s.checked_add(self.cont_extra))
                .ok_or(LuaError::Limit(Limit::Memory))?;
            self.charge_stack_to(bytes)?;
            self.stack.reserve_exact(new_cap - self.stack.len());
        }
        Ok(())
    }

    /// Charges and reserves frame capacity for one more frame before pushing onto `self.frames`.
    #[inline]
    pub(super) fn reserve_frame(&mut self) -> Result<(), LuaError> {
        if self.frames.len() == self.frames.capacity() {
            let new_cap = self.frames.capacity().saturating_mul(2).max(4);
            let bytes = self
                .stack
                .capacity()
                .saturating_mul(SLOT_BYTES)
                .checked_add(
                    new_cap
                        .checked_mul(FRAME_BYTES)
                        .ok_or(LuaError::Limit(Limit::Memory))?,
                )
                .and_then(|s| s.checked_add(self.conts.capacity().saturating_mul(CONT_BYTES)))
                .and_then(|s| s.checked_add(self.cont_extra))
                .ok_or(LuaError::Limit(Limit::Memory))?;
            self.charge_stack_to(bytes)?;
            self.frames.reserve_exact(new_cap - self.frames.len());
        }
        Ok(())
    }

    /// Charges and reserves continuation capacity for one more entry before pushing onto `self.conts`.
    #[inline]
    pub(super) fn reserve_cont(&mut self) -> Result<(), LuaError> {
        if self.conts.len() == self.conts.capacity() {
            let new_cap = self.conts.capacity().saturating_mul(2).max(4);
            let bytes = self
                .stack
                .capacity()
                .saturating_mul(SLOT_BYTES)
                .checked_add(self.frames.capacity().saturating_mul(FRAME_BYTES))
                .and_then(|s| s.checked_add(new_cap.checked_mul(CONT_BYTES)?))
                .and_then(|s| s.checked_add(self.cont_extra))
                .ok_or(LuaError::Limit(Limit::Memory))?;
            self.charge_stack_to(bytes)?;
            self.conts.reserve_exact(new_cap - self.conts.len());
        }
        Ok(())
    }

    /// Charges `delta` extra heap bytes owned by a continuation on the running thread.
    #[inline]
    pub(super) fn charge_cont_extra(&mut self, delta: usize) -> Result<(), LuaError> {
        if delta == 0 {
            return Ok(());
        }
        self.retry_oom(|vm| vm.heap.charge(delta))?;
        if self.is_current_thread_swept() {
            self.heap.swept_delta = self.heap.swept_delta.saturating_add(delta);
        }
        self.cont_extra = self.cont_extra.saturating_add(delta);
        self.stack_charged = self.stack_charged.saturating_add(delta);
        Ok(())
    }

    /// Refunds `delta` extra heap bytes owned by a continuation on the running thread.
    #[inline]
    pub(super) fn refund_cont_extra(&mut self, delta: usize) {
        if delta == 0 {
            return;
        }
        self.heap.memory = self.heap.memory.saturating_sub(delta);
        if self.is_current_thread_swept() {
            let from_delta = delta.min(self.heap.swept_delta);
            self.heap.swept_delta -= from_delta;
            self.gc_kept = self.gc_kept.saturating_sub(delta - from_delta);
        }
        self.cont_extra = self.cont_extra.saturating_sub(delta);
        self.stack_charged = self.stack_charged.saturating_sub(delta);
    }

    /// Pushes a continuation onto the running thread, enforcing depth and memory limits before storing it.
    #[inline]
    pub(super) fn push_cont(&mut self, mut cont: Continuation) -> Result<(), LuaError> {
        let (prev_c, prev_depth) = self
            .conts
            .last()
            .map_or((0, 0), |c| (c.c_cont_prefix, c.depth_cont_prefix));
        if cont.kind.counts_call_depth() {
            let total_depth = self
                .resumed_depth
                .saturating_add(self.frames.len())
                .saturating_add(prev_depth as usize);
            if total_depth > self.limits.call_depth as usize {
                return Err(self.error("stack overflow"));
            }
        }
        let max_conts = (self.limits.call_depth as usize).saturating_add(64);
        if self.conts.len() >= max_conts {
            return Err(self.error("stack overflow"));
        }
        cont.c_cont_prefix = prev_c + u32::from(cont.kind.is_c_cont());
        cont.depth_cont_prefix = prev_depth + u32::from(cont.kind.counts_call_depth());
        let extra = cont.extra_bytes();
        if extra == 0 && self.conts.len() < self.conts.capacity() {
            #[cfg(test)]
            if self.gc_force_oom_collect && self.can_oom_recover() {
                return self.push_cont_slow(cont, extra);
            }
            if self.heap.phase == Phase::Marking && cont.kind.has_gc_roots() {
                for root in cont.gc_roots().into_iter().flatten() {
                    self.heap.barrier(root);
                }
            }
            self.conts.push(cont);
            return Ok(());
        }
        self.push_cont_slow(cont, extra)
    }

    #[cold]
    #[inline(never)]
    fn push_cont_slow(&mut self, cont: Continuation, extra: usize) -> Result<(), LuaError> {
        let roots = cont.gc_roots();
        let mut root_vals = [SlotVal::NIL; 6];
        let mut root_len = 0usize;
        for root in roots.into_iter().flatten() {
            root_vals[root_len] = root;
            root_len += 1;
        }
        {
            let mut vm = self.oom_root_guard(&root_vals[..root_len]);
            vm.reserve_cont()?;
            vm.charge_cont_extra(extra)?;
        }
        for &root in &root_vals[..root_len] {
            self.heap.barrier(root);
        }
        self.conts.push(cont);
        Ok(())
    }

    /// Pops the top continuation and refunds its extra heap bytes.
    #[inline]
    pub(super) fn pop_cont(&mut self) -> Option<Continuation> {
        let cont = self.conts.pop()?;
        let extra = cont.extra_bytes();
        self.refund_cont_extra(extra);
        Some(cont)
    }

    /// Truncates `self.conts` to `len`, refunding extra heap bytes of every dropped continuation.
    pub(crate) fn truncate_conts(&mut self, len: usize) {
        while self.conts.len() > len {
            let _ = self.pop_cont();
        }
    }

    /// Truncates `self.conts` to `len` during error unwinding, notifying missing-read observers on unwound
    /// `__index` continuations and refunding all continuation extra heap bytes.
    pub(crate) fn unwind_conts_on_error(&mut self, len: usize) {
        self.err_native_c_frames = 0;
        while self.conts.len() > len {
            if let Some(cont) = self.pop_cont() {
                cont.report_missing_on_error(self);
            }
        }
    }

    /// Notifies missing-read observers for any `__index` continuations from `len..` before dead-stack teardown.
    pub(super) fn report_unwound_missing(&self, len: usize) {
        if self.table_reads.is_some() {
            for cont in self.conts[len..].iter().rev() {
                cont.report_missing_on_error(self);
            }
        }
    }

    /// Ensures the stack covers the current frame's registers after a call or resume truncated it.
    #[inline]
    pub(super) fn restore_frame_top(&mut self) -> Result<(), LuaError> {
        if let Some(frame) = self.frames.last() {
            let top = frame.base + usize::from(frame.registers);
            if self.stack.len() < top {
                self.set_stack(top)?;
            }
        }
        Ok(())
    }

    #[inline]
    pub(super) fn is_current_thread_swept(&self) -> bool {
        self.is_thread_swept(self.current)
    }

    #[inline]
    fn is_thread_swept(&self, thread: LocalHandle) -> bool {
        self.heap.phase == Phase::Sweeping
            && (self.heap.threads.is_sweep_done()
                || (thread.index() as usize) < self.heap.threads.swept_cursor())
    }

    /// Charges the running coroutine's stack and frames up to `bytes` before growing storage.
    #[inline]
    fn charge_stack_to(&mut self, bytes: usize) -> Result<(), LuaError> {
        if bytes > self.stack_charged {
            let delta = bytes - self.stack_charged;
            self.retry_oom(|vm| vm.heap.charge(delta))?;
            if self.is_current_thread_swept() {
                self.heap.swept_delta = self.heap.swept_delta.saturating_add(delta);
            }
            self.stack_charged = bytes;
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn push(&mut self, value: SlotVal) -> Result<(), LuaError> {
        let len = self.stack.len();
        #[cfg(test)]
        if self.gc_force_oom_collect && self.can_oom_recover() && len < self.stack.capacity() {
            self.maybe_force_oom_collect(&[value])?;
        }
        if len >= self.stack.capacity() {
            return self.push_slow(value);
        }
        self.stack.push(value);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn push_slow(&mut self, value: SlotVal) -> Result<(), LuaError> {
        let len = self.stack.len();
        let mut vm = self.oom_root_guard(&[value]);
        vm.set_stack(len + 1)?;
        vm.stack[len] = value;
        Ok(())
    }

    /// Reserves stack capacity to at least `needed`, rooting `roots` across any OOM collection.
    #[inline(always)]
    pub(crate) fn reserve_stack_rooted(
        &mut self,
        needed: usize,
        roots: &[SlotVal],
    ) -> Result<(), LuaError> {
        if needed <= self.stack.capacity() {
            #[cfg(test)]
            if self.gc_force_oom_collect && self.can_oom_recover() {
                self.reserve_stack_rooted_slow(needed, None, roots)?;
            }
            return Ok(());
        }
        self.reserve_stack_rooted_slow(needed, None, roots)
    }

    /// Reserves stack capacity to at least `needed`, rooting `first` and `rest` across any OOM collection.
    #[inline(always)]
    pub(crate) fn reserve_stack_rooted_pair(
        &mut self,
        needed: usize,
        first: SlotVal,
        rest: &[SlotVal],
    ) -> Result<(), LuaError> {
        if needed <= self.stack.capacity() {
            #[cfg(test)]
            if self.gc_force_oom_collect && self.can_oom_recover() {
                self.reserve_stack_rooted_slow(needed, Some(first), rest)?;
            }
            return Ok(());
        }
        self.reserve_stack_rooted_slow(needed, Some(first), rest)
    }

    #[cold]
    #[inline(never)]
    fn reserve_stack_rooted_slow(
        &mut self,
        needed: usize,
        first: Option<SlotVal>,
        rest: &[SlotVal],
    ) -> Result<(), LuaError> {
        struct TruncateGuard<'a> {
            vm: &'a mut Vm,
            saved_fixed: u8,
            saved_vec: usize,
        }
        impl Drop for TruncateGuard<'_> {
            fn drop(&mut self) {
                self.vm.oom_roots_len = self.saved_fixed;
                if self.saved_vec == 0 {
                    if self.vm.oom_root_vec.capacity() > 0 {
                        self.vm.oom_root_vec = Vec::new();
                    }
                } else {
                    self.vm.oom_root_vec.truncate(self.saved_vec);
                }
            }
        }
        let saved_fixed = self.oom_roots_len;
        let saved_vec = self.oom_root_vec.len();
        let push_one = |vm: &mut Vm, root: SlotVal| {
            if root.is_gc_object() {
                let len = usize::from(vm.oom_roots_len);
                if len < vm.oom_roots.len() {
                    vm.oom_roots[len] = root;
                    vm.oom_roots_len = (len + 1) as u8;
                } else {
                    vm.oom_root_vec.push(root);
                }
            }
        };
        if let Some(root) = first {
            push_one(self, root);
        }
        for &root in rest {
            push_one(self, root);
        }
        let guard = TruncateGuard {
            vm: self,
            saved_fixed,
            saved_vec,
        };
        if needed <= guard.vm.stack.capacity() {
            #[cfg(test)]
            if guard.vm.gc_force_oom_collect && guard.vm.can_oom_recover() {
                guard.vm.maybe_force_oom_collect(&[])?;
            }
            return Ok(());
        }
        guard.vm.reserve_stack(needed)
    }

    /// Pushes a `Vec<SlotVal>` onto the stack, rooting all elements across stack growth without allocation.
    #[inline]
    pub(crate) fn push_slot_vec(&mut self, values: Vec<SlotVal>) -> Result<(), LuaError> {
        let count = values.len();
        if count == 0 {
            return Ok(());
        }
        let needed = self.stack.len() + count;
        #[cfg(test)]
        let force = self.gc_force_oom_collect && self.can_oom_recover();
        #[cfg(not(test))]
        let force = false;
        if needed > self.stack.capacity() || force {
            return self.push_slot_vec_slow(values, needed);
        }
        self.stack.extend_from_slice(&values);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn push_slot_vec_slow(
        &mut self,
        mut values: Vec<SlotVal>,
        needed: usize,
    ) -> Result<(), LuaError> {
        if self.oom_root_vec.is_empty() {
            struct SwapBack<'a> {
                vm: &'a mut Vm,
                values: &'a mut Vec<SlotVal>,
            }
            impl Drop for SwapBack<'_> {
                fn drop(&mut self) {
                    std::mem::swap(&mut self.vm.oom_root_vec, self.values);
                }
            }
            std::mem::swap(&mut self.oom_root_vec, &mut values);
            let guard = SwapBack {
                vm: self,
                values: &mut values,
            };
            if needed > guard.vm.stack.capacity() {
                guard.vm.reserve_stack(needed)?;
            } else {
                #[cfg(test)]
                guard.vm.maybe_force_oom_collect(&[])?;
            }
            drop(guard);
            self.stack.extend_from_slice(&values);
            return Ok(());
        }
        let guard = self.oom_root_guard(&values);
        if needed > guard.vm.stack.capacity() {
            guard.vm.reserve_stack(needed)?;
        } else {
            #[cfg(test)]
            guard.vm.maybe_force_oom_collect(&[])?;
        }
        drop(guard);
        self.stack.extend_from_slice(&values);
        Ok(())
    }

    /// Pushes a `Vec<SlotVal>` of results onto the stack, rooting all elements across stack growth without allocation.
    pub(crate) fn push_results_vec(&mut self, values: Vec<SlotVal>) -> Result<usize, LuaError> {
        let count = values.len();
        self.push_slot_vec(values)?;
        Ok(count)
    }

    /// Pushes `prefix` followed by `values` onto the stack without reallocating `values`, rooting all elements across
    /// stack growth.
    pub(crate) fn push_prefixed_results_vec(
        &mut self,
        prefix: SlotVal,
        values: Vec<SlotVal>,
    ) -> Result<usize, LuaError> {
        let count = values.len() + 1;
        let needed = self.stack.len() + count;
        #[cfg(test)]
        let force = self.gc_force_oom_collect && self.can_oom_recover();
        #[cfg(not(test))]
        let force = false;
        if needed > self.stack.capacity() || force {
            let mut guard = self.oom_root_guard(&[prefix]);
            guard.push_slot_vec_slow(values, needed)?;
            let insert_at = guard.stack.len() - (count - 1);
            guard.stack.insert(insert_at, prefix);
            return Ok(count);
        }
        self.stack.push(prefix);
        self.stack.extend_from_slice(&values);
        Ok(count)
    }

    /// A zero-based argument as an internal [`SlotVal`].
    #[inline]
    pub(crate) fn arg_slot(&self, args: Args, i: usize) -> SlotVal {
        if self.args_are_live(args) && i < args.count {
            self.stack
                .get(args.base.saturating_add(i))
                .copied()
                .unwrap_or(SlotVal::NIL)
        } else {
            SlotVal::NIL
        }
    }

    /// A zero-based argument, or nil when absent. `args` is valid only during the callback that received it.
    #[inline]
    pub fn arg(&self, args: Args, i: usize) -> Value {
        self.to_value(self.arg_slot(args, i))
    }

    // --- objects ---------------------------------------------------------------------------------------------

    pub(crate) fn metatable(&self, value: SlotVal) -> Option<LocalHandle> {
        match value.decode() {
            SlotKind::Table(t) => self.heap.table(t).metatable,
            SlotKind::Userdata(u) => self.heap.userdata.get(u).metatable,
            SlotKind::String(_) => self.string_meta,
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn raw_get_tm(&self, mt: LocalHandle, tm: u8, name: LocalHandle) -> SlotVal {
        self.heap
            .tables
            .get(mt)
            .get_metamethod(tm, name, || self.heap.strings.get(name).hash)
    }

    #[inline]
    pub(crate) fn metamethod(&self, value: SlotVal, name: LocalHandle) -> SlotVal {
        match self.metatable(value) {
            Some(mt) => match self.names.tm_bit(name) {
                Some(tm) => self.raw_get_tm(mt, tm, name),
                None => self.heap.raw_get(mt, SlotVal::string(name)),
            },
            None => SlotVal::NIL,
        }
    }

    /// Interns raw bytes, retrying after an emergency GC at GC-safe Lua boundaries.
    #[inline]
    pub(crate) fn intern_bytes(&mut self, bytes: &[u8]) -> Result<LocalHandle, LuaError> {
        self.retry_oom(|vm| vm.heap.intern(bytes))
    }

    /// Interns bytes under string-length and memory bounds without extra fuel (for callers that already paid
    /// canonical byte-copy fuel).
    pub(crate) fn intern_string_value(&mut self, bytes: &[u8]) -> Result<SlotVal, LuaError> {
        if bytes.len() > self.limits.string_length {
            return Err(self.string_overflow());
        }
        Ok(SlotVal::string(self.intern_bytes(bytes)?))
    }

    /// Interns bytes under the string-length, fuel and memory bounds, returning an internal [`SlotVal`] (used by
    /// host API methods such as `Vm::new_string`).
    pub(crate) fn new_string_slot(&mut self, bytes: &[u8]) -> Result<SlotVal, LuaError> {
        if bytes.len() > self.limits.string_length {
            return Err(self.string_overflow());
        }
        self.charge_fuel(
            luagee_core::fuel::STRING_COST + luagee_core::fuel::copy_bytes(bytes.len()),
        )?;
        crate::work::visit(crate::work::Work::Bytes, bytes.len());
        Ok(SlotVal::string(self.intern_bytes(bytes)?))
    }

    /// Interns bytes under the string-length, fuel and memory bounds. Pin the result before reentry if needed.
    pub fn new_string(&mut self, bytes: &[u8]) -> Result<Value, LuaError> {
        let slot = self.new_string_slot(bytes)?;
        Ok(self.to_value(slot))
    }

    /// A number as a string (for concatenation and `tostring`).
    pub(crate) fn number_string(&mut self, n: f64) -> Result<LocalHandle, LuaError> {
        let mut buf = [0u8; 24];
        if let Some(bytes) = number::format_int_bytes(n, &mut buf) {
            return self.intern_bytes(bytes);
        }
        let text = self.format_number(n)?;
        self.intern_bytes(text.as_bytes())
    }

    /// Render a number only after paying for decimal digit generation.
    pub(crate) fn format_number(&mut self, n: f64) -> Result<String, LuaError> {
        let price = number::default_format_fuel(n);
        self.charge_fuel(price)?;
        crate::work::visit(crate::work::Work::Steps, price as usize);
        Ok(number::format(n))
    }

    /// A value as a number, converting numeric strings, as arithmetic does.
    #[inline]
    pub(crate) fn coerce_number(&mut self, value: SlotVal) -> Result<Option<f64>, LuaError> {
        if let Some(n) = value.as_number() {
            return Ok(Some(n));
        }
        if let Some(s) = value.as_string() {
            // Reading a numeric string is work in its length: paid before it is read.
            let length = self.heap.string(s).len();
            self.charge_fuel(luagee_core::fuel::coerce_number(length))?;
            crate::work::visit(crate::work::Work::Bytes, length);
            return Ok(number::parse(self.heap.string(s)));
        }
        Ok(None)
    }

    /// Writes `t[key] = value` with nil/NaN validation, retrying after emergency GC at GC-safe Lua boundaries
    /// while rooting `t`, `key`, and `value` so weak `__newindex` targets cannot be collected mid-write.
    pub(crate) fn raw_set_checked(
        &mut self,
        t: LocalHandle,
        key: SlotVal,
        value: SlotVal,
    ) -> Result<Option<usize>, LuaError> {
        if key.is_nil() {
            return Err(self.error("table index is nil"));
        }
        if key.is_nan() {
            return Err(self.error("table index is NaN"));
        }
        let had_gc = self.heap.has_any_gc;
        let had_weak_v = self.heap.has_any_weak_values;
        let slot = self.retry_oom_roots(&[SlotVal::table(t), key, value], |vm| {
            vm.heap.raw_set_budgeted(t, key, value)
        })?;
        if (!had_gc && self.heap.has_any_gc) || (!had_weak_v && self.heap.has_any_weak_values) {
            self.on_first_gc_or_weak_value();
        }
        Ok(slot)
    }

    /// Environment table of `thread` (`self.globals` for the main thread, or the coroutine's own env).
    #[inline]
    pub(crate) fn thread_env(&self, thread: LocalHandle) -> LocalHandle {
        if thread == self.main {
            self.globals
        } else {
            self.heap.threads.get(thread).env.unwrap_or(self.globals)
        }
    }

    /// Sets the environment table of `thread` behind the collector's write barrier.
    pub(crate) fn set_thread_env(&mut self, thread: LocalHandle, table: LocalHandle) {
        self.heap.barrier(SlotVal::table(table));
        if thread == self.main {
            self.globals = table;
        } else {
            self.heap.threads.get_mut(thread).env = Some(table);
        }
    }

    /// Gives a Lua function a new environment behind the collector's write barrier; false for native functions.
    pub(crate) fn set_function_env(&mut self, function: LocalHandle, table: LocalHandle) -> bool {
        match self.heap.functions.get_mut(function) {
            crate::heap::Function::Lua { env, .. } => *env = table,
            crate::heap::Function::Native { .. } => return false,
        }
        self.heap.barrier(SlotVal::table(table));
        self.frame_cache_epoch = self.frame_cache_epoch.wrapping_add(1);
        true
    }

    /// Advances table iteration after `key` (`SlotVal::Nil` starts at the first live entry), paying 1 fuel
    /// per skipped empty slot before scanning past the remaining budget.
    pub(crate) fn table_next(
        &mut self,
        table: LocalHandle,
        key: SlotVal,
        error_on_invalid: bool,
    ) -> Result<Option<(SlotVal, SlotVal)>, LuaError> {
        // Each empty slot stepped over costs a fuel: the walk stops where the fuel left stops paying for it.
        let affordable = self.heap.fuel.affordable(1);
        let heap = &self.heap;
        match heap
            .table(table)
            .next(key, || heap.key_hash(key), affordable)
        {
            Ok((found, skipped)) => {
                if skipped > 0 {
                    self.charge_fuel(skipped as u64)?;
                }
                Ok(found)
            }
            Err(crate::table::NextError::Unaffordable) => {
                Err(LuaError::Limit(self.heap.fuel.exhaust()))
            }
            Err(crate::table::NextError::InvalidKey) if error_on_invalid => {
                self.charge_fuel(luagee_core::fuel::ERROR_COST)?;
                Err(self.error("invalid key to 'next'"))
            }
            Err(crate::table::NextError::InvalidKey) => Ok(None),
        }
    }
}
