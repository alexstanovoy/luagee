//! Heap-allocated VM continuation frames for resumable metamethods, protected calls (`pcall`/`xpcall`),
//! and resumable standard-library callbacks (`tostring`, `table.sort`, `string.gsub`, `table.foreach`,
//! `table.foreachi`, `table.move`).
//!
//! All state required across a coroutine `yield` / `resume` lives strictly on the thread's heap (`Vm::conts`),
//! never on the native Rust call stack. Every stored GC value is traced by both `Vm::push_roots` and
//! `Vm::trace(SlotVal::Thread)`, and every extra heap allocation is accounted against `Limits::memory`.

use std::sync::Arc;

use crate::heap::{Function, NativeFn, ResumableBuiltin};
use crate::number;
use crate::stdlib::string::{capture_value, compile_pattern_cached, gsub_sync, search_compiled};
use crate::stdlib::table::{
    check_table_nil, get as tbl_get, length as tbl_len, move_control, move_copy_range,
    set as tbl_set, swap as tbl_swap,
};
use crate::value::{LocalHandle, SlotKind, SlotVal};
use crate::{Limit, TableId};
use luagee_core::pattern::AnalyzedPattern;

use super::{Args, CallSite, FRAME_BOUNDARY, FRAME_CONT, FRAME_NATIVE, LuaError, Pending, Vm};

/// Counted bytes per `Continuation` slot in `Vm::conts` / `ThreadState::conts`.
pub(crate) const CONT_BYTES: usize = 64;

const FOREACH_CONT_BYTES: usize = 96;
const FOREACHI_CONT_BYTES: usize = 80;
const TABLE_MOVE_CONT_BYTES: usize = 96;
const SORT_CONT_BYTES: usize = 160;
const GSUB_CONT_BYTES: usize = 192;
const ANALYZED_PATTERN_BYTES: usize = 768;
const SORT_RANGE_BYTES: usize = 16;
const SORT_SAVED_SLOTS: usize = 3;
const MIN_GSUB_CAP: usize = 32;

const _: () = assert!(std::mem::size_of::<Continuation>() <= CONT_BYTES);
const _: () = assert!(std::mem::size_of::<ForeachCont>() <= FOREACH_CONT_BYTES);
const _: () = assert!(std::mem::size_of::<ForeachiCont>() <= FOREACHI_CONT_BYTES);
const _: () = assert!(std::mem::size_of::<TableMoveCont>() <= TABLE_MOVE_CONT_BYTES);
const _: () = assert!(std::mem::size_of::<SortCont>() <= SORT_CONT_BYTES);
const _: () = assert!(std::mem::size_of::<GsubCont>() <= GSUB_CONT_BYTES);
const _: () = assert!(std::mem::size_of::<AnalyzedPattern>() <= ANALYZED_PATTERN_BYTES);

/// Outcome of starting a resumable builtin or dispatching a metamethod from the bytecode loop.
pub(super) enum CallStep {
    /// Completed synchronously; results are placed at the call's target slot.
    Done,
    /// Pushed a Lua frame (or continuation that pushed one); caller loop must `continue 'frame`.
    Frame,
    /// Suspended via direct `coroutine.yield`; caller loop must return `Ok(Exec::Yielded)`.
    Yielded,
}

/// Outcome of driving continuations or returning from a frame.
pub(super) enum ReturnStep {
    /// Continue executing the top Lua frame.
    Continue,
    /// All frames and continuations above `(frame_base, cont_base)` have completed.
    Returned,
    /// Suspended via direct `coroutine.yield`.
    Yielded,
}

/// One suspended or active continuation frame on a thread's continuation stack.
#[derive(Debug)]
pub(crate) struct Continuation {
    /// The `Vm::frames.len()` at which this continuation resumes.
    pub(crate) depth: usize,
    /// Cumulative count of C-continuations in `Vm::conts[0..=i]` (set by `Vm::push_cont`).
    pub(crate) c_cont_prefix: u32,
    /// Cumulative count of call-depth-contributing continuations in `Vm::conts[0..=i]` (set by `Vm::push_cont`).
    pub(crate) depth_cont_prefix: u32,
    pub(crate) kind: ContKind,
}

impl Continuation {
    #[inline(always)]
    pub(crate) const fn new(depth: usize, kind: ContKind) -> Self {
        Self {
            depth,
            c_cont_prefix: 0,
            depth_cont_prefix: 0,
            kind,
        }
    }
}

#[derive(Debug)]
pub(crate) enum ContKind {
    /// `pcall(f, ...)` or `xpcall(f, handler, ...)` waiting on its callee at `slot + 1`.
    Protect {
        slot: usize,
        want: i32,
        handler: SlotVal,
    },
    /// Metamethod returning 1 value stored into `caller.base + dst` (`__add`..`__pow`, `__unm`, `__len`, `__index`).
    MetaAssign {
        top: usize,
        dst: u8,
        /// Optional `(watched_table, key_string)` for `TableReads` missing-read observation on `__index`.
        missing: Option<(TableId, LocalHandle)>,
    },
    /// `Op::SelfField` / `Op::SelfMethod` `__index` returning method into `dst` and saving `receiver` into `dst + 1`.
    MetaSelf {
        top: usize,
        dst: u8,
        receiver: SlotVal,
        missing: Option<(TableId, LocalHandle)>,
    },
    /// `__newindex` metamethod whose return value is discarded.
    MetaDiscard { top: usize },
    /// Comparison metamethod (`__eq`, `__lt`, `__le`, or negated `__lt(b, a)` fallback for `<=`).
    MetaCompare { top: usize, invert: bool },
    /// Multi-operand `Op::Concat` mid-chain waiting on `__concat(R[current], accumulated)`.
    MetaConcat {
        top: usize,
        dst: u8,
        first: u8,
        current: u8,
    },
    /// `table.move` waiting on `__eq(destination, source)` to decide forward vs backward copy direction.
    TableMove(Box<TableMoveCont>),
    /// `table.foreach(t, f)` iteration state.
    TableForeach(Box<ForeachCont>),
    /// `table.foreachi(t, f)` iteration state.
    TableForeachi(Box<ForeachiCont>),
    /// `table.sort(t, comp)` explicit-stack quicksort state machine.
    TableSort(Box<SortCont>),
    /// `string.gsub(s, pat, fn_or_tbl [, n])` resumable substitution state.
    StringGsub(Box<GsubCont>),
}

#[derive(Debug)]
pub(crate) struct TableMoveCont {
    pub(crate) slot: usize,
    pub(crate) want: i32,
    pub(crate) site: CallSite,
    pub(crate) source: LocalHandle,
    pub(crate) destination: LocalHandle,
    pub(crate) first: f64,
    pub(crate) last: f64,
    pub(crate) target: f64,
    pub(crate) call_slot: usize,
}

#[derive(Debug)]
pub(crate) struct ForeachCont {
    pub(crate) slot: usize,
    pub(crate) want: i32,
    pub(crate) from_tail: bool,
    pub(crate) site: CallSite,
    pub(crate) table: LocalHandle,
    pub(crate) func: SlotVal,
    pub(crate) key: SlotVal,
    pub(crate) call_slot: usize,
}

#[derive(Debug)]
pub(crate) struct ForeachiCont {
    pub(crate) slot: usize,
    pub(crate) want: i32,
    pub(crate) from_tail: bool,
    pub(crate) table: LocalHandle,
    pub(crate) func: SlotVal,
    pub(crate) index: i64,
    pub(crate) len: i64,
    pub(crate) call_slot: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SortPhase {
    Start,
    AfterLowHigh,
    AfterMidLow,
    AfterHighMid,
    AfterScanLeft,
    AfterScanRight,
}

#[derive(Debug)]
pub(crate) struct SortCont {
    pub(crate) slot: usize,
    pub(crate) want: i32,
    pub(crate) from_tail: bool,
    pub(crate) site: CallSite,
    pub(crate) table: LocalHandle,
    pub(crate) comparator: SlotVal,
    pub(crate) pivot: SlotVal,
    pub(crate) low: i64,
    pub(crate) high: i64,
    pub(crate) i: i64,
    pub(crate) j: i64,
    pub(crate) phase: SortPhase,
    pub(crate) ranges: Vec<(i64, i64)>,
    pub(crate) ranges_charged: usize,
    pub(crate) call_slot: usize,
}

#[derive(Debug)]
pub(crate) struct GsubCont {
    pub(crate) slot: usize,
    pub(crate) want: i32,
    pub(crate) from_tail: bool,
    pub(crate) site: CallSite,
    pub(crate) source_id: LocalHandle,
    pub(crate) pattern_id: LocalHandle,
    pub(crate) compiled: Option<Arc<AnalyzedPattern>>,
    pub(crate) replacement: SlotVal,
    /// A string key used by a pending replacement lookup, and its watched namespace, if any.
    pub(crate) index_key: Option<(LocalHandle, Option<TableId>)>,
    pub(crate) max: i64,
    pub(crate) anchored: bool,
    pub(crate) pos: usize,
    pub(crate) match_end: usize,
    pub(crate) count: i64,
    pub(crate) out: Vec<u8>,
    pub(crate) out_uncharged: usize,
    pub(crate) out_charged: usize,
    pub(crate) call_slot: usize,
}

impl Continuation {
    pub(crate) fn gc_work(&self) -> usize {
        3 + usize::from(matches!(&self.kind, ContKind::StringGsub(g) if g.index_key.is_some()))
    }

    /// GC-traceable values held inside this continuation. Observed namespaces are weak handles.
    #[inline]
    pub(crate) fn gc_roots(&self) -> [Option<SlotVal>; 4] {
        self.kind.gc_roots()
    }

    /// Extra heap bytes owned by boxed continuation payloads (beyond `CONT_BYTES`).
    #[inline]
    pub(crate) fn extra_bytes(&self) -> usize {
        match &self.kind {
            ContKind::Protect { .. }
            | ContKind::MetaAssign { .. }
            | ContKind::MetaSelf { .. }
            | ContKind::MetaDiscard { .. }
            | ContKind::MetaCompare { .. }
            | ContKind::MetaConcat { .. } => 0,
            ContKind::TableMove(_) => TABLE_MOVE_CONT_BYTES,
            ContKind::TableForeach(_) => FOREACH_CONT_BYTES,
            ContKind::TableForeachi(_) => FOREACHI_CONT_BYTES,
            ContKind::TableSort(s) => SORT_CONT_BYTES + s.ranges_charged,
            ContKind::StringGsub(g) => {
                GSUB_CONT_BYTES
                    + g.out_charged
                    + usize::from(g.compiled.is_some()) * ANALYZED_PATTERN_BYTES
            }
        }
    }

    /// Reports a missing table read if an `__index` continuation is unwound by an error.
    pub(crate) fn report_missing_on_error(&self, vm: &Vm) {
        self.kind.report_missing_on_error(vm);
    }
}

impl ContKind {
    #[inline(always)]
    pub(crate) fn is_c_cont(&self) -> bool {
        matches!(
            self,
            ContKind::Protect { .. }
                | ContKind::TableMove(_)
                | ContKind::TableForeach(_)
                | ContKind::TableForeachi(_)
                | ContKind::TableSort(_)
                | ContKind::StringGsub(_)
        )
    }

    #[inline(always)]
    pub(crate) fn counts_call_depth(&self) -> bool {
        match self {
            ContKind::Protect { .. } => true,
            ContKind::StringGsub(g) => g.from_tail,
            ContKind::TableForeach(f) => f.from_tail,
            ContKind::TableForeachi(f) => f.from_tail,
            ContKind::TableSort(s) => s.from_tail,
            _ => false,
        }
    }

    #[inline(always)]
    pub(crate) fn has_gc_roots(&self) -> bool {
        match self {
            ContKind::MetaAssign { missing, .. } => missing.is_some(),
            ContKind::MetaDiscard { .. }
            | ContKind::MetaCompare { .. }
            | ContKind::MetaConcat { .. } => false,
            _ => true,
        }
    }

    #[inline]
    pub(crate) fn gc_roots(&self) -> [Option<SlotVal>; 4] {
        match self {
            ContKind::Protect { handler, .. } => [Some(*handler), None, None, None],
            ContKind::MetaAssign { missing, .. } => {
                [missing.map(|(_, k)| SlotVal::string(k)), None, None, None]
            }
            ContKind::MetaSelf {
                receiver, missing, ..
            } => [
                Some(*receiver),
                missing.map(|(_, k)| SlotVal::string(k)),
                None,
                None,
            ],
            ContKind::MetaDiscard { .. }
            | ContKind::MetaCompare { .. }
            | ContKind::MetaConcat { .. } => [None, None, None, None],
            ContKind::TableMove(m) => [
                Some(SlotVal::table(m.source)),
                Some(SlotVal::table(m.destination)),
                None,
                None,
            ],
            ContKind::TableForeach(f) => [
                Some(SlotVal::table(f.table)),
                Some(f.func),
                Some(f.key),
                None,
            ],
            ContKind::TableForeachi(f) => [Some(SlotVal::table(f.table)), Some(f.func), None, None],
            ContKind::TableSort(s) => [
                Some(SlotVal::table(s.table)),
                Some(s.comparator),
                Some(s.pivot),
                None,
            ],
            ContKind::StringGsub(g) => [
                Some(SlotVal::string(g.source_id)),
                Some(SlotVal::string(g.pattern_id)),
                Some(g.replacement),
                g.index_key.map(|(key, _)| SlotVal::string(key)),
            ],
        }
    }

    pub(crate) fn report_missing_on_error(&self, vm: &Vm) {
        let missing = match self {
            ContKind::MetaAssign { missing, .. } | ContKind::MetaSelf { missing, .. } => *missing,
            ContKind::StringGsub(g) => g.index_key.and_then(|(key, table)| Some((table?, key))),
            _ => None,
        };
        if let Some((table, key)) = missing {
            vm.report_missing(Some(table), SlotVal::string(key));
        }
    }
}

/// Next action for the iterative continuation trampoline (zero Rust recursion across builtins/metamethods).
enum Trampoline {
    /// Dispatch a callable already staged at `self.stack[slot..slot + 1 + count]`.
    Dispatch {
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
        has_cont: bool,
    },
    /// Drive any continuation waiting on `self.conts[cont_base..]` at `self.frames.len()`, else finish.
    Drive,
}

/// Terminal outcome of [`Vm::run_trampoline`].
enum TrampolineResult {
    /// Completed synchronously within the active caller Lua frame (`self.frames.len() > frame_base`).
    Done,
    /// Pushed a new Lua frame; caller loop must enter it.
    Frame,
    /// Suspended via direct `coroutine.yield`.
    Yielded,
    /// All frames and continuations above `(frame_base, cont_base)` have completed.
    Returned,
}

impl TrampolineResult {
    fn into_call_step(self) -> CallStep {
        match self {
            TrampolineResult::Done | TrampolineResult::Returned => CallStep::Done,
            TrampolineResult::Frame => CallStep::Frame,
            TrampolineResult::Yielded => CallStep::Yielded,
        }
    }

    fn into_return_step(self) -> ReturnStep {
        match self {
            TrampolineResult::Done | TrampolineResult::Frame => ReturnStep::Continue,
            TrampolineResult::Returned => ReturnStep::Returned,
            TrampolineResult::Yielded => ReturnStep::Yielded,
        }
    }
}

impl Vm {
    /// Computes a scratch call slot strictly above both the active Lua frame's registers and `cont_slot`.
    #[inline]
    pub(super) fn scratch_call_slot(&self, cont_slot: usize) -> usize {
        let frame_top = self
            .frames
            .last()
            .map_or(0, |f| f.base + usize::from(f.registers));
        frame_top.max(cont_slot + 1)
    }

    /// Computes a scratch call slot strictly above the active Lua frame's registers (for VM metamethods).
    #[inline]
    pub(super) fn meta_call_slot(&self) -> usize {
        self.frames
            .last()
            .map_or(0, |f| f.base + usize::from(f.registers))
    }

    /// Locates an error raised inside a continuation according to the `CallSite` that invoked the builtin.
    pub(super) fn locate_for_site(&mut self, err: LuaError, site: CallSite) -> LuaError {
        match site {
            CallSite::Call { .. } | CallSite::Meta { .. } => self.locate(err, None),
            CallSite::Tail => self.locate_tail(err),
            CallSite::Native | CallSite::None => self.locate_nowhere(err),
        }
    }

    /// Runs `f` with `self.call_site` and a fresh `Args` serial active for argument validation, restoring both after.
    fn with_builtin_args<T>(
        &mut self,
        slot: usize,
        count: usize,
        site: CallSite,
        f: impl FnOnce(&mut Self, Args) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        let serial = self
            .next_serial
            .checked_add(1)
            .ok_or_else(|| self.error("callback invocation limit exceeded"))?;
        self.next_serial = serial;
        let prev_serial = std::mem::replace(&mut self.active_serial, serial);
        let prev_site = std::mem::replace(&mut self.call_site, site);
        let args = Args {
            owner: self.owner,
            serial,
            base: slot + 1,
            count,
        };
        let res = f(self, args);
        self.call_site = prev_site;
        self.active_serial = prev_serial;
        res
    }

    /// Stages `callee` and `args` at `self.stack[call_slot..call_slot + 1 + args.len()]`.
    fn stage_call(
        &mut self,
        call_slot: usize,
        callee: SlotVal,
        args: &[SlotVal],
    ) -> Result<(), LuaError> {
        let needed = call_slot + 1 + args.len();
        self.reserve_stack_rooted_pair(needed, callee, args)?;
        if self.stack.len() < call_slot {
            self.stack.resize(call_slot, SlotVal::NIL);
        } else {
            self.stack.truncate(call_slot);
        }
        self.stack.push(callee);
        self.stack.extend_from_slice(args);
        Ok(())
    }

    // --- VM metamethod continuation entrypoints --------------------------------------------------------------

    /// Starts a single-call metamethod whose result (1 value, or 0 for `MetaDiscard`) finishes `cont_kind`.
    /// Fast-paths non-yielding native handlers without pushing/popping `self.conts`.
    #[cold]
    #[inline(never)]
    pub(super) fn invoke_metamethod_cont(
        &mut self,
        handler: SlotVal,
        args: &[SlotVal],
        event: &'static str,
        cont_kind: ContKind,
        want: i32,
    ) -> Result<CallStep, LuaError> {
        let call_slot = self.meta_call_slot();
        let site = CallSite::Meta { event };
        let stage_res = if cont_kind.has_gc_roots() {
            let mut cont_roots = [SlotVal::NIL; 4];
            let mut cont_roots_len = 0usize;
            for root in cont_kind.gc_roots().into_iter().flatten() {
                cont_roots[cont_roots_len] = root;
                cont_roots_len += 1;
            }
            let mut vm = self.oom_root_guard(&cont_roots[..cont_roots_len]);
            vm.stage_call(call_slot, handler, args)
                .and_then(|()| vm.callable(call_slot, args.len()))
        } else {
            self.stage_call(call_slot, handler, args)
                .and_then(|()| self.callable(call_slot, args.len()))
        };
        let (function, count) = match stage_res {
            Ok(resolved) => resolved,
            Err(err) => {
                cont_kind.report_missing_on_error(self);
                return Err(err);
            }
        };
        let depth = self.frames.len();
        match self.heap.functions.get(function) {
            Function::Lua { .. } => {
                let missing = match &cont_kind {
                    ContKind::MetaAssign { missing, .. } | ContKind::MetaSelf { missing, .. } => {
                        *missing
                    }
                    _ => None,
                };
                if let Err(err) = self.push_cont(Continuation::new(depth, cont_kind)) {
                    if let Some((table, key)) = missing {
                        self.report_missing(Some(table), SlotVal::string(key));
                    }
                    return Err(err);
                }
                if let Err(err) =
                    self.push_frame(function, call_slot, count, want, FRAME_CONT, Some(event))
                {
                    if let Some(popped) = self.pop_cont() {
                        popped.report_missing_on_error(self);
                    }
                    return Err(err);
                }
                Ok(CallStep::Frame)
            }
            Function::Native {
                function: NativeFn::Resumable(_),
                ..
            } => {
                let missing = match &cont_kind {
                    ContKind::MetaAssign { missing, .. } | ContKind::MetaSelf { missing, .. } => {
                        *missing
                    }
                    _ => None,
                };
                if let Err(err) = self.push_cont(Continuation::new(depth, cont_kind)) {
                    if let Some((table, key)) = missing {
                        self.report_missing(Some(table), SlotVal::string(key));
                    }
                    return Err(err);
                }
                Ok(self
                    .run_trampoline(Trampoline::Dispatch {
                        slot: call_slot,
                        count,
                        want,
                        site,
                        has_cont: true,
                    })?
                    .into_call_step())
            }
            Function::Native { .. } => {
                let produced = match self.call_native(function, call_slot, count, site) {
                    Ok(produced) => produced,
                    Err(err) => {
                        cont_kind.report_missing_on_error(self);
                        return Err(err);
                    }
                };
                if self.yielding {
                    self.yielding = false;
                    let missing = match &cont_kind {
                        ContKind::MetaAssign { missing, .. }
                        | ContKind::MetaSelf { missing, .. } => *missing,
                        _ => None,
                    };
                    if let Err(err) = self.push_cont(Continuation::new(depth, cont_kind)) {
                        if let Some((table, key)) = missing {
                            self.report_missing(Some(table), SlotVal::string(key));
                        }
                        return Err(err);
                    }
                    self.heap.threads.get_mut(self.current).pending = Some(Pending {
                        values: call_slot,
                        slot: call_slot,
                        want,
                    });
                    return Ok(CallStep::Yielded);
                }
                if let Err(err) = self.place_results(call_slot, produced, call_slot, want) {
                    cont_kind.report_missing_on_error(self);
                    return Err(err);
                }
                self.apply_simple_meta_cont(cont_kind)?;
                Ok(CallStep::Done)
            }
        }
    }

    /// Applies a single-shot metamethod continuation (`MetaAssign`, `MetaSelf`, `MetaDiscard`, `MetaCompare`).
    fn apply_simple_meta_cont(&mut self, kind: ContKind) -> Result<(), LuaError> {
        let call_slot = self.meta_call_slot();
        let top = match kind {
            ContKind::MetaAssign { top, dst, missing } => {
                let value = self.stack[call_slot];
                if let Some((table, key)) = missing {
                    if value.is_nil() {
                        self.report_missing(Some(table), SlotVal::string(key));
                    }
                }
                let caller = *self.frames.last().expect("caller frame");
                self.stack[caller.base + usize::from(dst)] = value;
                top
            }
            ContKind::MetaSelf {
                top,
                dst,
                receiver,
                missing,
            } => {
                let method = self.stack[call_slot];
                if let Some((table, key)) = missing {
                    if method.is_nil() {
                        self.report_missing(Some(table), SlotVal::string(key));
                    }
                }
                let caller = *self.frames.last().expect("caller frame");
                self.stack[caller.base + usize::from(dst) + 1] = receiver;
                self.stack[caller.base + usize::from(dst)] = method;
                top
            }
            ContKind::MetaDiscard { top } => top,
            ContKind::MetaCompare { top, invert } => {
                let mut truth = self.stack[call_slot].is_truthy();
                if invert {
                    truth = !truth;
                }
                let caller = *self.frames.last().expect("caller frame");
                let (b, c, clear, new_pc) = {
                    let proto = self.frame_proto(caller.function);
                    let (b, c, expect, clear) = proto.decode_compare(caller.pc);
                    let new_pc = Self::follow_jump(&proto.code, caller.pc, truth == expect);
                    (b, c, clear, new_pc)
                };
                if clear & 1 != 0 {
                    self.stack[caller.base + usize::from(b.0)] = SlotVal::NIL;
                }
                if clear & 2 != 0 {
                    self.stack[caller.base + usize::from(c.0)] = SlotVal::NIL;
                }
                self.frames.last_mut().expect("caller frame").pc = new_pc;
                top
            }
            _ => unreachable!("not a simple meta continuation"),
        };
        self.stack.truncate(call_slot);
        self.top = top;
        Ok(())
    }

    /// Runs `Op::Concat { a: dst, first, last }` from `(current, accumulated)`, pushing `MetaConcat` whenever
    /// `__concat` is needed and driving via the iterative continuation trampoline.
    #[cold]
    #[inline(never)]
    pub(super) fn concat_step_cont(
        &mut self,
        dst: u8,
        first: u8,
        current: u8,
        accumulated: SlotVal,
    ) -> Result<CallStep, LuaError> {
        let next = self.step_concat(dst, first, current, accumulated, self.top)?;
        Ok(self.run_trampoline(next)?.into_call_step())
    }

    #[cold]
    #[inline(never)]
    fn step_concat(
        &mut self,
        dst: u8,
        first: u8,
        mut current: u8,
        mut accumulated: SlotVal,
        top: usize,
    ) -> Result<Trampoline, LuaError> {
        let caller = *self.frames.last().expect("caller frame");
        let base = caller.base;
        let call_slot = self.meta_call_slot();
        let stringy = |v: SlotVal| v.is_string() || v.is_number();
        while current > first {
            let left = self.stack[base + usize::from(current - 1)];
            if stringy(left) && stringy(accumulated) {
                let mut start = current - 1;
                while start > first && stringy(self.stack[base + usize::from(start - 1)]) {
                    start -= 1;
                }
                let start_slot = base + usize::from(start);
                let end_slot = base + usize::from(current);
                self.charge_fuel(luagee_core::fuel::STRING_COST)?;
                accumulated = {
                    let mut vm = self.oom_root_guard(&[accumulated]);
                    let mut total_len = 0usize;
                    let mut num_buf = [0u8; 24];
                    for j in start_slot..end_slot {
                        match vm.stack[j].decode() {
                            SlotKind::String(s) => {
                                total_len = total_len.saturating_add(vm.heap.string(s).len());
                            }
                            SlotKind::Number(n) => {
                                if let Some(digits) = number::format_int_bytes(n, &mut num_buf) {
                                    total_len = total_len.saturating_add(digits.len());
                                } else {
                                    let text = vm.format_number(n)?;
                                    total_len = total_len.saturating_add(text.len());
                                }
                            }
                            _ => {}
                        }
                    }
                    match accumulated.decode() {
                        SlotKind::String(s) => {
                            total_len = total_len.saturating_add(vm.heap.string(s).len());
                        }
                        SlotKind::Number(n) => {
                            if let Some(digits) = number::format_int_bytes(n, &mut num_buf) {
                                total_len = total_len.saturating_add(digits.len());
                            } else {
                                let text = vm.format_number(n)?;
                                total_len = total_len.saturating_add(text.len());
                            }
                        }
                        _ => {}
                    }
                    if total_len > vm.limits.string_length {
                        return Err(vm.string_overflow());
                    }
                    vm.with_buf(|vm, buf| {
                        buf.reserve_exact(vm, total_len)?;
                        let append = |vm: &mut Vm, buf: &mut crate::vm::VmBuf, v: SlotVal| match v
                            .decode()
                        {
                            SlotKind::String(_) => {
                                let _ = buf.extend_value(vm, v)?;
                                Ok(())
                            }
                            SlotKind::Number(n) => {
                                let mut digits_buf = [0u8; 24];
                                if let Some(digits) = number::format_int_bytes(n, &mut digits_buf) {
                                    buf.extend(vm, digits)
                                } else {
                                    let text = number::format(n);
                                    buf.extend(vm, text.as_bytes())
                                }
                            }
                            _ => Ok(()),
                        };
                        for j in start_slot..end_slot {
                            let v = vm.stack[j];
                            append(vm, buf, v)?;
                        }
                        append(vm, buf, accumulated)?;
                        vm.intern_string_value(buf.as_slice())
                    })?
                };
                current = start;
            } else {
                let mut handler = self.metamethod(left, self.names.concat);
                if handler.is_nil() {
                    handler = self.metamethod(accumulated, self.names.concat);
                }
                if handler.is_nil() {
                    let (culprit_reg, value) = if stringy(left) {
                        (current, accumulated)
                    } else {
                        (current - 1, left)
                    };
                    let err = self.error(format!(
                        "attempt to concatenate a {} value",
                        value.type_name()
                    ));
                    let proto = self.frame_proto(caller.function).clone();
                    let err = self.name_error(err, &proto, caller.pc - 1, culprit_reg);
                    return Err(self.locate(err, Some(caller.pc)));
                }
                let next_current = current - 1;
                let depth = self.frames.len();
                {
                    let mut vm = self.oom_root_guard(&[handler, left, accumulated]);
                    vm.push_cont(Continuation::new(
                        depth,
                        ContKind::MetaConcat {
                            top,
                            dst,
                            first,
                            current: next_current,
                        },
                    ))?;
                    vm.stage_call(call_slot, handler, &[left, accumulated])?;
                }
                return Ok(Trampoline::Dispatch {
                    slot: call_slot,
                    count: 2,
                    want: 1,
                    site: CallSite::Meta { event: "__concat" },
                    has_cont: true,
                });
            }
        }
        self.stack[base + usize::from(dst)] = accumulated;
        self.stack.truncate(call_slot);
        self.top = top;
        Ok(Trampoline::Drive)
    }

    // --- Resumable stdlib builtins ---------------------------------------------------------------------------

    /// Starts one of the resumable stdlib builtins (`pcall`, `xpcall`, `tostring`, `table.sort`, `string.gsub`,
    /// `table.foreach`, `table.foreachi`, `table.move`) staged at `self.stack[slot..slot + 1 + count]`,
    /// running the iterative continuation trampoline with zero Rust recursion.
    #[inline(never)]
    pub(super) fn start_resumable_builtin(
        &mut self,
        builtin: ResumableBuiltin,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
    ) -> Result<CallStep, LuaError> {
        let next = self.begin_resumable_builtin(builtin, slot, count, want, site, false)?;
        Ok(self.run_trampoline(next)?.into_call_step())
    }

    /// Starts a resumable builtin in tail position after the caller Lua frame has already been popped,
    /// returning a [`ReturnStep`] so top-level or boundary tail calls return cleanly without leaving a frame.
    #[inline(never)]
    pub(super) fn start_resumable_builtin_tail(
        &mut self,
        builtin: ResumableBuiltin,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
    ) -> Result<ReturnStep, LuaError> {
        let next = self.begin_resumable_builtin(builtin, slot, count, want, site, true)?;
        Ok(self.run_trampoline(next)?.into_return_step())
    }

    #[inline(never)]
    fn begin_resumable_builtin(
        &mut self,
        builtin: ResumableBuiltin,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
        from_tail: bool,
    ) -> Result<Trampoline, LuaError> {
        self.stack.truncate(slot + 1 + count);
        let conts_before = self.conts.len();
        let result = match builtin {
            ResumableBuiltin::Pcall => self.start_protected(slot, count, want, site, false),
            ResumableBuiltin::Xpcall => self.start_protected(slot, count, want, site, true),
            ResumableBuiltin::Tostring => self.start_tostring(slot, count, want, site),
            ResumableBuiltin::TableMove => self.start_table_move(slot, count, want, site),
            ResumableBuiltin::TableForeach => {
                self.start_table_foreach(slot, count, want, site, from_tail)
            }
            ResumableBuiltin::TableForeachi => {
                self.start_table_foreachi(slot, count, want, site, from_tail)
            }
            ResumableBuiltin::TableSort => {
                self.start_table_sort(slot, count, want, site, from_tail)
            }
            ResumableBuiltin::StringGsub => {
                self.start_string_gsub(slot, count, want, site, from_tail)
            }
        };
        if matches!(result, Err(LuaError::Runtime(_))) && self.conts.len() == conts_before {
            self.err_native_c_frames = self
                .err_native_c_frames
                .max(self.native_c_frames.saturating_add(1));
        }
        result
    }

    #[inline(never)]
    fn start_protected(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
        xpcall: bool,
    ) -> Result<Trampoline, LuaError> {
        let handler = if xpcall {
            self.with_builtin_args(slot, count, site, |vm, args| {
                vm.check_any_slot(args, 0)?;
                vm.check_callback(args, 1)
            })?;
            let shifted = count.saturating_sub(2);
            self.charge_fuel(1 + luagee_core::fuel::copy_values(shifted))?;
            crate::work::visit(crate::work::Work::Steps, shifted);
            self.stack.remove(slot + 2)
        } else {
            self.with_builtin_args(slot, count, site, |vm, args| vm.check_any_slot(args, 0))?;
            self.charge_fuel(1)?;
            SlotVal::NIL
        };
        let needed = if xpcall { 2 } else { 1 };
        let inner_count = count - needed;
        let inner_want = if want < 0 { -1 } else { (want - 1).max(0) };
        let depth = self.frames.len();
        self.push_cont(Continuation::new(
            depth,
            ContKind::Protect {
                slot,
                want,
                handler,
            },
        ))?;
        Ok(Trampoline::Dispatch {
            slot: slot + 1,
            count: inner_count,
            want: inner_want,
            site: CallSite::Native,
            has_cont: true,
        })
    }

    fn check_callback(&mut self, args: Args, index: usize) -> Result<SlotVal, LuaError> {
        let value = self.arg_slot(args, index);
        if !value.is_function() {
            return Err(self.arg_type_error(args, index, "function"));
        }
        Ok(value)
    }

    #[inline(never)]
    fn start_tostring(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
    ) -> Result<Trampoline, LuaError> {
        let value =
            self.with_builtin_args(slot, count, site, |vm, args| vm.check_any_slot(args, 0))?;
        if !value.is_string() {
            let handler = self.metamethod(value, self.names.tostring);
            if !handler.is_nil() {
                self.charge_fuel(1)?;
                let has_cont = self.conts.len() > self.exec_cont_base
                    && self
                        .conts
                        .last()
                        .is_some_and(|c| c.depth == self.frames.len());
                self.reserve_stack_rooted(slot + 2, &[handler, value])?;
                self.stack.truncate(slot);
                self.stack.push(handler);
                self.stack.push(value);
                let (_, resolved_count) = self
                    .callable(slot, 1)
                    .map_err(|e| self.locate_for_site(e, site))?;
                return Ok(Trampoline::Dispatch {
                    slot,
                    count: resolved_count,
                    want,
                    site: CallSite::Native,
                    has_cont,
                });
            }
        }
        let shown = self.display_raw_value(value)?;
        self.finish_builtin_results(slot, &[shown], want)?;
        Ok(Trampoline::Drive)
    }

    #[inline(never)]
    fn start_table_move(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
    ) -> Result<Trampoline, LuaError> {
        let (source, first, last, target, destination) =
            self.with_builtin_args(slot, count, site, |vm, args| {
                let source = check_table_nil(vm, args)?;
                let first = move_control(vm, args, 1)?;
                let last = move_control(vm, args, 2)?;
                let target = move_control(vm, args, 3)?;
                let destination = if vm.arg_slot(args, 4).is_nil() {
                    source
                } else {
                    vm.check_table_local(args, 4)?
                };
                Ok((source, first, last, target, destination))
            })?;
        if last >= first {
            if luagee_core::table::move_needs_overlap_check(first, last, target) {
                if destination == source {
                    move_copy_range(self, source, destination, first, last, target, true)?;
                } else {
                    let eq_handler = self.metamethod(SlotVal::table(destination), self.names.eq);
                    if !eq_handler.is_nil()
                        && eq_handler == self.metamethod(SlotVal::table(source), self.names.eq)
                    {
                        let call_slot = self.scratch_call_slot(slot);
                        let cont = Box::new(TableMoveCont {
                            slot,
                            want,
                            site,
                            source,
                            destination,
                            first,
                            last,
                            target,
                            call_slot,
                        });
                        let depth = self.frames.len();
                        {
                            let mut vm = self.oom_root_guard(&[eq_handler]);
                            vm.push_cont(Continuation::new(depth, ContKind::TableMove(cont)))?;
                            vm.stage_call(
                                call_slot,
                                eq_handler,
                                &[SlotVal::table(destination), SlotVal::table(source)],
                            )?;
                        }
                        return Ok(Trampoline::Dispatch {
                            slot: call_slot,
                            count: 2,
                            want: 1,
                            site: CallSite::Native,
                            has_cont: true,
                        });
                    }
                    move_copy_range(self, source, destination, first, last, target, false)?;
                }
            } else {
                move_copy_range(self, source, destination, first, last, target, false)?;
            }
        }
        self.finish_builtin_results(slot, &[SlotVal::table(destination)], want)?;
        Ok(Trampoline::Drive)
    }

    #[inline(never)]
    fn finish_table_move_cont(&mut self) -> Result<Trampoline, LuaError> {
        let Some(Continuation {
            kind: ContKind::TableMove(m),
            ..
        }) = self.pop_cont()
        else {
            unreachable!("expected TableMove continuation")
        };
        let backward = self.stack[m.call_slot].is_truthy();
        let copy_res = move_copy_range(
            self,
            m.source,
            m.destination,
            m.first,
            m.last,
            m.target,
            backward,
        );
        if matches!(copy_res, Err(LuaError::Runtime(_))) {
            self.err_native_c_frames = self
                .err_native_c_frames
                .max(self.native_c_frames.saturating_add(1));
        }
        copy_res.map_err(|e| self.locate_for_site(e, m.site))?;
        self.finish_builtin_results(m.slot, &[SlotVal::table(m.destination)], m.want)?;
        Ok(Trampoline::Drive)
    }

    #[inline(never)]
    fn start_table_foreach(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
        from_tail: bool,
    ) -> Result<Trampoline, LuaError> {
        let (table, func) = self.with_builtin_args(slot, count, site, |vm, args| {
            let table = vm.check_table_local(args, 0)?;
            let func = vm.check_callback(args, 1)?;
            Ok((table, func))
        })?;
        let call_slot = self.scratch_call_slot(slot);
        let cont = Box::new(ForeachCont {
            slot,
            want,
            from_tail,
            site,
            table,
            func,
            key: SlotVal::NIL,
            call_slot,
        });
        self.push_cont(Continuation::new(
            self.frames.len(),
            ContKind::TableForeach(cont),
        ))?;
        self.step_foreach(false)
    }

    #[inline(never)]
    fn step_foreach(&mut self, has_result: bool) -> Result<Trampoline, LuaError> {
        let (slot, want, site, table, func, key, call_slot) = match self.conts.last() {
            Some(Continuation {
                kind: ContKind::TableForeach(f),
                ..
            }) => (f.slot, f.want, f.site, f.table, f.func, f.key, f.call_slot),
            _ => unreachable!("expected TableForeach continuation"),
        };
        if has_result {
            let result = self.stack[call_slot];
            if !result.is_nil() {
                let _ = self.pop_cont();
                self.finish_builtin_results(slot, &[result], want)?;
                return Ok(Trampoline::Drive);
            }
        }
        self.charge_fuel(1)?;
        crate::work::visit(crate::work::Work::Steps, 1);
        let Some((k, v)) = self
            .table_next(table, key, false)
            .map_err(|e| self.locate_for_site(e, site))?
        else {
            let _ = self.pop_cont();
            self.finish_builtin_results(slot, &[], want)?;
            return Ok(Trampoline::Drive);
        };
        // Keep `k` rooted inside the continuation across the callback.
        self.heap.barrier(k);
        if let Some(Continuation {
            kind: ContKind::TableForeach(f),
            ..
        }) = self.conts.last_mut()
        {
            f.key = k;
        }
        self.stage_call(call_slot, func, &[k, v])?;
        Ok(Trampoline::Dispatch {
            slot: call_slot,
            count: 2,
            want: 1,
            site: CallSite::Native,
            has_cont: true,
        })
    }

    #[inline(never)]
    fn start_table_foreachi(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
        from_tail: bool,
    ) -> Result<Trampoline, LuaError> {
        let (table, func) = self.with_builtin_args(slot, count, site, |vm, args| {
            let table = vm.check_table_local(args, 0)?;
            let func = vm.check_callback(args, 1)?;
            Ok((table, func))
        })?;
        let len = tbl_len(self, table);
        if len < 1 {
            self.finish_builtin_results(slot, &[], want)?;
            return Ok(Trampoline::Drive);
        }
        let call_slot = self.scratch_call_slot(slot);
        let cont = Box::new(ForeachiCont {
            slot,
            want,
            from_tail,
            table,
            func,
            index: 1,
            len,
            call_slot,
        });
        self.push_cont(Continuation::new(
            self.frames.len(),
            ContKind::TableForeachi(cont),
        ))?;
        self.step_foreachi(false)
    }

    #[inline(never)]
    fn step_foreachi(&mut self, has_result: bool) -> Result<Trampoline, LuaError> {
        let (slot, want, table, func, index, len, call_slot) = match self.conts.last() {
            Some(Continuation {
                kind: ContKind::TableForeachi(f),
                ..
            }) => (f.slot, f.want, f.table, f.func, f.index, f.len, f.call_slot),
            _ => unreachable!("expected TableForeachi continuation"),
        };
        if has_result {
            let result = self.stack[call_slot];
            if !result.is_nil() {
                let _ = self.pop_cont();
                self.finish_builtin_results(slot, &[result], want)?;
                return Ok(Trampoline::Drive);
            }
        }
        if index > len {
            let _ = self.pop_cont();
            self.finish_builtin_results(slot, &[], want)?;
            return Ok(Trampoline::Drive);
        }
        self.charge_fuel(1)?;
        crate::work::visit(crate::work::Work::Steps, 1);
        let value = tbl_get(self, table, index);
        if let Some(Continuation {
            kind: ContKind::TableForeachi(f),
            ..
        }) = self.conts.last_mut()
        {
            f.index = index + 1;
        }
        self.stage_call(call_slot, func, &[SlotVal::number(index as f64), value])?;
        Ok(Trampoline::Dispatch {
            slot: call_slot,
            count: 2,
            want: 1,
            site: CallSite::Native,
            has_cont: true,
        })
    }

    // --- Resumable `table.sort` ------------------------------------------------------------------------------

    #[inline(never)]
    fn start_table_sort(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
        from_tail: bool,
    ) -> Result<Trampoline, LuaError> {
        let (table, comparator) = self.with_builtin_args(slot, count, site, |vm, args| {
            let table = vm.check_table_local(args, 0)?;
            let comparator = vm.arg_slot(args, 1);
            if !(comparator.is_nil() || comparator.is_function()) {
                return Err(vm.arg_type_error(args, 1, "function"));
            }
            Ok((table, comparator))
        })?;
        let n = tbl_len(self, table);
        if n < 2 {
            self.finish_builtin_results(slot, &[], want)?;
            return Ok(Trampoline::Drive);
        }
        // Fast path: default `<` comparator with no metamethods stays completely allocation-free,
        // spilling seamlessly to `SortCont` only if an element triggers `__lt`.
        if comparator.is_nil() {
            if let Some(mut spilled) = self.sort_default_fast(slot, want, site, table, n)? {
                spilled.cont.from_tail = from_tail;
                let scan_left = match spilled.cont.phase {
                    SortPhase::AfterScanRight => tbl_get(self, table, spilled.cont.i),
                    _ => SlotVal::NIL,
                };
                let call_slot = spilled.call_slot;
                let handler = spilled.handler;
                let lhs = spilled.lhs;
                let rhs = spilled.rhs;
                let mut vm = self.oom_root_guard(&[handler, lhs, rhs, scan_left]);
                let depth = vm.frames.len();
                vm.push_cont(Continuation::new(depth, ContKind::TableSort(spilled.cont)))?;
                vm.save_sort_operands(call_slot, lhs, rhs)?;
                vm.stack[call_slot - 1] = scan_left;
                vm.stage_call(call_slot, handler, &[lhs, rhs])?;
                return Ok(Trampoline::Dispatch {
                    slot: call_slot,
                    count: 2,
                    want: 1,
                    site: CallSite::Native,
                    has_cont: true,
                });
            }
            self.finish_builtin_results(slot, &[], want)?;
            return Ok(Trampoline::Drive);
        }
        let call_slot = self.scratch_call_slot(slot) + SORT_SAVED_SLOTS;
        let cont = Box::new(SortCont {
            slot,
            want,
            from_tail,
            site,
            table,
            comparator,
            pivot: SlotVal::NIL,
            low: 1,
            high: n,
            i: 0,
            j: 0,
            phase: SortPhase::Start,
            ranges: Vec::new(),
            ranges_charged: 0,
            call_slot,
        });
        self.push_cont(Continuation::new(
            self.frames.len(),
            ContKind::TableSort(cont),
        ))?;
        self.step_sort(false)
    }

    /// Evaluates pure primitive `a < b` (numbers/strings) without Lua calls, returning `Ok(Some(bool))` on fast path,
    /// `Ok(None)` when a `__lt` metamethod handler exists, or `Err(compare_error)` when incomparable.
    fn sort_primitive_lt(
        &mut self,
        a: SlotVal,
        b: SlotVal,
    ) -> Result<Result<bool, SlotVal>, LuaError> {
        self.charge_fuel(1)?;
        if a.is_number() && b.is_number() {
            return Ok(Ok(a.as_f64_unchecked() < b.as_f64_unchecked()));
        }
        if let (Some(x), Some(y)) = (a.as_string(), b.as_string()) {
            let len = self.heap.string(x).len().min(self.heap.string(y).len());
            self.charge_fuel(len as u64 / 16)?;
            return Ok(Ok(self.heap.string(x) < self.heap.string(y)));
        }
        let handler = self.order_handler(a, b, self.names.lt);
        if handler.is_nil() {
            Err(self.compare_error(a, b))
        } else {
            Ok(Err(handler))
        }
    }

    /// Allocation-free fast path for `table.sort(t)` without a custom comparator.
    /// Returns `Ok(None)` when sorting finishes synchronously, or `Ok(Some(SpilledSort))` on the first `__lt` call.
    #[inline(never)]
    fn sort_default_fast(
        &mut self,
        slot: usize,
        want: i32,
        site: CallSite,
        table: LocalHandle,
        n: i64,
    ) -> Result<Option<SpilledSort>, LuaError> {
        let mut ranges: Vec<(i64, i64)> = Vec::new();
        let (mut low, mut high) = (1i64, n);
        let call_slot = self.scratch_call_slot(slot) + SORT_SAVED_SLOTS;
        let make_spill = |low: i64,
                          high: i64,
                          i: i64,
                          j: i64,
                          pivot: SlotVal,
                          phase: SortPhase,
                          ranges: Vec<(i64, i64)>,
                          handler: SlotVal,
                          lhs: SlotVal,
                          rhs: SlotVal| {
            let det_cap = if ranges.is_empty() {
                0
            } else {
                ranges.len().next_power_of_two().max(8)
            };
            let ranges_charged = det_cap.saturating_mul(SORT_RANGE_BYTES);
            SpilledSort {
                cont: Box::new(SortCont {
                    slot,
                    want,
                    from_tail: false,
                    site,
                    table,
                    comparator: SlotVal::NIL,
                    pivot,
                    low,
                    high,
                    i,
                    j,
                    phase,
                    ranges,
                    ranges_charged,
                    call_slot,
                }),
                handler,
                lhs,
                rhs,
                call_slot,
            }
        };
        loop {
            while low >= high {
                let Some((l, h)) = ranges.pop() else {
                    return Ok(None);
                };
                low = l;
                high = h;
            }
            let (a, b) = (tbl_get(self, table, low), tbl_get(self, table, high));
            match self
                .sort_primitive_lt(b, a)
                .map_err(|e| self.locate_for_site(e, site))?
            {
                Ok(true) => tbl_swap(self, table, low, high)?,
                Ok(false) => {}
                Err(handler) => {
                    return Ok(Some(make_spill(
                        low,
                        high,
                        0,
                        0,
                        SlotVal::NIL,
                        SortPhase::AfterLowHigh,
                        ranges,
                        handler,
                        b,
                        a,
                    )));
                }
            }
            if high - low == 1 {
                low = high;
                continue;
            }
            let middle = (low + high) / 2;
            let (mval, lval) = (tbl_get(self, table, middle), tbl_get(self, table, low));
            match self
                .sort_primitive_lt(mval, lval)
                .map_err(|e| self.locate_for_site(e, site))?
            {
                Ok(true) => tbl_swap(self, table, middle, low)?,
                Ok(false) => {
                    let (hval, mval) = (tbl_get(self, table, high), tbl_get(self, table, middle));
                    match self
                        .sort_primitive_lt(hval, mval)
                        .map_err(|e| self.locate_for_site(e, site))?
                    {
                        Ok(true) => tbl_swap(self, table, middle, high)?,
                        Ok(false) => {}
                        Err(handler) => {
                            return Ok(Some(make_spill(
                                low,
                                high,
                                0,
                                0,
                                SlotVal::NIL,
                                SortPhase::AfterHighMid,
                                ranges,
                                handler,
                                hval,
                                mval,
                            )));
                        }
                    }
                }
                Err(handler) => {
                    return Ok(Some(make_spill(
                        low,
                        high,
                        0,
                        0,
                        SlotVal::NIL,
                        SortPhase::AfterMidLow,
                        ranges,
                        handler,
                        mval,
                        lval,
                    )));
                }
            }
            if high - low == 2 {
                low = high;
                continue;
            }
            let pivot = tbl_get(self, table, middle);
            let mut vm = self.oom_root_guard(&[pivot]);
            tbl_swap(&mut vm, table, middle, high - 1)?;
            let (mut i, mut j) = (low, high - 1);
            loop {
                i += 1;
                loop {
                    let v = tbl_get(&vm, table, i);
                    match vm
                        .sort_primitive_lt(v, pivot)
                        .map_err(|e| vm.locate_for_site(e, site))?
                    {
                        Ok(true) => {
                            if i >= high {
                                let err = vm.error("invalid order function for sorting");
                                return Err(vm.locate_for_site(err, site));
                            }
                            i += 1;
                        }
                        Ok(false) => break,
                        Err(handler) => {
                            return Ok(Some(make_spill(
                                low,
                                high,
                                i,
                                j,
                                pivot,
                                SortPhase::AfterScanLeft,
                                ranges,
                                handler,
                                v,
                                pivot,
                            )));
                        }
                    }
                }
                j -= 1;
                loop {
                    let v = tbl_get(&vm, table, j);
                    match vm
                        .sort_primitive_lt(pivot, v)
                        .map_err(|e| vm.locate_for_site(e, site))?
                    {
                        Ok(true) => {
                            if j <= low {
                                let err = vm.error("invalid order function for sorting");
                                return Err(vm.locate_for_site(err, site));
                            }
                            j -= 1;
                        }
                        Ok(false) => break,
                        Err(handler) => {
                            return Ok(Some(make_spill(
                                low,
                                high,
                                i,
                                j,
                                pivot,
                                SortPhase::AfterScanRight,
                                ranges,
                                handler,
                                pivot,
                                v,
                            )));
                        }
                    }
                }
                if j < i {
                    break;
                }
                tbl_swap(&mut vm, table, i, j)?;
            }
            tbl_swap(&mut vm, table, high - 1, i)?;
            if i - low < high - i {
                ranges.push((i + 1, high));
                high = i - 1;
            } else {
                ranges.push((low, i - 1));
                low = i + 1;
            }
        }
    }

    fn sort_push_range(&mut self, low: i64, high: i64) -> Result<(), LuaError> {
        let need_grow = match self.conts.last() {
            Some(Continuation {
                kind: ContKind::TableSort(s),
                ..
            }) => {
                let charged_slots = s.ranges_charged / SORT_RANGE_BYTES;
                if s.ranges.len() >= charged_slots || s.ranges.len() == s.ranges.capacity() {
                    let new_cap = charged_slots.max(s.ranges.len()).saturating_mul(2).max(8);
                    let new_bytes = new_cap
                        .checked_mul(SORT_RANGE_BYTES)
                        .ok_or(LuaError::Limit(Limit::Memory))?;
                    let delta = new_bytes.saturating_sub(s.ranges_charged);
                    Some((new_cap, new_bytes, delta))
                } else {
                    None
                }
            }
            _ => unreachable!("expected TableSort continuation"),
        };
        if let Some((new_cap, new_bytes, delta)) = need_grow {
            self.charge_cont_extra(delta)?;
            if let Some(Continuation {
                kind: ContKind::TableSort(s),
                ..
            }) = self.conts.last_mut()
            {
                if new_cap > s.ranges.capacity() {
                    s.ranges.reserve_exact(new_cap - s.ranges.len());
                }
                s.ranges_charged = new_bytes;
            }
        }
        if let Some(Continuation {
            kind: ContKind::TableSort(s),
            ..
        }) = self.conts.last_mut()
        {
            s.ranges.push((low, high));
        }
        Ok(())
    }

    fn save_sort_operands(
        &mut self,
        call_slot: usize,
        left: SlotVal,
        right: SlotVal,
    ) -> Result<(), LuaError> {
        // The callback may mutate the table and reuse its own argument registers.
        self.reserve_stack_rooted(call_slot, &[left, right])?;
        if self.stack.len() < call_slot {
            self.stack.resize(call_slot, SlotVal::NIL);
        } else {
            self.stack.truncate(call_slot);
        }
        self.stack[call_slot - 3] = left;
        self.stack[call_slot - 2] = right;
        Ok(())
    }

    #[inline(never)]
    fn step_sort(&mut self, mut has_result: bool) -> Result<Trampoline, LuaError> {
        loop {
            let (
                slot,
                want,
                site,
                table,
                comparator,
                mut pivot,
                mut low,
                mut high,
                mut i,
                mut j,
                phase,
                call_slot,
            ) = match self.conts.last() {
                Some(Continuation {
                    kind: ContKind::TableSort(s),
                    ..
                }) => (
                    s.slot,
                    s.want,
                    s.site,
                    s.table,
                    s.comparator,
                    s.pivot,
                    s.low,
                    s.high,
                    s.i,
                    s.j,
                    s.phase,
                    s.call_slot,
                ),
                _ => unreachable!("expected TableSort continuation"),
            };
            let (cmp_res, left, right) = if has_result {
                has_result = false;
                (
                    self.stack[call_slot].is_truthy(),
                    self.stack[call_slot - 3],
                    self.stack[call_slot - 2],
                )
            } else {
                (false, SlotVal::NIL, SlotVal::NIL)
            };

            let mut enter_partition = false;
            let next_cmp: Option<(SortPhase, SlotVal, SlotVal)> = match phase {
                SortPhase::Start => {
                    while low >= high {
                        let popped = match self.conts.last_mut() {
                            Some(Continuation {
                                kind: ContKind::TableSort(s),
                                ..
                            }) => s.ranges.pop(),
                            _ => unreachable!(),
                        };
                        let Some((l, h)) = popped else {
                            let _ = self.pop_cont();
                            self.finish_builtin_results(slot, &[], want)?;
                            return Ok(Trampoline::Drive);
                        };
                        low = l;
                        high = h;
                    }
                    let (a, b) = (tbl_get(self, table, low), tbl_get(self, table, high));
                    Some((SortPhase::AfterLowHigh, b, a))
                }
                SortPhase::AfterLowHigh => {
                    if cmp_res {
                        let mut vm = self.oom_root_guard(&[SlotVal::table(table), left, right]);
                        tbl_set(&mut vm, table, low, left)?;
                        tbl_set(&mut vm, table, high, right)?;
                    }
                    if high - low == 1 {
                        low = high;
                        None
                    } else {
                        let middle = (low + high) / 2;
                        let (a, b) = (tbl_get(self, table, middle), tbl_get(self, table, low));
                        Some((SortPhase::AfterMidLow, a, b))
                    }
                }
                SortPhase::AfterMidLow => {
                    let middle = (low + high) / 2;
                    if cmp_res {
                        let mut vm = self.oom_root_guard(&[SlotVal::table(table), left, right]);
                        tbl_set(&mut vm, table, middle, right)?;
                        tbl_set(&mut vm, table, low, left)?;
                        enter_partition = true;
                        None
                    } else {
                        Some((SortPhase::AfterHighMid, tbl_get(self, table, high), left))
                    }
                }
                SortPhase::AfterHighMid => {
                    let middle = (low + high) / 2;
                    if cmp_res {
                        let mut vm = self.oom_root_guard(&[SlotVal::table(table), left, right]);
                        tbl_set(&mut vm, table, middle, left)?;
                        tbl_set(&mut vm, table, high, right)?;
                    }
                    enter_partition = true;
                    None
                }
                SortPhase::AfterScanLeft => {
                    if cmp_res {
                        if i >= high {
                            let err = self.error("invalid order function for sorting");
                            return Err(self.locate_for_site(err, site));
                        }
                        i += 1;
                        let v = tbl_get(self, table, i);
                        Some((SortPhase::AfterScanLeft, v, pivot))
                    } else {
                        self.stack[call_slot - 1] = left;
                        j -= 1;
                        let v = tbl_get(self, table, j);
                        Some((SortPhase::AfterScanRight, pivot, v))
                    }
                }
                SortPhase::AfterScanRight => {
                    if cmp_res {
                        if j <= low {
                            let err = self.error("invalid order function for sorting");
                            return Err(self.locate_for_site(err, site));
                        }
                        j -= 1;
                        let v = tbl_get(self, table, j);
                        Some((SortPhase::AfterScanRight, pivot, v))
                    } else if j < i {
                        self.stack[call_slot - 1] = SlotVal::NIL;
                        tbl_swap(self, table, high - 1, i)?;
                        if i - low < high - i {
                            self.sort_push_range(i + 1, high)?;
                            high = i - 1;
                        } else {
                            self.sort_push_range(low, i - 1)?;
                            low = i + 1;
                        }
                        None
                    } else {
                        let scanned_left = self.stack[call_slot - 1];
                        self.stack[call_slot - 1] = SlotVal::NIL;
                        {
                            let mut vm =
                                self.oom_root_guard(&[SlotVal::table(table), right, scanned_left]);
                            tbl_set(&mut vm, table, i, right)?;
                            tbl_set(&mut vm, table, j, scanned_left)?;
                        }
                        i += 1;
                        let v = tbl_get(self, table, i);
                        Some((SortPhase::AfterScanLeft, v, pivot))
                    }
                }
            };

            let next_cmp = if enter_partition {
                if high - low == 2 {
                    low = high;
                    None
                } else {
                    let middle = (low + high) / 2;
                    pivot = tbl_get(self, table, middle);
                    self.heap.barrier(pivot);
                    {
                        let mut vm = self.oom_root_guard(&[pivot]);
                        tbl_swap(&mut vm, table, middle, high - 1)?;
                    }
                    i = low + 1;
                    j = high - 1;
                    let v = tbl_get(self, table, i);
                    Some((SortPhase::AfterScanLeft, v, pivot))
                }
            } else {
                next_cmp
            };

            let Some((next_phase, lhs, rhs)) = next_cmp else {
                if let Some(Continuation {
                    kind: ContKind::TableSort(s),
                    ..
                }) = self.conts.last_mut()
                {
                    s.low = low;
                    s.high = high;
                    s.i = i;
                    s.j = j;
                    s.pivot = pivot;
                    s.phase = SortPhase::Start;
                }
                continue;
            };

            if let Some(Continuation {
                kind: ContKind::TableSort(s),
                ..
            }) = self.conts.last_mut()
            {
                s.low = low;
                s.high = high;
                s.i = i;
                s.j = j;
                s.pivot = pivot;
                s.phase = next_phase;
            }

            self.save_sort_operands(call_slot, lhs, rhs)?;
            let callee = if comparator.is_nil() {
                match self
                    .sort_primitive_lt(lhs, rhs)
                    .map_err(|e| self.locate_for_site(e, site))?
                {
                    Ok(result) => {
                        self.set_stack(call_slot + 1)?;
                        self.stack[call_slot] = SlotVal::boolean(result);
                        has_result = true;
                        continue;
                    }
                    Err(handler) => handler,
                }
            } else {
                self.charge_fuel(1)?;
                crate::work::visit(crate::work::Work::Steps, 1);
                comparator
            };

            self.stage_call(call_slot, callee, &[lhs, rhs])?;
            return Ok(Trampoline::Dispatch {
                slot: call_slot,
                count: 2,
                want: 1,
                site: CallSite::Native,
                has_cont: true,
            });
        }
    }

    // --- Resumable `string.gsub` -----------------------------------------------------------------------------

    #[inline(never)]
    fn start_string_gsub(
        &mut self,
        slot: usize,
        count: usize,
        want: i32,
        site: CallSite,
        from_tail: bool,
    ) -> Result<Trampoline, LuaError> {
        let (source_id, pattern_id, replacement, max) =
            self.with_builtin_args(slot, count, site, |vm, args| {
                let source_id = vm.check_string_local(args, 0)?;
                let pattern_id = vm.check_string_local(args, 1)?;
                let replacement = {
                    let r = vm.arg_slot(args, 2);
                    match r.decode() {
                        SlotKind::Number(_) => SlotVal::string(vm.check_string_local(args, 2)?),
                        SlotKind::String(_) | SlotKind::Table(_) | SlotKind::Function(_) => r,
                        _ => {
                            return Err(vm.arg_error(
                                args,
                                2,
                                luagee_core::string::ERR_GSUB_REPLACEMENT_TYPE,
                            ));
                        }
                    }
                };
                let max = if vm.arg_slot(args, 3).is_nil() {
                    i64::MAX
                } else {
                    vm.check_integer(args, 3)?
                };
                Ok((source_id, pattern_id, replacement, max))
            })?;
        let source = self.heap.string_arc(source_id);
        let pattern = self.heap.string_arc(pattern_id);
        let anchored = pattern.first() == Some(&b'^');
        let can_fast_sync = if replacement.is_string() {
            true
        } else if let Some(t) = replacement.as_table() {
            self.heap.table(t).metatable.is_none()
        } else {
            false
        };
        if can_fast_sync {
            let (result, subs) = gsub_sync(
                self,
                source_id,
                pattern_id,
                &source,
                &pattern,
                replacement,
                max,
                anchored,
            )
            .map_err(|e| self.locate_for_site(e, site))?;
            self.finish_builtin_results(slot, &[result, SlotVal::number(subs as f64)], want)?;
            return Ok(Trampoline::Drive);
        }
        if max <= 0 {
            if source.len() > self.limits.string_length {
                let err = self.error("string length overflow");
                return Err(self.locate_for_site(err, site));
            }
            self.finish_builtin_results(
                slot,
                &[SlotVal::string(source_id), SlotVal::number(0.0)],
                want,
            )?;
            return Ok(Trampoline::Drive);
        }
        let compiled = compile_pattern_cached(self, pattern_id, true)
            .map_err(|e| self.locate_for_site(e, site))?;
        let call_slot = self.scratch_call_slot(slot);
        let cont = Box::new(GsubCont {
            slot,
            want,
            from_tail,
            site,
            source_id,
            pattern_id,
            compiled,
            replacement,
            index_key: None,
            max,
            anchored,
            pos: 0,
            match_end: 0,
            count: 0,
            out: Vec::new(),
            out_uncharged: 0,
            out_charged: 0,
            call_slot,
        });
        self.push_cont(Continuation::new(
            self.frames.len(),
            ContKind::StringGsub(cont),
        ))?;
        self.step_gsub(false)
    }

    fn gsub_append_bytes(&mut self, bytes: &[u8]) -> Result<(), LuaError> {
        let added = bytes.len();
        if added == 0 {
            return Ok(());
        }
        let (cur_len, cur_cap, cur_charged, uncharged) = match self.conts.last() {
            Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) => (
                g.out.len(),
                g.out.capacity(),
                g.out_charged,
                g.out_uncharged,
            ),
            _ => unreachable!("expected StringGsub continuation"),
        };
        let total = cur_len
            .checked_add(added)
            .ok_or_else(|| self.string_overflow())?;
        if total > self.limits.string_length {
            return Err(self.string_overflow());
        }
        if total > isize::MAX as usize {
            return Err(LuaError::Limit(Limit::Memory));
        }
        if total > cur_charged || total > cur_cap {
            let mut new_cap = cur_charged.max(MIN_GSUB_CAP);
            while new_cap < total {
                new_cap = new_cap.saturating_mul(2);
                if new_cap >= self.limits.string_length {
                    new_cap = self.limits.string_length;
                    break;
                }
            }
            new_cap = new_cap.min(self.limits.string_length).max(total);
            let target_cap = new_cap;
            let new_cap = self.retry_oom(|vm| {
                let room = vm.heap.room_to_ceiling();
                let want_delta = target_cap.saturating_sub(cur_charged);
                let chosen = if want_delta > room {
                    let min_delta = total.saturating_sub(cur_charged);
                    if min_delta > room {
                        return Err(LuaError::Limit(Limit::Memory));
                    }
                    total
                } else {
                    target_cap
                };
                let delta = chosen.saturating_sub(cur_charged);
                if delta > 0 {
                    vm.heap.charge(delta)?;
                    if vm.is_current_thread_swept() {
                        vm.heap.swept_delta = vm.heap.swept_delta.saturating_add(delta);
                    }
                    vm.cont_extra = vm.cont_extra.saturating_add(delta);
                    vm.stack_charged = vm.stack_charged.saturating_add(delta);
                }
                Ok(chosen)
            })?;
            if let Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) = self.conts.last_mut()
            {
                if new_cap > g.out.capacity() {
                    g.out.reserve_exact(new_cap - g.out.len());
                }
                g.out_charged = new_cap;
            }
        }
        let acc = uncharged.saturating_add(added);
        let fuel = (acc / 16) as u64;
        if fuel > 0 {
            self.charge_fuel(fuel)?;
        }
        if let Some(Continuation {
            kind: ContKind::StringGsub(g),
            ..
        }) = self.conts.last_mut()
        {
            g.out.extend_from_slice(bytes);
            g.out_uncharged = acc % 16;
        }
        Ok(())
    }

    fn gsub_append_replacement(
        &mut self,
        value: SlotVal,
        source: &[u8],
        start: usize,
        end: usize,
        site: CallSite,
    ) -> Result<(), LuaError> {
        match value.decode() {
            SlotKind::Nil | SlotKind::Boolean(false) => {
                self.gsub_append_bytes(&source[start..end])
                    .map_err(|e| self.locate_for_site(e, site))?;
            }
            SlotKind::String(s) => {
                let text = self.heap.string_arc(s);
                self.gsub_append_bytes(&text)
                    .map_err(|e| self.locate_for_site(e, site))?;
            }
            SlotKind::Number(n) => {
                let mut buf = [0u8; 24];
                if let Some(bytes) = number::format_int_bytes(n, &mut buf) {
                    self.gsub_append_bytes(bytes)
                        .map_err(|e| self.locate_for_site(e, site))?;
                } else {
                    let text = self.format_number(n)?;
                    self.gsub_append_bytes(text.as_bytes())
                        .map_err(|e| self.locate_for_site(e, site))?;
                }
            }
            _ => {
                let err = self.error(luagee_core::string::format_invalid_replacement(
                    value.type_name(),
                ));
                return Err(self.locate_for_site(err, site));
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn finish_gsub_cont(&mut self) -> Result<Trampoline, LuaError> {
        let (site, source_id, source, pos, count) = match self.conts.last() {
            Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) => (
                g.site,
                g.source_id,
                self.heap.string_arc(g.source_id),
                g.pos,
                g.count,
            ),
            _ => unreachable!("expected StringGsub continuation"),
        };
        if count == 0 {
            if source.len() > self.limits.string_length {
                let err = self.string_overflow();
                return Err(self.locate_for_site(err, site));
            }
            let Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) = self.pop_cont()
            else {
                unreachable!("expected StringGsub continuation")
            };
            self.finish_builtin_results(
                g.slot,
                &[SlotVal::string(source_id), SlotVal::number(0.0)],
                g.want,
            )?;
            return Ok(Trampoline::Drive);
        }
        let tail_start = pos.min(source.len());
        self.gsub_append_bytes(&source[tail_start..])
            .map_err(|e| self.locate_for_site(e, site))?;
        let bytes = match self.conts.last_mut() {
            Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) => std::mem::take(&mut g.out),
            _ => unreachable!("expected StringGsub continuation"),
        };
        let result = self.intern_string_value(&bytes);
        drop(bytes);
        let result = result.map_err(|e| self.locate_for_site(e, site))?;
        let Some(Continuation {
            kind: ContKind::StringGsub(g),
            ..
        }) = self.pop_cont()
        else {
            unreachable!("expected StringGsub continuation")
        };
        self.finish_builtin_results(g.slot, &[result, SlotVal::number(g.count as f64)], g.want)?;
        Ok(Trampoline::Drive)
    }

    #[inline(never)]
    fn step_gsub(&mut self, has_result: bool) -> Result<Trampoline, LuaError> {
        let (
            site,
            source,
            pattern,
            compiled,
            replacement,
            max,
            anchored,
            mut pos,
            match_end,
            count,
            call_slot,
        ) = match self.conts.last() {
            Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) => (
                g.site,
                self.heap.string_arc(g.source_id),
                self.heap.string_arc(g.pattern_id),
                g.compiled.as_ref().map(Arc::clone),
                g.replacement,
                g.max,
                g.anchored,
                g.pos,
                g.match_end,
                g.count,
                g.call_slot,
            ),
            _ => unreachable!("expected StringGsub continuation"),
        };

        if has_result {
            let value = self.stack[call_slot];
            let Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) = self.conts.last_mut()
            else {
                unreachable!("expected StringGsub continuation");
            };
            let index_key = g.index_key.take();
            if let Some((key, watched)) = index_key {
                if value.is_nil() {
                    self.report_missing(watched, SlotVal::string(key));
                }
            }
            self.gsub_append_replacement(value, &source, pos, match_end, site)?;
            let mut done = false;
            if match_end > pos {
                pos = match_end;
            } else if pos < source.len() {
                let byte = source[pos];
                self.gsub_append_bytes(&[byte])
                    .map_err(|e| self.locate_for_site(e, site))?;
                pos += 1;
            } else {
                done = true;
            }
            if let Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) = self.conts.last_mut()
            {
                g.pos = pos;
            }
            if done {
                return self.finish_gsub_cont();
            }
            if anchored {
                return self.finish_gsub_cont();
            }
        }

        let mut cur_count = count;
        while cur_count < max {
            let Some((start, end, captures)) = search_compiled(
                self,
                compiled.as_deref(),
                &source,
                &pattern,
                pos,
                true,
                false,
            )
            .map_err(|e| self.locate_for_site(e, site))?
            else {
                break;
            };
            if start > pos {
                self.gsub_append_bytes(&source[pos..start])
                    .map_err(|e| self.locate_for_site(e, site))?;
            }
            cur_count += 1;
            self.charge_fuel(1)
                .map_err(|e| self.locate_for_site(e, site))?;
            if let Some(Continuation {
                kind: ContKind::StringGsub(g),
                ..
            }) = self.conts.last_mut()
            {
                g.pos = start;
                g.match_end = end;
                g.count = cur_count;
            }
            match replacement.decode() {
                SlotKind::Table(t) => {
                    let key = capture_value(self, &source, &captures, 0, start, end)
                        .map_err(|e| self.locate_for_site(e, site))?;
                    match self
                        .resolve_index_step(SlotVal::table(t), key)
                        .map_err(|e| self.locate_for_site(e, site))?
                    {
                        IndexStep::Value(val, watched) => {
                            self.report_missing(watched, key);
                            self.gsub_append_replacement(val, &source, start, end, site)?;
                        }
                        IndexStep::Call {
                            handler,
                            object,
                            missing,
                        } => {
                            if let Some(key) = key.as_string() {
                                self.heap.barrier(SlotVal::string(key));
                                let Some(Continuation {
                                    kind: ContKind::StringGsub(g),
                                    ..
                                }) = self.conts.last_mut()
                                else {
                                    unreachable!("expected StringGsub continuation");
                                };
                                g.index_key = Some((key, missing.map(|(table, _)| table)));
                            }
                            self.stage_call(call_slot, handler, &[object, key])?;
                            return Ok(Trampoline::Dispatch {
                                slot: call_slot,
                                count: 2,
                                want: 1,
                                site: CallSite::Native,
                                has_cont: true,
                            });
                        }
                    }
                }
                SlotKind::Function(_) => {
                    let cap_count = if captures.is_empty() {
                        1
                    } else {
                        captures.len()
                    };
                    self.set_stack(call_slot)?;
                    self.reserve_stack(call_slot + 1 + cap_count)?;
                    self.stack.push(replacement);
                    for ci in 0..cap_count {
                        let v = capture_value(self, &source, &captures, ci, start, end)
                            .map_err(|e| self.locate_for_site(e, site))?;
                        self.stack.push(v);
                    }
                    return Ok(Trampoline::Dispatch {
                        slot: call_slot,
                        count: cap_count,
                        want: 1,
                        site: CallSite::Native,
                        has_cont: true,
                    });
                }
                _ => unreachable!("gsub continuation only handles function or metatable table"),
            }
            if end > start {
                pos = end;
            } else if start < source.len() {
                let byte = source[start];
                self.gsub_append_bytes(&[byte])
                    .map_err(|e| self.locate_for_site(e, site))?;
                pos = start + 1;
            } else {
                pos = source.len();
                break;
            }
            if anchored {
                break;
            }
        }

        if let Some(Continuation {
            kind: ContKind::StringGsub(g),
            ..
        }) = self.conts.last_mut()
        {
            g.pos = pos;
            g.count = cur_count;
        }
        self.finish_gsub_cont()
    }

    /// Places `results` at `slot` for a completed resumable builtin.
    fn finish_builtin_results(
        &mut self,
        slot: usize,
        results: &[SlotVal],
        want: i32,
    ) -> Result<(), LuaError> {
        self.reserve_stack_rooted(slot + results.len(), results)?;
        self.stack.truncate(slot);
        self.stack.extend_from_slice(results);
        self.place_results(slot, results.len(), slot, want)
    }

    // --- Shared `__index` / `__newindex` lookup helpers ------------------------------------------------------

    /// Walks up to 100 chained `__index` tables synchronously; returns either a final value or a function `__index`
    /// handler to invoke.
    #[cold]
    #[inline(never)]
    pub(super) fn resolve_index_step(
        &mut self,
        mut object: SlotVal,
        key: SlotVal,
    ) -> Result<IndexStep, LuaError> {
        let mut watched = None;
        for _ in 0..100 {
            let handler = if let Some(t) = object.as_table() {
                let value = self.heap.raw_get(t, key);
                if !value.is_nil() {
                    return Ok(IndexStep::Value(value, None));
                }
                if watched.is_none() {
                    watched = self.missing_namespace(t);
                }
                match self.heap.table(t).metatable {
                    Some(mt) => self.raw_get_tm(mt, crate::table::TM_INDEX, self.names.index),
                    None => return Ok(IndexStep::Value(SlotVal::NIL, watched)),
                }
            } else {
                let handler = self.metamethod(object, self.names.index);
                if handler.is_nil() {
                    return Err(
                        self.error(format!("attempt to index a {} value", object.type_name()))
                    );
                }
                handler
            };
            if handler.is_nil() {
                return Ok(IndexStep::Value(SlotVal::NIL, watched));
            } else if handler.is_function() {
                let missing = match (watched, key.as_string()) {
                    (Some(t), Some(k)) => Some((t, k)),
                    _ => None,
                };
                return Ok(IndexStep::Call {
                    handler,
                    object,
                    missing,
                });
            } else {
                object = handler;
            }
            self.charge_fuel(1)?;
        }
        Err(self.error("loop in gettable"))
    }

    /// Walks up to 100 chained `__newindex` tables synchronously; either completes the raw write directly or returns
    /// a function `__newindex` handler to invoke.
    #[cold]
    #[inline(never)]
    pub(super) fn resolve_set_index_step(
        &mut self,
        mut object: SlotVal,
        key: SlotVal,
        value: SlotVal,
    ) -> Result<SetIndexStep, LuaError> {
        for _ in 0..100 {
            let handler = if let Some(t) = object.as_table() {
                let present = !self.heap.raw_get(t, key).is_nil();
                let handler = match self.heap.table(t).metatable {
                    Some(mt) if !present => {
                        self.raw_get_tm(mt, crate::table::TM_NEWINDEX, self.names.newindex)
                    }
                    _ => SlotVal::NIL,
                };
                if handler.is_nil() {
                    let written = self.raw_set_checked(t, key, value)?;
                    return Ok(SetIndexStep::Written(written));
                }
                handler
            } else {
                let handler = self.metamethod(object, self.names.newindex);
                if handler.is_nil() {
                    return Err(
                        self.error(format!("attempt to index a {} value", object.type_name()))
                    );
                }
                handler
            };
            if handler.is_function() {
                return Ok(SetIndexStep::Call { handler, object });
            }
            object = handler;
            self.charge_fuel(1)?;
        }
        Err(self.error("loop in settable"))
    }

    // --- Unified iterative continuation trampoline -----------------------------------------------------------

    /// Runs the iterative continuation trampoline until a Lua frame is pushed, a coroutine yields, or all
    /// ready continuations above `(frame_base, cont_base)` have completed. Never recurses on the Rust stack
    /// across chains of resumable builtins or metamethods (`pcall(pcall, ...)`, `{__tostring = tostring}`, etc.).
    #[cold]
    #[inline(never)]
    fn run_trampoline(&mut self, mut state: Trampoline) -> Result<TrampolineResult, LuaError> {
        let frame_base = self.exec_frame_base;
        let cont_base = self.exec_cont_base;
        loop {
            match state {
                Trampoline::Dispatch {
                    slot,
                    count: arg_count,
                    want,
                    site,
                    has_cont,
                } => {
                    self.stack.truncate(slot + 1 + arg_count);
                    let (function, count) = self
                        .callable(slot, arg_count)
                        .map_err(|e| self.locate_for_site(e, site))?;
                    match self.heap.functions.get(function) {
                        Function::Lua { .. } => {
                            let mut flags = if has_cont { FRAME_CONT } else { 0 };
                            let meta_event = match site {
                                CallSite::Meta { event } => Some(event),
                                _ => {
                                    flags |= FRAME_NATIVE;
                                    None
                                }
                            };
                            if self.frames.len() == frame_base {
                                flags |= FRAME_BOUNDARY;
                            }
                            self.push_frame(function, slot, count, want, flags, meta_event)
                                .map_err(|e| self.locate_for_site(e, site))?;
                            return Ok(TrampolineResult::Frame);
                        }
                        Function::Native {
                            function: NativeFn::Resumable(builtin),
                            ..
                        } => {
                            let builtin = *builtin;
                            state = self
                                .begin_resumable_builtin(builtin, slot, count, want, site, false)
                                .map_err(|e| self.locate_for_site(e, site))?;
                        }
                        Function::Native { .. } => {
                            let produced = self
                                .call_native(function, slot, count, site)
                                .map_err(|e| self.locate_for_site(e, site))?;
                            if self.yielding {
                                self.yielding = false;
                                self.heap.threads.get_mut(self.current).pending = Some(Pending {
                                    values: slot,
                                    slot,
                                    want,
                                });
                                return Ok(TrampolineResult::Yielded);
                            }
                            self.place_results(slot, produced, slot, want)?;
                            state = Trampoline::Drive;
                        }
                    }
                }
                Trampoline::Drive => {
                    if !(self.conts.len() > cont_base
                        && self
                            .conts
                            .last()
                            .is_some_and(|c| c.depth == self.frames.len()))
                    {
                        if self.frames.len() == frame_base {
                            return Ok(TrampolineResult::Returned);
                        }
                        self.restore_frame_top()?;
                        return Ok(TrampolineResult::Done);
                    }
                    state = match &self.conts.last().expect("checked non-empty").kind {
                        ContKind::Protect { .. } => {
                            let Some(Continuation {
                                kind: ContKind::Protect { slot, want, .. },
                                ..
                            }) = self.pop_cont()
                            else {
                                unreachable!()
                            };
                            let produced = self.top.saturating_sub(slot + 1);
                            self.stack[slot] = SlotVal::TRUE;
                            self.place_results(slot, produced + 1, slot, want)?;
                            Trampoline::Drive
                        }
                        ContKind::MetaAssign { .. }
                        | ContKind::MetaSelf { .. }
                        | ContKind::MetaDiscard { .. }
                        | ContKind::MetaCompare { .. } => {
                            let cont = self.pop_cont().expect("checked non-empty");
                            self.apply_simple_meta_cont(cont.kind)?;
                            Trampoline::Drive
                        }
                        ContKind::MetaConcat { .. } => {
                            let Some(Continuation {
                                kind:
                                    ContKind::MetaConcat {
                                        top,
                                        dst,
                                        first,
                                        current,
                                    },
                                ..
                            }) = self.pop_cont()
                            else {
                                unreachable!()
                            };
                            let accumulated = self.stack[self.meta_call_slot()];
                            self.step_concat(dst, first, current, accumulated, top)?
                        }
                        ContKind::TableMove(_) => self.finish_table_move_cont()?,
                        ContKind::TableForeach(_) => self.step_foreach(true)?,
                        ContKind::TableForeachi(_) => self.step_foreachi(true)?,
                        ContKind::TableSort(_) => self.step_sort(true)?,
                        ContKind::StringGsub(_) => self.step_gsub(true)?,
                    };
                }
            }
        }
    }

    /// Drives all continuations on `self.conts[cont_base..]` waiting at `self.frames.len()`.
    /// Returns `ReturnStep::Returned` once `(frame_base, cont_base)` is reached, `ReturnStep::Yielded` if a
    /// continuation suspended via direct `coroutine.yield`, or `ReturnStep::Continue` to resume the top Lua frame.
    #[cold]
    #[inline(never)]
    pub(super) fn drive_continuations(&mut self) -> Result<ReturnStep, LuaError> {
        Ok(self.run_trampoline(Trampoline::Drive)?.into_return_step())
    }
}

pub(super) enum IndexStep {
    Value(SlotVal, Option<TableId>),
    Call {
        handler: SlotVal,
        object: SlotVal,
        missing: Option<(TableId, LocalHandle)>,
    },
}

pub(super) enum SetIndexStep {
    Written(Option<usize>),
    Call { handler: SlotVal, object: SlotVal },
}

struct SpilledSort {
    cont: Box<SortCont>,
    handler: SlotVal,
    lhs: SlotVal,
    rhs: SlotVal,
    call_slot: usize,
}
