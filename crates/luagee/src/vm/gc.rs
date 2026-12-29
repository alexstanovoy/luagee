//! Incremental tri-color mark-and-sweep garbage collector.
//!
//! Marking traces a few gray values at each of the collector's points (between two instructions), behind a write
//! barrier; then the roots are traced once more and the sweep frees what is unmarked, a few slots at each point.
//! Every step pays fuel as it goes and stops when the fuel is gone, so the collector's work never outruns the
//! call's fuel; the next point goes on from there. Memory is recounted from what the sweep kept, plus what was
//! charged in already-swept arenas/slots while it ran.

use std::sync::atomic::Ordering;

use crate::Limit;
use crate::heap::{Function, Heap, Partial, Phase, StagedWeakClear};
use crate::table::{Table, WeakMode};
use crate::value::{LocalHandle, SLOT_BYTES, SlotKind, SlotVal};

use super::{
    CONT_BYTES, CallSite, Continuation, FRAME_BYTES, Frame, GC_OBJECTS_PER_FUEL, GcStress,
    LuaError, THREAD_BYTES, Vm, YIELD_BOUNDARY_ERROR,
};

macro_rules! match_arena {
    ($vm:expr, $arena:ident => $body:expr, done => $done:expr) => {
        match $vm.gc_arena {
            SweepArena::Strings => {
                let $arena = &mut $vm.heap.strings;
                $body
            }
            SweepArena::Tables => {
                let $arena = &mut $vm.heap.tables;
                $body
            }
            SweepArena::Functions => {
                let $arena = &mut $vm.heap.functions;
                $body
            }
            SweepArena::Cells => {
                let $arena = &mut $vm.heap.cells;
                $body
            }
            SweepArena::Userdata => {
                let $arena = &mut $vm.heap.userdata;
                $body
            }
            SweepArena::Threads => {
                let $arena = &mut $vm.heap.threads;
                $body
            }
            SweepArena::Done => $done,
        }
    };
}

/// The arena a sweep is in, in the order the sweep walks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SweepArena {
    Strings,
    Tables,
    Functions,
    Cells,
    Userdata,
    Threads,
    /// Every arena swept: the sweep ends.
    Done,
}

impl SweepArena {
    fn next(self) -> SweepArena {
        match self {
            SweepArena::Strings => SweepArena::Tables,
            SweepArena::Tables => SweepArena::Functions,
            SweepArena::Functions => SweepArena::Cells,
            SweepArena::Cells => SweepArena::Userdata,
            SweepArena::Userdata => SweepArena::Threads,
            SweepArena::Threads | SweepArena::Done => SweepArena::Done,
        }
    }
}

/// Resumable stage inside `gc_end_marking`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AtomicStage {
    /// Root re-scan, gray drain, weak-mode reconciliation, and pre-finalizer ephemeron convergence.
    Mark,
    /// Walking `Heap::udata_head` in reverse creation order to stage dead userdata with `__gc`.
    SeparateFinalizers { cursor: Option<u32> },
    /// Committing `Heap::staged_finalizers[next..]` in fuel-bounded slices before remarking.
    CommitFinalizers { next: usize },
    /// Graying newly committed finalizers from `gray_next..`, tracing their metatables/envs, and re-converging ephemerons.
    RemarkFinalizers { gray_next: usize },
    /// Staging dead weak entries before atomically applying them on transition to `Phase::Sweeping`.
    ClearWeak,
}

/// Resumable cursor for ephemeron convergence inside `gc_end_marking`.
#[derive(Clone, Copy, Debug)]
pub(super) struct EphemeronCursor {
    pub(super) weak_index: usize,
    pub(super) entry_index: usize,
}

/// Resumable cursor for weak-table clearing and strong-tombstone scrubbing inside `gc_end_marking`.
#[derive(Clone, Copy, Debug)]
pub(super) struct WeakClearCursor {
    /// 0 = `weak.keys`, 1 = `weak.values`, 2 = `weak.all`, 3 = `weak.tombstones`.
    pub(super) list: u8,
    pub(super) table_index: usize,
    pub(super) in_entries: bool,
    pub(super) slot_index: usize,
}

/// Platform-independent charge for an Arc and a child index kept by incremental prototype tracing.
const PROTO_PARENT_BYTES: usize = 16;
const _: () = assert!(
    std::mem::size_of::<(std::sync::Arc<crate::proto::Proto>, usize)>() <= PROTO_PARENT_BYTES
);

/// The most units of one object traced at once.
pub(super) const TRACE_PIECE: usize = 4096;
/// Strong tables whose total trace work is at most this threshold are traced whole in one step.
const SMALL_TABLE: usize = 64;

/// The work (gray values traced, slots swept) of one step of an incremental collection.
pub(super) const GC_STEP: usize = 256;

/// The smallest initial collection threshold.
pub(super) const MIN_THRESHOLD: usize = 1 << 20;

impl Vm {
    /// Adjusts the counted extra bytes of userdata `id` to `new_bytes`, charging/refunding `heap.memory`
    /// and preserving `Phase::Sweeping` recount invariants.
    pub(crate) fn resize_userdata_bytes(
        &mut self,
        id: crate::value::LocalHandle,
        new_bytes: usize,
    ) -> Result<(), LuaError> {
        let old_bytes = self.heap.userdata.get(id).bytes;
        if new_bytes == old_bytes {
            return Ok(());
        }
        if new_bytes > old_bytes {
            let delta = new_bytes - old_bytes;
            self.retry_oom_roots(&[SlotVal::userdata(id)], |vm| vm.heap.charge(delta))?;
            let already_swept = self.heap.phase == Phase::Sweeping
                && (self.heap.userdata.is_sweep_done()
                    || (id.index() as usize) < self.heap.userdata.swept_cursor());
            if already_swept {
                self.heap.swept_delta = self.heap.swept_delta.saturating_add(delta);
            }
        } else {
            let already_swept = self.heap.phase == Phase::Sweeping
                && (self.heap.userdata.is_sweep_done()
                    || (id.index() as usize) < self.heap.userdata.swept_cursor());
            let delta = old_bytes - new_bytes;
            self.heap.memory = self.heap.memory.saturating_sub(delta);
            if already_swept {
                let from_delta = delta.min(self.heap.swept_delta);
                self.heap.swept_delta -= from_delta;
                self.gc_kept = self.gc_kept.saturating_sub(delta - from_delta);
            }
        }
        self.heap.userdata.get_mut(id).bytes = new_bytes;
        Ok(())
    }

    /// The collector's point between two instructions: drains any pending `__gc` finalizers first, then advances
    /// an active collection or starts one when new allocations reached the runway (`gc_threshold`). A requested
    /// collection or full stress mode runs a whole collection now. Once total physical memory is past `cap` (in the
    /// `cap / 4` working headroom zone), a triggered collection finishes immediately rather than letting incremental
    /// floating garbage outrun `ceiling`.
    #[inline]
    pub(crate) fn gc_point(&mut self) -> Result<(), LuaError> {
        if self.gc_requested || self.gc_stress == GcStress::Full {
            // Inside a running finalizer, stress collections still verify roots/barriers without preempting
            // the current finalizer with other queued finalizers (keeping execution order identical across stress modes).
            // Test-only `GcStress::Full` forces a whole collection at every instruction and meters that synthetic
            // O(N^2) work so fuzzing/tests stay bounded under `fuel_per_call`; automatic `Off`/`Incremental` GC is zero-fuel.
            let meter_stress = self.gc_stress == GcStress::Full;
            if self.finalizer_depth > 0 && !self.gc_requested {
                return if meter_stress {
                    self.collect_without_finalizers_explicit()
                } else {
                    self.collect_without_finalizers()
                };
            }
            return if meter_stress {
                self.collect_explicit()
            } else {
                self.collect()
            };
        }
        if self.heap.phase == Phase::Idle
            && self.finalizer_depth == 0
            && !self.heap.finalizers.is_empty()
        {
            if !self.gc_requested {
                let live_objects = self.heap.memory.saturating_sub(self.live_overhead_bytes());
                self.gc_threshold = self.next_runway(live_objects);
            }
            self.run_finalizers()?;
            if self.heap.total_memory() > self.heap.cap && self.heap.phase == Phase::Idle {
                self.collect_without_finalizers_inner(false, false)?;
            }
        }
        let was_idle = self.heap.phase == Phase::Idle;
        if was_idle {
            if self.heap.gc_alloc < self.gc_threshold {
                return Ok(());
            }
            self.gc_start()?;
        }
        // Past the cap, finish now rather than let allocation outrun the collection.
        // If an incremental cycle was already under way, objects allocated during marking survived as floating
        // garbage; run one fresh full collection before reporting Limit::Memory.
        if self.heap.total_memory() > self.heap.cap {
            self.gc_shrink = true;
            match self.gc_complete() {
                Ok(()) => {}
                Err(LuaError::Limit(Limit::Memory)) if !was_idle || self.gc_cleared_weak => {
                    self.gc_shrink = true;
                    self.gc_reclaim_slack = true;
                    self.gc_start()?;
                    self.gc_complete()?;
                }
                Err(other) => return Err(other),
            }
        } else {
            self.gc_advance(self.gc_stress.step())?;
        }
        if self.heap.phase == Phase::Idle
            && self.finalizer_depth == 0
            && !self.heap.finalizers.is_empty()
        {
            if !self.gc_requested {
                let live_objects = self.heap.memory.saturating_sub(self.live_overhead_bytes());
                self.gc_threshold = self.next_runway(live_objects);
            }
            self.run_finalizers()?;
            if self.heap.total_memory() > self.heap.cap && self.heap.phase == Phase::Idle {
                self.collect_without_finalizers_inner(false, false)?;
            }
        }
        Ok(())
    }

    /// Tidies up at a host-call return boundary when an explicit collection was requested or live/uncollected
    /// allocations exceeded `cap` (enforcing `total_memory <= cap` strictly at call boundaries).
    pub(crate) fn tidy_between_calls(&mut self) -> Result<(), LuaError> {
        if self.heap.total_memory() > self.heap.cap {
            self.collect_without_finalizers_inner(true, false)?;
            if self.finalizer_depth == 0 && !self.heap.finalizers.is_empty() {
                self.run_finalizers()?;
                self.collect_without_finalizers_inner(true, true)?;
                if self.finalizer_depth == 0 && !self.heap.finalizers.is_empty() {
                    self.run_finalizers()?;
                }
            }
            if self.heap.total_memory() > self.heap.cap {
                return Err(LuaError::Limit(Limit::Memory));
            }
            return Ok(());
        }
        self.gc_point()
    }

    /// Whether an emergency pre-OOM collection is permitted here: allowed during Lua execution (including a fresh
    /// coroutine being entered from Lua), never during host callbacks, top-level host setup, or recursively inside
    /// an active emergency collection.
    #[inline]
    pub(crate) fn can_oom_recover(&self) -> bool {
        !self.gc_in_oom_retry
            && self.host_depth == 0
            && (!self.frames.is_empty()
                || (self.current != self.main
                    && !self.heap.threads.get(self.main).frames.is_empty()))
    }

    /// Runs an emergency full collection (without invoking `__gc` finalizers mid-op) when a Lua allocation hits
    /// `ceiling` before `gc_threshold`, returning `Ok(true)` if the caller should retry the allocation once.
    ///
    /// Never runs during host callbacks or top-level host setup (preserving unpinned host temporaries), and
    /// enforces at least `max(gc_last_live / 16, 4096)` of allocation progress between repeated recoveries while
    /// `total_memory > cap` so sustained over-cap churn fails fast instead of thrashing GC.
    #[cold]
    #[inline(never)]
    pub(crate) fn collect_for_oom(&mut self) -> Result<bool, LuaError> {
        if !self.can_oom_recover() {
            return Ok(false);
        }
        let min_progress = (self.gc_last_live / 16).max(4096);
        if self.gc_oom_recovered && self.heap.gc_alloc < min_progress {
            return Ok(false);
        }
        if self.heap.phase == Phase::Idle && self.heap.gc_alloc == 0 {
            return Ok(false);
        }
        self.gc_oom_recovered = true;
        self.run_in_oom_retry(|vm| vm.collect_without_finalizers_inner(false, false))?;
        // If emergency collection staged dead userdata with `__gc`, ensure the very next `gc_point()`
        // drains pending finalizers instead of letting them accumulate across another `cap / 4` runway.
        if self.finalizer_depth == 0 && !self.heap.finalizers.is_empty() {
            self.gc_threshold = 0;
        }
        Ok(true)
    }

    fn run_in_oom_retry<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        struct InOomGuard<'a>(&'a mut Vm);
        impl Drop for InOomGuard<'_> {
            fn drop(&mut self) {
                self.0.gc_in_oom_retry = false;
            }
        }
        self.gc_in_oom_retry = true;
        let guard = InOomGuard(self);
        f(guard.0)
    }

    /// Reclaims empty arena pages, oversized free-list capacity, and string-intern slack after an OOM allocation
    /// miss (without repeating mark/sweep), returning `Ok(true)` if any bytes were reclaimed.
    ///
    /// Never runs while a GC cycle is open (`phase != Phase::Idle`), because dropping arena pages or shrinking the
    /// intern table mid-cycle would desynchronize `unswept_slots` and swept recount state.
    #[cold]
    #[inline(never)]
    pub(crate) fn reclaim_slack_for_oom(&mut self) -> Result<bool, LuaError> {
        if self.heap.phase != Phase::Idle
            || !self.can_oom_recover()
            || self.reclaimable_cap_bytes() == 0
        {
            return Ok(false);
        }
        let mut walked = 0usize;
        let max_call_work = self
            .limits
            .fuel_per_call
            .min(self.limits.fuel_per_tick)
            .saturating_mul(GC_OBJECTS_PER_FUEL as u64);
        let mut reclaimed = false;

        if self.heap.cap_intern_reclaim_bytes() > 0 {
            let size = self.heap.intern_size();
            if size <= self.payable_work(walked) {
                let before = self.heap.intern_size() * crate::heap::INTERN_ENTRY;
                self.pay_work(&mut walked, size);
                crate::work::visit(crate::work::Work::Collector, size);
                self.heap.shrink_intern_for_cap();
                let delta =
                    before.saturating_sub(self.heap.intern_size() * crate::heap::INTERN_ENTRY);
                self.heap.memory = self.heap.memory.saturating_sub(delta);
                reclaimed = true;
            } else if (size as u64) <= max_call_work {
                return Err(self.out_of_fuel());
            }
        }

        macro_rules! reclaim_arena {
            ($arena:expr) => {
                if let Some(work) = $arena.reclaim_work(true) {
                    if work <= self.payable_work(walked) {
                        self.pay_work(&mut walked, work);
                        crate::work::visit(crate::work::Work::Collector, work);
                        $arena.reclaim_empty_pages(true);
                        self.heap.refresh_arena_slack();
                        self.heap.refresh_hot_arena_mode();
                        reclaimed = true;
                    } else if (work as u64) <= max_call_work {
                        return Err(self.out_of_fuel());
                    }
                }
            };
        }

        reclaim_arena!(self.heap.tables);
        reclaim_arena!(self.heap.strings);
        reclaim_arena!(self.heap.functions);
        reclaim_arena!(self.heap.cells);
        reclaim_arena!(self.heap.userdata);
        reclaim_arena!(self.heap.threads);

        Ok(reclaimed)
    }

    /// Retries a non-mutating Lua allocation after an emergency collection (and empty-page/slack reclaim if needed)
    /// when it hits `Limit::Memory`, rooting `roots` across the collection without heap allocation.
    #[inline(always)]
    pub(crate) fn retry_oom_roots<T>(
        &mut self,
        roots: &[SlotVal],
        mut f: impl FnMut(&mut Self) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        #[cfg(test)]
        if self.gc_force_oom_collect && self.can_oom_recover() {
            self.maybe_force_oom_collect(roots)?;
        }
        match f(self) {
            Err(LuaError::Limit(Limit::Memory)) => self.retry_oom_roots_slow(roots, f),
            other => other,
        }
    }

    #[cold]
    #[inline(never)]
    fn retry_oom_roots_slow<T>(
        &mut self,
        roots: &[SlotVal],
        mut f: impl FnMut(&mut Self) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        let mut stage = 0u8;
        loop {
            if !self.oom_retry_step(roots, &mut stage)? {
                return Err(LuaError::Limit(Limit::Memory));
            }
            match f(self) {
                Err(LuaError::Limit(Limit::Memory)) => {}
                other => return other,
            }
        }
    }

    /// Retries a non-mutating Lua allocation rooting one value across any emergency collection.
    #[inline(always)]
    pub(crate) fn retry_oom_rooted<T>(
        &mut self,
        root: SlotVal,
        f: impl FnMut(&mut Self) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        self.retry_oom_roots(&[root], f)
    }

    #[cfg(test)]
    #[cold]
    #[inline(never)]
    pub(crate) fn maybe_force_oom_collect(&mut self, roots: &[SlotVal]) -> Result<(), LuaError> {
        self.gc_force_oom_counter = self.gc_force_oom_counter.wrapping_add(1);
        let stride = self.gc_force_oom_stride.max(1);
        if self.gc_force_oom_counter % stride != 0 {
            return Ok(());
        }
        let mut guard = self.oom_root_guard(roots);
        guard.run_in_oom_retry(|vm| vm.collect_without_finalizers_inner(false, false))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn oom_retry_step(
        &mut self,
        roots: &[SlotVal],
        stage: &mut u8,
    ) -> Result<bool, LuaError> {
        if !self.can_oom_recover() {
            return Ok(false);
        }
        loop {
            let current = *stage;
            *stage = current.saturating_add(1);
            match current {
                0 => {
                    if self.heap.phase != Phase::Idle || self.heap.gc_alloc > 0 {
                        let mut guard = self.oom_root_guard(roots);
                        if guard.collect_for_oom()? {
                            return Ok(true);
                        }
                    }
                }
                1 => return self.reclaim_slack_for_oom(),
                _ => return Ok(false),
            }
        }
    }

    /// Retries a non-mutating Lua allocation after an emergency collection (and empty-page/slack reclaim if needed)
    /// when it hits `Limit::Memory`.
    #[inline(always)]
    pub(crate) fn retry_oom<T>(
        &mut self,
        f: impl FnMut(&mut Self) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        self.retry_oom_roots(&[], f)
    }

    fn collect_without_finalizers_inner(
        &mut self,
        reclaim_slack: bool,
        strict_cap: bool,
    ) -> Result<(), LuaError> {
        self.gc_requested = false;
        self.gc_shrink = true;
        self.gc_reclaim_slack = reclaim_slack;
        self.gc_strict_cap = strict_cap;
        // If an interrupted cycle ends over the cap because it had marked objects that are now unreachable
        // (e.g. after an aborted OOM call), still run the fresh collection before reporting Limit::Memory.
        match self.gc_complete() {
            Ok(()) | Err(LuaError::Limit(Limit::Memory)) => {}
            Err(other) => return Err(other),
        }
        self.gc_shrink = true;
        self.gc_reclaim_slack = reclaim_slack;
        self.gc_strict_cap = strict_cap;
        self.gc_start()?;
        match self.gc_complete() {
            Ok(()) => Ok(()),
            Err(LuaError::Limit(Limit::Memory)) if self.gc_cleared_weak => {
                self.gc_shrink = true;
                self.gc_reclaim_slack = true;
                self.gc_strict_cap = strict_cap;
                self.gc_start()?;
                self.gc_complete()
            }
            Err(other) => Err(other),
        }
    }

    /// A whole mark-and-sweep collection without executing pending `__gc` finalizers (used for unmetered
    /// OOM recovery during compilation/host setup and top-level host setup before metered finalizers).
    pub(crate) fn collect_without_finalizers(&mut self) -> Result<(), LuaError> {
        self.collect_without_finalizers_inner(true, true)
    }

    /// A whole collection now: the one under way finished, then a new one from the start, then all pending
    /// `__gc` finalizers (the host's `collect`, `collectgarbage("collect")`).
    pub(crate) fn collect(&mut self) -> Result<(), LuaError> {
        self.collect_without_finalizers()?;
        self.run_finalizers()
    }

    /// Explicit script-requested collection (`collectgarbage("collect"|"step")`) and test-only `GcStress::Full`:
    /// meters collector mark/sweep work in fuel while keeping automatic `Off`/`Incremental` GC zero-fuel.
    pub(crate) fn collect_without_finalizers_explicit(&mut self) -> Result<(), LuaError> {
        let prev = self.gc_charge_fuel;
        self.gc_charge_fuel = true;
        let res = self.collect_without_finalizers();
        self.gc_charge_fuel = prev;
        res
    }

    pub(crate) fn collect_explicit(&mut self) -> Result<(), LuaError> {
        self.collect_without_finalizers_explicit()?;
        self.run_finalizers()
    }

    /// Runs the collection under way to its end.
    pub(crate) fn gc_complete(&mut self) -> Result<(), LuaError> {
        // Each advance with no bound ends its phase (or runs out of fuel): marking, then sweeping.
        for _ in 0..2 {
            if self.heap.phase == Phase::Idle {
                return Ok(());
            }
            self.gc_advance(usize::MAX)?;
        }
        assert_eq!(
            self.heap.phase,
            Phase::Idle,
            "two unbounded advances end a collection"
        );
        Ok(())
    }

    /// Up to `budget` work of the collection under way: gray values traced, or slots swept.
    pub(crate) fn gc_advance(&mut self, budget: usize) -> Result<(), LuaError> {
        match self.heap.phase {
            Phase::Idle => Ok(()),
            Phase::Marking => {
                // During `CommitFinalizers`, committed finalizers sit in `heap.gray` waiting for the entire
                // staged batch to finish committing before `RemarkFinalizers` traces their metatables.
                if matches!(self.gc_atomic_stage, AtomicStage::CommitFinalizers { .. })
                    || self.trace_gray(budget)?
                {
                    self.gc_end_marking()
                } else {
                    Ok(())
                }
            }
            Phase::Sweeping => self.gc_sweep(budget),
        }
    }

    /// Every root, in one place: the running coroutine's stack and frames, what the host pinned, the registry. A
    /// suspended coroutine is not a root; it is reached through whatever holds it. Looking at the roots is work in
    /// their number, nil registers too: paid first, and only what can hold other values is grayed.
    /// Returns `true` iff at least one non-string object transitioned `White -> Gray`.
    fn push_roots(&mut self) -> Result<bool, LuaError> {
        let fixed = self.names.all().map(SlotVal::string);
        let registry = [
            Some(SlotVal::table(self.globals)),
            Some(SlotVal::table(self.loaded)),
            self.string_meta.map(SlotVal::table),
            Some(SlotVal::thread(self.main)),
            Some(SlotVal::thread(self.current)),
        ];
        let root_finalizers_len = self.gc_commit_base.unwrap_or(self.heap.finalizers.len());
        let roots = self.stack.len()
            + self.pinned.len()
            + self.temp_roots.len()
            + usize::from(self.oom_roots_len)
            + self.oom_root_vec.len()
            + self.root_slots.len()
            + root_finalizers_len
            + 2 * self.frames.len()
            + self.conts.iter().map(Continuation::gc_work).sum::<usize>()
            + fixed.len()
            + registry.len();
        self.charge_gc_fuel(roots.div_ceil(GC_OBJECTS_PER_FUEL) as u64)?;
        crate::work::visit(crate::work::Work::Collector, roots);
        let mut marked_any = false;
        for &value in &self.oom_roots[..usize::from(self.oom_roots_len)] {
            marked_any |= self.heap.gray_value(value);
        }
        for &value in &self.oom_root_vec {
            marked_any |= self.heap.gray_value(value);
        }
        for &value in &self.stack {
            marked_any |= self.heap.gray_value(value);
        }
        for &value in &self.pinned {
            marked_any |= self.heap.gray_value(value);
        }
        for &value in &self.temp_roots {
            marked_any |= self.heap.gray_value(value);
        }
        for value in self.root_slots.values() {
            marked_any |= self.heap.gray_value(value);
        }
        for idx in 0..root_finalizers_len {
            if let Some(id) = self.heap.finalizers.get(idx) {
                marked_any |= self.heap.gray_value(SlotVal::userdata(id));
            }
        }
        marked_any |= Self::push_frames(&self.frames, &mut self.heap);
        marked_any |= Self::push_conts(&self.conts, &mut self.heap);
        for value in registry.into_iter().flatten() {
            marked_any |= self.heap.gray_value(value);
        }
        for value in fixed {
            marked_any |= self.heap.gray_value(value);
        }
        self.heap.count_gray();
        Ok(marked_any)
    }

    /// What a list of frames holds beyond its stack: the functions running.
    fn push_frames(frames: &[Frame], heap: &mut Heap) -> bool {
        let mut marked_any = false;
        for frame in frames {
            marked_any |= heap.gray_value(SlotVal::function(frame.function));
        }
        marked_any
    }

    /// What a list of suspended/active continuations holds: handlers, tables, keys, comparators, buffers, etc.
    fn push_conts(conts: &[Continuation], heap: &mut Heap) -> bool {
        let mut marked_any = false;
        for cont in conts {
            for root in cont.gc_roots().into_iter().flatten() {
                marked_any |= heap.gray_value(root);
            }
        }
        marked_any
    }

    pub(crate) fn gc_start(&mut self) -> Result<(), LuaError> {
        assert_eq!(self.heap.phase, Phase::Idle, "one collection at a time");
        self.gc_epoch += 1;
        self.gc_protos = 0;
        self.gc_threshold = 0;
        self.gc_atomic_stage = AtomicStage::Mark;
        self.gc_cleared_weak = false;
        self.reset_ephemerons();
        self.gc_weak_clear = None;
        self.gc_commit_base = None;
        self.heap.staged_finalizers.clear();
        self.heap.staged_weak_clears.clear();
        self.heap.gray.clear();
        self.heap.weak.clear();
        self.heap.weak_dirty = false;
        self.heap.weak_modes_dirty = false;
        self.heap.gc_finalizers_dirty = false;
        assert!(
            self.heap.partial.is_none(),
            "a collection ends with no object half traced"
        );
        self.heap.phase = Phase::Marking;
        let heap = &mut self.heap;
        heap.strings.begin_collection();
        heap.tables.begin_collection();
        heap.functions.begin_collection();
        heap.cells.begin_collection();
        heap.userdata.begin_collection();
        heap.threads.begin_collection();
        self.push_roots().map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn next_threshold(&self, live: usize) -> usize {
        self.next_runway(live)
    }

    /// Clamps the automatic GC runway when the first `__gc` finalizer or weak-value table is registered
    /// so finalizable/weak-valued workloads switch promptly from the `live / 4` to `live / 8` floor.
    #[cold]
    #[inline(never)]
    pub(crate) fn on_first_gc_or_weak_value(&mut self) {
        if !self.gc_requested && self.heap.phase == Phase::Idle {
            let live_objects = self.heap.memory.saturating_sub(self.live_overhead_bytes());
            self.gc_threshold = self.gc_threshold.min(self.next_runway(live_objects));
        }
    }

    /// Allocation runway (in newly allocated bytes) before the next automatic collection starts:
    /// `max(live_objects, MIN_THRESHOLD)` clamped to remaining headroom below `cap`, with a floor
    /// of `max(live_objects / divisor, min(cap / 4, 16 KiB))`. Uses `divisor = 8` when `__gc`
    /// finalizers exist, weak-value tables exist, or the heap is near `cap` (`cap <= 1.5 * live_objects`),
    /// and `divisor = 4` otherwise. Using `divisor = 8` near `cap` bounds peak working-set overshoot
    /// under tight caps at the cost of more frequent automatic collections while occupancy stays near `cap`.
    pub(crate) fn next_runway(&self, live_objects: usize) -> usize {
        if self.gc_stress == GcStress::Off {
            let near_cap = self.heap.cap <= live_objects.saturating_add(live_objects / 2);
            let divisor = if self.heap.has_any_gc || self.heap.has_any_weak_values || near_cap {
                8
            } else {
                4
            };
            let floor = (live_objects / divisor)
                .max((self.heap.cap / 4).min(16_384))
                .max(1);
            let target = live_objects.max(MIN_THRESHOLD);
            let spare = self.heap.cap.saturating_sub(self.heap.total_memory());
            if spare > target {
                target
            } else if !near_cap {
                target.min(spare).max(floor)
            } else {
                floor
            }
        } else {
            0
        }
    }

    /// Aborts an in-progress `Phase::Marking` cycle during `Lua::close()` without separating dead-only finalizers
    /// or sweeping any arenas, keeping unfinalized userdata in strict reverse creation order.
    pub(crate) fn abort_marking_for_close(&mut self) {
        debug_assert_eq!(self.heap.phase, Phase::Marking);
        self.heap.strings.abort_marking();
        self.heap.tables.abort_marking();
        self.heap.functions.abort_marking();
        self.heap.cells.abort_marking();
        self.heap.userdata.abort_marking();
        self.heap.threads.abort_marking();
        self.heap.count_gray();
        let parent_bytes = match &self.heap.partial {
            Some(Partial::Proto { parents, .. }) => parents.capacity() * PROTO_PARENT_BYTES,
            _ => 0,
        };
        let released = parent_bytes
            + self.heap.gray.bytes()
            + self.heap.weak.bytes()
            + self.heap.staged_finalizers.bytes()
            + self.heap.staged_weak_clears.bytes()
            + self.heap.ephemerons.bytes();
        self.heap.gray.clear();
        self.heap.gray.release();
        self.heap.weak.clear();
        self.heap.weak.release();
        self.heap.staged_finalizers.clear();
        self.heap.staged_finalizers.release();
        self.heap.staged_weak_clears.clear();
        self.heap.staged_weak_clears.release();
        self.heap.ephemerons.clear();
        self.heap.ephemerons.release();
        self.heap.memory = self.heap.memory.saturating_sub(released);
        self.heap.partial = None;
        self.heap.weak_dirty = false;
        self.heap.weak_modes_dirty = false;
        self.heap.gc_finalizers_dirty = false;
        self.heap.swept_delta = 0;
        self.heap.swept_refund = 0;
        self.heap.swept_freed_slots = 0;
        self.heap.gc_alloc = 0;
        self.gc_atomic_stage = AtomicStage::Mark;
        self.gc_cleared_weak = false;
        self.reset_ephemerons();
        self.gc_weak_clear = None;
        self.gc_commit_base = None;
        self.heap.phase = Phase::Idle;
        self.gc_threshold = self.next_runway(self.heap.memory);
    }

    /// Traces gray values until none is left (true) or `budget` work is done (false), paying fuel as it goes: no work
    /// is done that the fuel left does not pay for, and a large object is traced in pieces across calls.
    pub(super) fn trace_gray(&mut self, budget: usize) -> Result<bool, LuaError> {
        let affordable = self.affordable_work();
        let mut traced = 0usize;
        let mut small_refs = [SlotVal::NIL; 2 * SMALL_TABLE];
        let done = loop {
            let room = budget.min(affordable).saturating_sub(traced);
            if self.heap.partial.is_some() {
                if room == 0 {
                    break false;
                }
                let partial = self.heap.partial.take().expect("checked Some");
                traced += self.trace_piece(partial, room.min(TRACE_PIECE));
                continue;
            }
            let Some(&value) = self.heap.gray.last() else {
                break true;
            };
            if self.is_traced(value) {
                // Grayed again, or a value that refers to nothing: what grayed it paid for it.
                self.heap.gray.pop();
                continue;
            }
            if room == 0 {
                break false;
            }
            self.heap.gray.pop();
            let work = match self.trace_small_table(value, room, &mut small_refs) {
                Some(work) => work,
                None => {
                    let work = self.trace(value);
                    crate::work::visit(crate::work::Work::Collector, work);
                    work
                }
            };
            traced += work;
        };
        self.heap.count_gray();
        self.charge_gc_fuel((traced / GC_OBJECTS_PER_FUEL) as u64)?;
        if !done && traced < budget {
            return Err(self.out_of_fuel());
        }
        Ok(done)
    }

    /// Traces a strong table whole when its total work fits within `room` and [`SMALL_TABLE`],
    /// preserving the exact work accounting, fuel, and gray-push order of [`Self::trace`] + [`Self::trace_piece`].
    fn trace_small_table(
        &mut self,
        value: SlotVal,
        room: usize,
        refs: &mut [SlotVal; 2 * SMALL_TABLE],
    ) -> Option<usize> {
        let id = value.as_table()?;
        let heap = &mut self.heap;
        let (mt, count, items) = {
            let table = heap.tables.get_gc(id);
            (table.metatable, table.entry_count(), table.array().len())
        };
        let work = 1 + count + items.max(1);
        if work > room.min(SMALL_TABLE) {
            return None;
        }
        if let Some(mt) = mt {
            if heap.tables.get_gc(mt).meta_mode != WeakMode::Strong {
                return None;
            }
        }
        heap.tables.mark_black(id);
        if let Some(mt) = mt {
            heap.gray_value(SlotVal::table(mt));
        }
        let mut nrefs = 0usize;
        let mut has_tombstone = false;
        {
            let table = heap.tables.get_gc(id);
            for index in (0..count).rev() {
                let (key, val) = table.entry(index);
                if !val.is_nil() {
                    if key.is_gc_object() {
                        refs[nrefs] = key;
                        nrefs += 1;
                    }
                    if val.is_gc_object() {
                        refs[nrefs] = val;
                        nrefs += 1;
                    }
                } else if key.is_gc_object() {
                    has_tombstone = true;
                }
            }
            for &item in table.array() {
                if item.is_gc_object() {
                    refs[nrefs] = item;
                    nrefs += 1;
                }
            }
        }
        for &r in &refs[..nrefs] {
            heap.gray_value(r);
        }
        if has_tombstone {
            heap.weak.push_tombstone(id);
        }
        crate::work::visit(crate::work::Work::Collector, 1 + count + items);
        Some(work)
    }

    /// Whether tracing `value` would be no work: it refers to nothing, or it is already `Black`.
    fn is_traced(&self, value: SlotVal) -> bool {
        self.heap.is_black(value)
    }

    /// Traces up to `room` (at least one) units of the partly traced object; returns the work done.
    /// Every reached object is grayed via `Heap::gray_value` (`White -> Gray`, strings directly `Black`).
    fn trace_piece(&mut self, partial: Partial, room: usize) -> usize {
        let heap = &mut self.heap;
        let work = match partial {
            Partial::Table {
                id,
                entries,
                array,
                mode,
            } => {
                let entries = entries.min(heap.tables.get_gc(id).entry_count());
                if array.is_none() && entries > 0 {
                    let from = entries.saturating_sub(room);
                    match mode {
                        WeakMode::Strong => {
                            let mut has_tombstone = false;
                            for index in (from..entries).rev() {
                                // A removed key is never looked at again: its key need not stay alive.
                                let (key, value) = heap.tables.get_gc(id).entry(index);
                                if !value.is_nil() {
                                    heap.gray_value(key);
                                    heap.gray_value(value);
                                } else if key.is_gc_object() {
                                    has_tombstone = true;
                                }
                            }
                            if has_tombstone {
                                heap.weak.push_tombstone(id);
                            }
                        }
                        WeakMode::Values => {
                            // Strong keys, weak values (strings are non-collectable values).
                            for index in (from..entries).rev() {
                                let (key, value) = heap.tables.get_gc(id).entry(index);
                                if !value.is_nil() {
                                    heap.gray_value(key);
                                    if value.is_string() {
                                        heap.gray_value(value);
                                    }
                                }
                            }
                        }
                        WeakMode::Keys | WeakMode::Both => {
                            unreachable!("weak-key hash entries are handled in gc_end_marking")
                        }
                    }
                    heap.partial = Some(Partial::Table {
                        id,
                        entries: from,
                        array: None,
                        mode,
                    });
                    entries - from
                } else {
                    let array_len = heap.tables.get_gc(id).array().len();
                    let end = array.unwrap_or(array_len).min(array_len);
                    let from = end.saturating_sub(room);
                    match mode {
                        WeakMode::Strong | WeakMode::Keys => {
                            // Integer array keys are always alive, so array values of Strong and Keys tables are strong.
                            for index in from..end {
                                let value = heap.tables.get_gc(id).array()[index];
                                heap.gray_value(value);
                            }
                        }
                        WeakMode::Values => {
                            // Only string values (value semantics) are kept strongly; collectable values stay weak.
                            for index in from..end {
                                let value = heap.tables.get_gc(id).array()[index];
                                if value.is_string() {
                                    heap.gray_value(value);
                                }
                            }
                        }
                        WeakMode::Both => {
                            unreachable!("weak-both array slots are handled in clear_weak_tables")
                        }
                    }
                    heap.partial = (from > 0).then_some(Partial::Table {
                        id,
                        entries: 0,
                        array: Some(from),
                        mode,
                    });
                    end - from
                }
            }
            Partial::Thread { id, stack } => {
                let stack_len = heap.threads.get(id).stack.len();
                let end = stack.min(stack_len);
                let from = end.saturating_sub(room);
                for index in from..end {
                    let value = heap.threads.get(id).stack[index];
                    heap.gray_value(value);
                }
                heap.partial = (from > 0).then_some(Partial::Thread { id, stack: from });
                end - from
            }
            Partial::Proto {
                mut proto,
                mut const_idx,
                mut child_idx,
                mut parents,
            } => {
                let epoch = self.gc_epoch;
                let mut work = 0usize;
                let mut paused = false;
                loop {
                    if const_idx < proto.constants.len() {
                        let budget_left = room.saturating_sub(work);
                        if budget_left == 0 {
                            paused = true;
                            break;
                        }
                        let remaining = proto.constants.len() - const_idx;
                        let step = remaining.min(budget_left);
                        for &constant in &proto.constants[const_idx..const_idx + step] {
                            self.heap.gray_value(constant);
                        }
                        const_idx += step;
                        work += step;
                        if const_idx < proto.constants.len() {
                            paused = true;
                            break;
                        }
                    }
                    if child_idx < proto.protos.len() {
                        if work >= room {
                            paused = true;
                            break;
                        }
                        let child = proto.protos[child_idx].clone();
                        child_idx += 1;
                        if child.visited.load(Ordering::Relaxed) == epoch {
                            work += 1;
                            continue;
                        }
                        child.visited.store(epoch, Ordering::Relaxed);
                        self.gc_protos += child.bytes();
                        self.heap.gray_value(SlotVal::string(child.source));
                        work += 1;
                        if !child.constants.is_empty() || !child.protos.is_empty() {
                            if child_idx < proto.protos.len() {
                                let previous = parents.capacity();
                                parents.push((proto, child_idx));
                                self.heap.memory = self.heap.memory.saturating_add(
                                    (parents.capacity() - previous) * PROTO_PARENT_BYTES,
                                );
                            }
                            proto = child;
                            const_idx = 0;
                            child_idx = 0;
                        }
                        continue;
                    }
                    if let Some((parent, next_child)) = parents.pop() {
                        const_idx = parent.constants.len();
                        proto = parent;
                        child_idx = next_child;
                    } else {
                        break;
                    }
                }
                if paused {
                    self.heap.partial = Some(Partial::Proto {
                        proto,
                        const_idx,
                        child_idx,
                        parents,
                    });
                } else {
                    self.heap.memory = self
                        .heap
                        .memory
                        .saturating_sub(parents.capacity() * PROTO_PARENT_BYTES);
                }
                work
            }
        };
        crate::work::visit(crate::work::Work::Collector, work);
        // An empty remainder is one unit: the piece that finds it so.
        work.max(1)
    }

    #[inline]
    fn charge_gc_fuel(&mut self, cost: u64) -> Result<(), LuaError> {
        if !self.gc_charge_fuel {
            return Ok(());
        }
        self.charge_fuel(cost)
    }

    /// The collector work the fuel left pays for.
    fn affordable_work(&self) -> usize {
        if !self.gc_charge_fuel {
            return usize::MAX / 8;
        }
        self.heap.fuel.affordable(GC_OBJECTS_PER_FUEL)
    }

    fn out_of_fuel(&mut self) -> LuaError {
        LuaError::Limit(self.heap.fuel.exhaust())
    }

    /// The end of marking: re-scans roots, drains gray objects, reconciles weak tables whose `__mode` changed
    /// mid-marking, converges ephemerons (`__mode = "k"`) to a deterministic fixed point, separates unreachable
    /// userdata with `__gc` in reverse creation order, remarks everything transitively reachable from them (and
    /// re-converges ephemerons so weak-keyed side tables remain intact during `__gc`), and atomically clears all
    /// dead weak entries BEFORE transitioning to `Phase::Sweeping`. Out of fuel on the way, marking stays unfinished
    /// with resumable stage/cursors and the next point resumes cleanly.
    fn gc_end_marking(&mut self) -> Result<(), LuaError> {
        let marked_roots = self.push_roots()?;
        let pending_gray = !self.heap.gray.is_empty() || self.heap.partial.is_some();
        let finalizers_dirty = std::mem::take(&mut self.heap.gc_finalizers_dirty);
        if finalizers_dirty && self.gc_atomic_stage != AtomicStage::Mark {
            // A table's `__gc` field or a userdata's metatable was attached after separation started:
            // discard any uncommitted staged list, reset weak/ephemeron cursors, and re-run separation
            // over remaining unfinalized userdata in `udata_head` before clearing weak tables.
            self.reset_ephemerons();
            self.gc_weak_clear = None;
            self.heap.staged_weak_clears.clear();
            self.heap.weak_dirty = false;
            self.heap.staged_finalizers.clear();
            if matches!(
                self.gc_atomic_stage,
                AtomicStage::RemarkFinalizers { .. } | AtomicStage::ClearWeak
            ) {
                self.gc_commit_base = None;
            }
            self.gc_atomic_stage = AtomicStage::Mark;
        } else if marked_roots || self.heap.weak_dirty {
            self.reset_ephemerons();
            self.gc_weak_clear = None;
            self.heap.staged_weak_clears.clear();
            self.heap.weak_dirty = false;
            match self.gc_atomic_stage {
                AtomicStage::Mark => {}
                AtomicStage::SeparateFinalizers { .. } | AtomicStage::CommitFinalizers { .. } => {
                    // Any entries already committed in earlier slices sit ungrayed in `heap.finalizers[base..]`
                    // (excluded from `push_roots` by `gc_commit_base`); discard uncommitted staged entries and
                    // re-mark cleanly without tracing `u_new`'s metatable before `u_old` is separated.
                    self.heap.staged_finalizers.clear();
                    self.gc_atomic_stage = AtomicStage::Mark;
                }
                AtomicStage::RemarkFinalizers { .. } => {}
                AtomicStage::ClearWeak => {
                    self.gc_atomic_stage = AtomicStage::RemarkFinalizers {
                        gray_next: self.heap.finalizers.len(),
                    };
                }
            }
        } else if pending_gray {
            // An external write barrier (or interrupted ephemeron `trace_gray`) left gray work pending:
            // never resume `clear_weak_tables` past earlier weak lists, and drain woken ephemerons once
            // `trace_gray` finishes.
            match self.gc_atomic_stage {
                AtomicStage::Mark => {
                    self.gc_weak_clear = None;
                    self.heap.staged_weak_clears.clear();
                }
                AtomicStage::SeparateFinalizers { .. } | AtomicStage::CommitFinalizers { .. } => {
                    self.gc_weak_clear = None;
                    self.heap.staged_weak_clears.clear();
                    self.heap.staged_finalizers.clear();
                    self.reset_ephemerons();
                    self.gc_atomic_stage = AtomicStage::Mark;
                }
                AtomicStage::RemarkFinalizers { .. } => {
                    self.gc_weak_clear = None;
                    self.heap.staged_weak_clears.clear();
                }
                AtomicStage::ClearWeak => {
                    self.gc_weak_clear = None;
                    self.heap.staged_weak_clears.clear();
                    self.gc_atomic_stage = AtomicStage::RemarkFinalizers {
                        gray_next: self.heap.finalizers.len(),
                    };
                }
            }
        }

        if self.gc_atomic_stage == AtomicStage::Mark {
            self.drain_gray_and_reconcile_weak()?;
            self.converge_ephemerons()?;
            if self.heap.has_any_gc && self.heap.udata_head.is_some() {
                self.heap.staged_finalizers.clear();
                self.gc_atomic_stage = AtomicStage::SeparateFinalizers {
                    cursor: self.heap.udata_head,
                };
            } else if let Some(base) = self
                .gc_commit_base
                .filter(|&b| b < self.heap.finalizers.len())
            {
                self.gc_atomic_stage = AtomicStage::RemarkFinalizers { gray_next: base };
            } else {
                self.gc_commit_base = None;
                self.gc_atomic_stage = AtomicStage::ClearWeak;
            }
        }

        if let AtomicStage::SeparateFinalizers { cursor } = self.gc_atomic_stage {
            if self.separate_finalizers(cursor)? {
                self.gc_commit_base
                    .get_or_insert(self.heap.finalizers.len());
                self.gc_atomic_stage = AtomicStage::CommitFinalizers { next: 0 };
            } else if let Some(base) = self
                .gc_commit_base
                .filter(|&b| b < self.heap.finalizers.len())
            {
                self.gc_atomic_stage = AtomicStage::RemarkFinalizers { gray_next: base };
            } else {
                self.gc_commit_base = None;
                self.gc_atomic_stage = AtomicStage::ClearWeak;
            }
        }

        if let AtomicStage::CommitFinalizers { next } = self.gc_atomic_stage {
            self.commit_staged_finalizers(next)?;
            if let Some(base) = self
                .gc_commit_base
                .filter(|&b| b < self.heap.finalizers.len())
            {
                self.reset_ephemerons();
                self.gc_atomic_stage = AtomicStage::RemarkFinalizers { gray_next: base };
            } else {
                self.gc_commit_base = None;
                self.gc_atomic_stage = AtomicStage::ClearWeak;
            }
        }

        if let AtomicStage::RemarkFinalizers { gray_next } = self.gc_atomic_stage {
            self.gray_committed_finalizers(gray_next)?;
            self.gc_commit_base = None;
            self.drain_gray_and_reconcile_weak()?;
            self.converge_ephemerons()?;
            self.gc_atomic_stage = AtomicStage::ClearWeak;
        }

        debug_assert_eq!(self.gc_atomic_stage, AtomicStage::ClearWeak);
        self.clear_weak_tables()?;
        self.gc_cleared_weak = self.heap.apply_staged_weak_clears();
        // Sweep untraced internal caches before Phase::Sweeping frees dead slots so stale
        // 16-bit handles can never alias a later generation wraparound.
        for slot in &mut self.pattern_cache {
            if let Some((id, _, _)) = *slot
                && !self.heap.strings.is_live_marked(id)
            {
                *slot = None;
            }
        }
        if let Some(id) = self.next_fn
            && !self.heap.functions.is_live_marked(id)
        {
            self.next_fn = None;
        }
        if let Some(id) = self.ipairs_fn
            && !self.heap.functions.is_live_marked(id)
        {
            self.ipairs_fn = None;
        }
        // The worklists are empty until the next collection: their storage goes back, and out of the count with sweep.
        self.gc_atomic_stage = AtomicStage::Mark;
        self.reset_ephemerons();
        self.gc_weak_clear = None;
        self.gc_commit_base = None;
        self.heap.weak_dirty = false;
        self.heap.weak_modes_dirty = false;
        self.heap.gc_finalizers_dirty = false;
        self.heap.count_gray();
        self.heap.staged_finalizers.release();
        self.heap.staged_weak_clears.release();
        self.heap.ephemerons.release();
        self.heap.gray.release();
        self.heap.weak.release();
        self.heap.phase = Phase::Sweeping;
        self.gc_arena = SweepArena::Strings;
        self.gc_kept = 0;
        self.heap.swept_delta = 0;
        self.heap.swept_refund = 0;
        self.heap.swept_freed_slots = 0;
        Ok(())
    }

    /// Drains all gray objects and reconciles any weak tables whose `__mode` changed mid-marking.
    fn drain_gray_and_reconcile_weak(&mut self) -> Result<(), LuaError> {
        loop {
            let done = self.trace_gray(usize::MAX)?;
            assert!(done, "an unbounded trace ends with no gray value left");
            debug_assert!(
                self.heap.partial.is_none(),
                "an unbounded trace ends every partial object"
            );
            if !self.reconcile_weak_modes()? {
                break;
            }
            self.reset_ephemerons();
            self.gc_weak_clear = None;
            self.heap.staged_weak_clears.clear();
        }
        Ok(())
    }

    /// Walks live unfinalized userdata in reverse creation order (`udata_head` -> tail), staging unreachable
    /// userdata with non-nil `__gc` before committing them into `Heap::finalizers`.
    /// Returns `true` iff at least one finalizable userdata was staged.
    fn separate_finalizers(&mut self, mut cursor: Option<u32>) -> Result<bool, LuaError> {
        let mut walked = 0usize;
        while let Some(idx) = cursor {
            if self.payable_work(walked) == 0 {
                self.heap.count_gray();
                self.gc_atomic_stage = AtomicStage::SeparateFinalizers { cursor: Some(idx) };
                return Err(self.out_of_fuel());
            }
            self.pay_work(&mut walked, 1);
            crate::work::visit(crate::work::Work::Collector, 1);
            let next = self.heap.userdata_next(idx);
            if !self.heap.userdata_index_is_marked(idx) && self.heap.has_gc_metamethod(idx) {
                let id = self.heap.userdata.id_at(idx);
                self.heap.staged_finalizers.push(id);
            }
            cursor = next;
        }
        self.heap.count_gray();
        Ok(!self.heap.staged_finalizers.is_empty())
    }

    /// Commits `Heap::staged_finalizers[next..]` in fuel-bounded slices, unlinking each still-unreachable
    /// userdata from `udata_head`, marking it `finalized = true`, and appending it to `Heap::finalizers`.
    fn commit_staged_finalizers(&mut self, mut next: usize) -> Result<(), LuaError> {
        let total = self.heap.staged_finalizers.len();
        let mut walked = 0usize;
        while next < total {
            let remaining = total - next;
            let step = remaining.min(TRACE_PIECE).min(self.payable_work(walked));
            if step == 0 {
                self.gc_atomic_stage = AtomicStage::CommitFinalizers { next };
                return Err(self.out_of_fuel());
            }
            self.pay_work(&mut walked, step);
            crate::work::visit(crate::work::Work::Collector, step);
            let _ = self.heap.commit_staged_finalizers_range(next, next + step);
            next += step;
        }
        self.heap.staged_finalizers.clear();
        self.heap.count_gray();
        Ok(())
    }

    /// Grays all finalizers committed in this cycle (`Heap::finalizers[gray_next..]`) in fuel-bounded slices
    /// once the entire separation batch has finished committing.
    fn gray_committed_finalizers(&mut self, mut gray_next: usize) -> Result<(), LuaError> {
        let total = self.heap.finalizers.len();
        let mut walked = 0usize;
        while gray_next < total {
            let remaining = total - gray_next;
            let step = remaining.min(TRACE_PIECE).min(self.payable_work(walked));
            if step == 0 {
                self.heap.count_gray();
                self.gc_atomic_stage = AtomicStage::RemarkFinalizers { gray_next };
                return Err(self.out_of_fuel());
            }
            self.pay_work(&mut walked, step);
            crate::work::visit(crate::work::Work::Collector, step);
            for idx in gray_next..gray_next + step {
                if let Some(id) = self.heap.finalizers.get(idx) {
                    self.heap.gray_value(SlotVal::userdata(id));
                }
            }
            gray_next += step;
        }
        self.heap.count_gray();
        self.gc_atomic_stage = AtomicStage::RemarkFinalizers { gray_next: total };
        Ok(())
    }

    /// Re-checks the current `__mode` of every weak table registered during marking when metatables or `__mode`
    /// fields were modified mid-marking. Any table whose keys or values became stronger is removed from its old weak
    /// list and re-grayed so `trace_gray` re-traces it under its current mode.
    fn reconcile_weak_modes(&mut self) -> Result<bool, LuaError> {
        if !self.heap.weak_modes_dirty || !self.heap.weak.has_weak() {
            self.heap.weak_modes_dirty = false;
            return Ok(false);
        }
        let count = self.heap.weak.weak_len();
        self.charge_gc_fuel(count.div_ceil(GC_OBJECTS_PER_FUEL) as u64)?;
        crate::work::visit(crate::work::Work::Collector, count);

        let mut regrayed = false;

        // 1. Check `weak.all` first so promotions from `keys`/`values` can append directly to `weak.all`
        //    without an uncounted temporary `Vec`, preserving exact deterministic order.
        let mut write = 0;
        for read in 0..self.heap.weak.all.len() {
            let id = self.heap.weak.all[read];
            if self.heap.weak_mode(id) == WeakMode::Both {
                self.heap.weak.all[write] = id;
                write += 1;
            } else {
                if self.heap.tables.force_gray(id) {
                    self.heap.gray.push(SlotVal::table(id));
                }
                regrayed = true;
            }
        }
        self.heap.weak.all.truncate(write);

        // 2. Check `weak.keys` (ephemerons): Keys -> Both only weakens; Keys -> Strong/Values strengthens keys.
        let mut write = 0;
        for read in 0..self.heap.weak.keys.len() {
            let id = self.heap.weak.keys[read];
            match self.heap.weak_mode(id) {
                WeakMode::Keys => {
                    self.heap.weak.keys[write] = id;
                    write += 1;
                }
                WeakMode::Both => self.heap.weak.push(WeakMode::Both, id),
                WeakMode::Strong | WeakMode::Values => {
                    if self.heap.tables.force_gray(id) {
                        self.heap.gray.push(SlotVal::table(id));
                    }
                    regrayed = true;
                }
            }
        }
        self.heap.weak.keys.truncate(write);

        // 3. Check `weak.values`: Values -> Both only weakens; Values -> Strong/Keys strengthens values.
        let mut write = 0;
        for read in 0..self.heap.weak.values.len() {
            let id = self.heap.weak.values[read];
            match self.heap.weak_mode(id) {
                WeakMode::Values => {
                    self.heap.weak.values[write] = id;
                    write += 1;
                }
                WeakMode::Both => self.heap.weak.push(WeakMode::Both, id),
                WeakMode::Strong | WeakMode::Keys => {
                    if self.heap.tables.force_gray(id) {
                        self.heap.gray.push(SlotVal::table(id));
                    }
                    regrayed = true;
                }
            }
        }
        self.heap.weak.values.truncate(write);

        self.heap.count_gray();
        self.heap.weak_modes_dirty = false;
        Ok(regrayed)
    }

    /// Clears the ephemeron convergence cursor and waitlist together so no stale waiters persist.
    fn reset_ephemerons(&mut self) {
        self.gc_ephemeron = None;
        self.heap.ephemerons.clear();
    }

    /// Linear-time fixed-point convergence for ephemerons (`__mode = "k"` only): scans each weak-key table once
    /// in deterministic discovery and insertion order, indexing unmarked collectable keys in `Heap::ephemerons`
    /// so waking a key splices its dependent values onto the ready queue in O(1) time. Chains (`k1 -> k2 -> k3`)
    /// survive when `k1` is reachable; unrooted cycles (`k1 -> k2 -> k1`) remain unmarked and are cleared next.
    fn converge_ephemerons(&mut self) -> Result<(), LuaError> {
        if self.heap.weak.keys.is_empty() {
            self.reset_ephemerons();
            return Ok(());
        }
        let mut cursor = self.gc_ephemeron.unwrap_or(EphemeronCursor {
            weak_index: 0,
            entry_index: 0,
        });
        let mut walked = 0usize;
        loop {
            if self.heap.ephemerons.has_ready() {
                let mut drained = 0usize;
                let mut newly_grayed = false;
                while drained < TRACE_PIECE && self.heap.ephemerons.has_ready() {
                    if self.payable_work(walked) == 0 {
                        self.heap.count_gray();
                        self.gc_ephemeron = Some(cursor);
                        return Err(self.out_of_fuel());
                    }
                    self.pay_work(&mut walked, 1);
                    crate::work::visit(crate::work::Work::Collector, 1);
                    drained += 1;
                    let (tag, idx) = self.heap.ephemerons.pop_ready();
                    let value = self.heap.unpack_wait_value(tag, idx);
                    if self.heap.gray_value(value) {
                        newly_grayed = true;
                    }
                }
                self.heap.count_gray();
                if newly_grayed {
                    self.gc_ephemeron = Some(cursor);
                    let done = self.trace_gray(usize::MAX)?;
                    assert!(done, "an unbounded trace ends with no gray value left");
                    walked %= GC_OBJECTS_PER_FUEL;
                }
                continue;
            }
            if !self.heap.gray.is_empty() || self.heap.partial.is_some() {
                self.gc_ephemeron = Some(cursor);
                let done = self.trace_gray(usize::MAX)?;
                assert!(done, "an unbounded trace ends with no gray value left");
                walked %= GC_OBJECTS_PER_FUEL;
                continue;
            }
            if self.heap.ephemerons.is_rehashing() {
                let remaining = self.heap.ephemerons.rehash_step_remaining();
                let step = remaining.min(TRACE_PIECE).min(self.payable_work(walked));
                if step == 0 {
                    self.heap.count_gray();
                    self.gc_ephemeron = Some(cursor);
                    return Err(self.out_of_fuel());
                }
                self.pay_work(&mut walked, step);
                crate::work::visit(crate::work::Work::Collector, step);
                self.heap.ephemerons.step_rehash(step, &self.heap.hasher);
                self.heap.count_gray();
                continue;
            }
            if cursor.weak_index >= self.heap.weak.keys.len() {
                self.reset_ephemerons();
                return Ok(());
            }
            let table_id = self.heap.weak.keys[cursor.weak_index];
            let total = self.heap.tables.get(table_id).entry_count();
            if cursor.entry_index >= total {
                if total == 0 {
                    if self.payable_work(walked) == 0 {
                        self.gc_ephemeron = Some(cursor);
                        return Err(self.out_of_fuel());
                    }
                    self.pay_work(&mut walked, 1);
                    crate::work::visit(crate::work::Work::Collector, 1);
                }
                cursor.weak_index += 1;
                cursor.entry_index = 0;
                continue;
            }
            let mut visited = 0usize;
            let mut newly_grayed = false;
            while visited < TRACE_PIECE && cursor.entry_index < total {
                let (key, value) = self.heap.tables.get(table_id).entry(cursor.entry_index);
                if !value.is_nil()
                    && !self.heap.is_weak_key_alive(key)
                    && !self.heap.is_value_marked(value)
                    && self.heap.ephemerons.needs_rehash()
                {
                    if self.payable_work(walked) == 0 {
                        self.heap.count_gray();
                        self.gc_ephemeron = Some(cursor);
                        return Err(self.out_of_fuel());
                    }
                    self.heap.ephemerons.begin_rehash();
                    self.heap.count_gray();
                    break;
                }
                if self.payable_work(walked) == 0 {
                    self.heap.count_gray();
                    self.gc_ephemeron = Some(cursor);
                    return Err(self.out_of_fuel());
                }
                self.pay_work(&mut walked, 1);
                crate::work::visit(crate::work::Work::Collector, 1);
                cursor.entry_index += 1;
                visited += 1;
                if value.is_nil() {
                    continue;
                }
                if self.heap.is_weak_key_alive(key) {
                    if let Some(ks) = key.as_string() {
                        self.heap.strings.mark_black(ks);
                    }
                    if self.heap.gray_value(value) {
                        newly_grayed = true;
                    }
                } else if !self.heap.is_value_marked(value) {
                    self.heap.ephemerons.wait_on(key, value, &self.heap.hasher);
                }
            }
            self.heap.count_gray();
            if newly_grayed {
                self.gc_ephemeron = Some(cursor);
                let done = self.trace_gray(usize::MAX)?;
                assert!(done, "an unbounded trace ends with no gray value left");
                // Keep sub-fuel remainder across `trace_gray` calls so chains of 1-entry ephemeron
                // tables cannot reset `walked` and bypass fuel billing.
                walked %= GC_OBJECTS_PER_FUEL;
            }
        }
    }

    /// Clears all dead weak entries from `weak.keys`, `weak.values`, and `weak.all` in deterministic order before
    /// `Phase::Sweeping` begins, marking surviving string keys/values so `SweepArena::Strings` retains them and
    /// scrubbing unmarked keys while preserving marked keys for active `next()`/`pairs()` traversals.
    fn clear_weak_tables(&mut self) -> Result<(), LuaError> {
        if self.heap.weak.is_empty() {
            self.gc_weak_clear = None;
            return Ok(());
        }
        let mut cursor = self.gc_weak_clear.unwrap_or(WeakClearCursor {
            list: 0,
            table_index: 0,
            in_entries: false,
            slot_index: 0,
        });
        let mut walked = 0usize;
        loop {
            let (table_id, mode) = match cursor.list {
                0 => match self.heap.weak.keys.get(cursor.table_index) {
                    Some(&id) => (id, WeakMode::Keys),
                    None => {
                        cursor = WeakClearCursor {
                            list: 1,
                            table_index: 0,
                            in_entries: false,
                            slot_index: 0,
                        };
                        continue;
                    }
                },
                1 => match self.heap.weak.values.get(cursor.table_index) {
                    Some(&id) => (id, WeakMode::Values),
                    None => {
                        cursor = WeakClearCursor {
                            list: 2,
                            table_index: 0,
                            in_entries: false,
                            slot_index: 0,
                        };
                        continue;
                    }
                },
                2 => match self.heap.weak.all.get(cursor.table_index) {
                    Some(&id) => (id, WeakMode::Both),
                    None => {
                        cursor = WeakClearCursor {
                            list: 3,
                            table_index: 0,
                            in_entries: true,
                            slot_index: 0,
                        };
                        continue;
                    }
                },
                3 => match self.heap.weak.tombstones.get(cursor.table_index) {
                    Some(&id) => (id, WeakMode::Strong),
                    None => {
                        self.gc_weak_clear = None;
                        return Ok(());
                    }
                },
                _ => unreachable!("weak list index is 0, 1, 2, or 3"),
            };
            // Weak-key-only and strong tombstone tables only inspect hash entries (never array slots).
            if matches!(mode, WeakMode::Keys | WeakMode::Strong) && !cursor.in_entries {
                cursor.in_entries = true;
                cursor.slot_index = 0;
            }
            let total = if cursor.in_entries {
                self.heap.tables.get(table_id).entry_count()
            } else {
                self.heap.tables.get(table_id).array().len()
            };
            if cursor.slot_index >= total {
                if cursor.in_entries {
                    if total == 0 {
                        if self.payable_work(walked) == 0 {
                            self.gc_weak_clear = Some(cursor);
                            return Err(self.out_of_fuel());
                        }
                        self.pay_work(&mut walked, 1);
                        crate::work::visit(crate::work::Work::Collector, 1);
                    }
                    cursor.table_index += 1;
                    cursor.in_entries = false;
                    cursor.slot_index = 0;
                } else {
                    cursor.in_entries = true;
                    cursor.slot_index = 0;
                }
                continue;
            }
            let remaining = total - cursor.slot_index;
            let step = remaining.min(TRACE_PIECE).min(self.payable_work(walked));
            if step == 0 {
                self.gc_weak_clear = Some(cursor);
                return Err(self.out_of_fuel());
            }
            self.pay_work(&mut walked, step);
            crate::work::visit(crate::work::Work::Collector, step);
            let end = cursor.slot_index + step;
            if !cursor.in_entries {
                for idx in cursor.slot_index..end {
                    let value = self.heap.tables.get(table_id).array()[idx];
                    if value.is_nil() {
                        continue;
                    }
                    if !self.heap.is_weak_value_alive(value) {
                        self.heap.staged_weak_clears.push(StagedWeakClear {
                            table: table_id,
                            index: idx as u32,
                            flags: 0,
                        });
                    } else if let Some(s) = value.as_string() {
                        self.heap.strings.mark_black(s);
                    }
                }
            } else {
                match mode {
                    WeakMode::Keys => {
                        for idx in cursor.slot_index..end {
                            let (key, value) = self.heap.tables.get(table_id).entry(idx);
                            if value.is_nil() {
                                if key.is_gc_object() && !self.heap.is_value_live_marked(key) {
                                    self.heap.staged_weak_clears.push(StagedWeakClear {
                                        table: table_id,
                                        index: idx as u32,
                                        flags: 1 | 2,
                                    });
                                }
                                continue;
                            }
                            if !self.heap.is_weak_key_alive(key) {
                                self.heap.staged_weak_clears.push(StagedWeakClear {
                                    table: table_id,
                                    index: idx as u32,
                                    flags: 1 | 2,
                                });
                            }
                        }
                    }
                    WeakMode::Values => {
                        for idx in cursor.slot_index..end {
                            let (key, value) = self.heap.tables.get(table_id).entry(idx);
                            if value.is_nil() {
                                if key.is_gc_object() && !self.heap.is_value_live_marked(key) {
                                    self.heap.staged_weak_clears.push(StagedWeakClear {
                                        table: table_id,
                                        index: idx as u32,
                                        flags: 1 | 2,
                                    });
                                }
                                continue;
                            }
                            if !self.heap.is_weak_value_alive(value) {
                                self.heap.staged_weak_clears.push(StagedWeakClear {
                                    table: table_id,
                                    index: idx as u32,
                                    flags: 1,
                                });
                            } else if let Some(s) = value.as_string() {
                                self.heap.strings.mark_black(s);
                            }
                        }
                    }
                    WeakMode::Both => {
                        for idx in cursor.slot_index..end {
                            let (key, value) = self.heap.tables.get(table_id).entry(idx);
                            if value.is_nil() {
                                if key.is_gc_object() && !self.heap.is_value_live_marked(key) {
                                    self.heap.staged_weak_clears.push(StagedWeakClear {
                                        table: table_id,
                                        index: idx as u32,
                                        flags: 1 | 2,
                                    });
                                }
                                continue;
                            }
                            let k_alive = self.heap.is_weak_key_alive(key);
                            let v_alive = self.heap.is_weak_value_alive(value);
                            if !k_alive || !v_alive {
                                let key_marked = match key.as_string() {
                                    Some(s) => self.heap.strings.is_marked(s),
                                    None => k_alive,
                                };
                                self.heap.staged_weak_clears.push(StagedWeakClear {
                                    table: table_id,
                                    index: idx as u32,
                                    flags: 1 | if !key_marked { 2 } else { 0 },
                                });
                            } else {
                                if let Some(s) = key.as_string() {
                                    self.heap.strings.mark_black(s);
                                }
                                if let Some(s) = value.as_string() {
                                    self.heap.strings.mark_black(s);
                                }
                            }
                        }
                    }
                    WeakMode::Strong => {
                        for idx in cursor.slot_index..end {
                            let (key, value) = self.heap.tables.get(table_id).entry(idx);
                            if value.is_nil()
                                && key.is_gc_object()
                                && !self.heap.is_value_live_marked(key)
                            {
                                self.heap.staged_weak_clears.push(StagedWeakClear {
                                    table: table_id,
                                    index: idx as u32,
                                    flags: 1 | 2 | 4,
                                });
                            }
                        }
                    }
                }
            }
            self.heap.count_gray();
            cursor.slot_index = end;
        }
    }

    /// Sweeps up to `budget` slots, arena after arena, each step paid before it is walked (4 slots a fuel, rounded
    /// down over the whole sweep step); ends each arena as soon as its last slot is swept (shrinking the string index
    /// when that is paid for too), and the sweep with the last. Out of fuel, it stops between two steps, in a state
    /// the next point resumes.
    fn gc_sweep(&mut self, budget: usize) -> Result<(), LuaError> {
        let mut walked = 0usize;
        loop {
            while self.gc_arena != SweepArena::Done && self.gc_arena_swept(&mut walked) {
                self.gc_arena = self.gc_arena.next();
            }
            if self.gc_arena == SweepArena::Done {
                return self.gc_end_sweep();
            }
            if walked >= budget {
                return Ok(());
            }
            let unswept = match_arena!(self, a => a.unswept(), done => 0);
            let step = (budget - walked)
                .min(unswept)
                .min(self.payable_work(walked));
            if step == 0 {
                return Err(self.out_of_fuel());
            }
            self.pay_work(&mut walked, step);
            let heap = &mut self.heap;
            let (kept, slots, freed_slot_bytes) = match self.gc_arena {
                SweepArena::Strings => {
                    let (kept, slots, freed) = heap.sweep_strings(step);
                    (kept, slots, freed * crate::heap::STRING_OVERHEAD)
                }
                SweepArena::Tables => {
                    let (kept, slots, freed) = heap.tables.sweep(step, Table::bytes, |_, _| ());
                    heap.refresh_arena_slack();
                    (kept, slots, freed * crate::heap::TABLE_SIZE)
                }
                SweepArena::Functions => {
                    let (kept, slots, freed) =
                        heap.functions.sweep(step, Function::bytes, |_, _| ());
                    heap.refresh_arena_slack();
                    (kept, slots, freed * crate::heap::FUNCTION_SIZE)
                }
                SweepArena::Cells => {
                    let (kept, slots, freed) =
                        heap.cells
                            .sweep(step, |_| crate::heap::CELL_SIZE, |_, _| ());
                    heap.refresh_arena_slack();
                    (kept, slots, freed * crate::heap::CELL_SIZE)
                }
                SweepArena::Userdata => {
                    let (kept, slots, freed) = heap.sweep_userdata(step);
                    (kept, slots, freed * crate::heap::USERDATA_SIZE)
                }
                SweepArena::Threads => {
                    let current = self.current.index() as usize;
                    debug_assert_eq!(
                        self.cont_extra,
                        self.conts
                            .iter()
                            .map(Continuation::extra_bytes)
                            .sum::<usize>(),
                        "running thread cont_extra accounting matches live continuations"
                    );
                    let running_bytes = THREAD_BYTES
                        + self.stack.capacity() * SLOT_BYTES
                        + self.frames.capacity() * FRAME_BYTES
                        + self.conts.capacity() * CONT_BYTES
                        + self.cont_extra;
                    let (kept, slots, freed) = heap.threads.sweep_indexed(
                        step,
                        |index, thread| {
                            if index == current {
                                running_bytes
                            } else {
                                debug_assert_eq!(
                                    thread.cont_extra,
                                    thread
                                        .conts
                                        .iter()
                                        .map(Continuation::extra_bytes)
                                        .sum::<usize>(),
                                    "suspended thread cont_extra accounting matches live continuations"
                                );
                                thread.bytes()
                            }
                        },
                        |_, _| (),
                    );
                    heap.refresh_arena_slack();
                    (kept, slots, freed * THREAD_BYTES)
                }
                SweepArena::Done => (0, 0, 0),
            };
            debug_assert_eq!(slots, step, "a paid step walks every slot it paid for");
            crate::work::visit(crate::work::Work::Collector, slots);
            self.heap.swept_freed_slots =
                self.heap.swept_freed_slots.saturating_add(freed_slot_bytes);
            self.gc_kept += kept;
        }
    }

    /// The collector's units of work (4 a fuel, rounded down over a run of them) the fuel left pays for, after a run
    /// that already did `done` units and paid for them.
    fn payable_work(&self, done: usize) -> usize {
        if !self.gc_charge_fuel {
            return usize::MAX / 8;
        }
        let paid = done / GC_OBJECTS_PER_FUEL;
        let left = usize::try_from(self.heap.fuel.left).unwrap_or(usize::MAX);
        left.saturating_add(paid)
            .saturating_mul(GC_OBJECTS_PER_FUEL)
            .saturating_add(GC_OBJECTS_PER_FUEL - 1)
            .saturating_sub(done)
    }

    /// Pays for `units` more of a run that did `done` units: never fails for `units` up to `payable_work(done)`.
    fn pay_work(&mut self, done: &mut usize, units: usize) {
        if !self.gc_charge_fuel {
            *done += units;
            return;
        }
        let owed = (*done + units) / GC_OBJECTS_PER_FUEL - *done / GC_OBJECTS_PER_FUEL;
        self.heap.fuel.left -= owed as u64;
        *done += units;
    }

    fn shrink_swept_arena(&mut self, walked: &mut usize) {
        if !self.gc_shrink {
            return;
        }
        let Some(work) = match_arena!(self, a => a.reclaim_work(false), done => None) else {
            return;
        };
        if work > self.payable_work(*walked) {
            return;
        }
        self.pay_work(walked, work);
        crate::work::visit(crate::work::Work::Collector, work);
        let slack_before = self.heap.arena_slack();
        match_arena!(self, a => a.shrink(), done => {});
        self.heap.refresh_arena_slack();
        self.heap.refresh_hot_arena_mode();
        let slack_after = self.heap.arena_slack();
        self.heap.swept_freed_slots = self
            .heap
            .swept_freed_slots
            .saturating_sub(slack_before.saturating_sub(slack_after));
    }

    /// When the arena being swept is done: counts its storage (and what goes with it), ends its sweep and returns
    /// true; false while it has slots left. Shrinking the string index or arena walks it: done, paid before as part of
    /// the run `walked` counts, when the fuel left pays for it, else left for another collection.
    fn gc_arena_swept(&mut self, walked: &mut usize) -> bool {
        if !match_arena!(self, a => a.is_swept(), done => false) {
            return false;
        }
        if self.gc_arena == SweepArena::Strings {
            let size = self.heap.intern_size();
            if self.heap.shrinkable_intern() && size <= self.payable_work(*walked) {
                self.pay_work(walked, size);
                crate::work::visit(crate::work::Work::Collector, size);
                self.heap.shrink_intern();
            }
        }
        self.shrink_swept_arena(walked);
        let heap = &mut self.heap;
        let storage = match self.gc_arena {
            SweepArena::Strings => {
                heap.strings.finish_sweep();
                heap.intern_size() * crate::heap::INTERN_ENTRY
            }
            SweepArena::Tables => {
                heap.tables.finish_sweep();
                0
            }
            SweepArena::Functions => {
                heap.functions.finish_sweep();
                0
            }
            SweepArena::Cells => {
                heap.cells.finish_sweep();
                0
            }
            SweepArena::Userdata => {
                heap.userdata.finish_sweep();
                0
            }
            // Each thread's stack and frames (including the running thread's) were counted when its slot was swept.
            SweepArena::Threads => {
                if self.gc_shrink {
                    self.root_slots.shrink_empty();
                }
                if self.gc_shrink && heap.finalizers.is_empty() && heap.finalizers.bytes() > 0 {
                    let _ = heap.finalizers.release_bytes();
                }
                heap.threads.finish_sweep();
                self.gc_auxiliary_storage()
            }
            SweepArena::Done => unreachable!("checked above"),
        };
        self.gc_kept += storage;
        true
    }

    fn gc_auxiliary_storage(&self) -> usize {
        self.heap.gray.bytes()
            + self.heap.weak.bytes()
            + self.heap.finalizers.bytes()
            + self.heap.staged_finalizers.bytes()
            + self.heap.staged_weak_clears.bytes()
            + self.heap.ephemerons.bytes()
            + self.pinned.capacity() * SLOT_BYTES
            + self.temp_roots.capacity() * SLOT_BYTES
            + self.root_slots.bytes()
    }

    fn live_overhead_bytes(&self) -> usize {
        self.heap.intern_size() * crate::heap::INTERN_ENTRY + self.gc_auxiliary_storage()
    }

    /// Bytes currently reclaimable from empty arena pages, unused free-list capacity, and oversized
    /// string-intern storage without affecting live objects.
    fn reclaimable_cap_bytes(&self) -> usize {
        let slot_reclaim = self
            .heap
            .tables
            .reclaimable_empty_slots(false)
            .saturating_mul(crate::heap::TABLE_SIZE)
            .saturating_add(
                self.heap
                    .strings
                    .reclaimable_empty_slots(false)
                    .saturating_mul(crate::heap::STRING_OVERHEAD),
            )
            .saturating_add(
                self.heap
                    .functions
                    .reclaimable_empty_slots(false)
                    .saturating_mul(crate::heap::FUNCTION_SIZE),
            )
            .saturating_add(
                self.heap
                    .cells
                    .reclaimable_empty_slots(false)
                    .saturating_mul(crate::heap::CELL_SIZE),
            )
            .saturating_add(
                self.heap
                    .userdata
                    .reclaimable_empty_slots(false)
                    .saturating_mul(crate::heap::USERDATA_SIZE),
            )
            .saturating_add(
                self.heap
                    .threads
                    .reclaimable_empty_slots(false)
                    .saturating_mul(THREAD_BYTES),
            );
        let free_reclaim = self
            .heap
            .tables
            .excess_free_capacity()
            .saturating_add(self.heap.strings.excess_free_capacity())
            .saturating_add(self.heap.functions.excess_free_capacity())
            .saturating_add(self.heap.cells.excess_free_capacity())
            .saturating_add(self.heap.userdata.excess_free_capacity())
            .saturating_add(self.heap.threads.excess_free_capacity())
            .saturating_mul(4);
        slot_reclaim
            .saturating_add(free_reclaim)
            .saturating_add(self.heap.cap_intern_reclaim_bytes())
    }

    /// Reclaims oversized auxiliary/intern storage and empty arena pages when enforcing `cap` or `ceiling`.
    ///
    /// Subtracting reclaimed `aux`/`intern` bytes from `self.gc_kept` keeps recount invariants exact if trimming
    /// pauses for fuel; empty-page reclamation reduces `heap.arena_slack()` directly.
    fn reclaim_storage_for_cap(
        &mut self,
        mut live: usize,
        ceiling: usize,
    ) -> Result<usize, LuaError> {
        let mut walked = 0usize;
        let max_call_work = self
            .limits
            .fuel_per_call
            .min(self.limits.fuel_per_tick)
            .saturating_mul(GC_OBJECTS_PER_FUEL as u64);

        let aux_before = self.gc_auxiliary_storage();
        self.root_slots.shrink_empty();
        if self.heap.finalizers.is_empty() && self.heap.finalizers.bytes() > 0 {
            let _ = self.heap.finalizers.release_bytes();
        }
        let aux_reclaimed = aux_before.saturating_sub(self.gc_auxiliary_storage());
        if aux_reclaimed > 0 {
            self.gc_kept = self.gc_kept.saturating_sub(aux_reclaimed);
            live = live.saturating_sub(aux_reclaimed);
        }

        // Shrink the string intern index when oversized (down to minimum legal power of two under cap pressure).
        let intern_reclaim = self.heap.cap_intern_reclaim_bytes();
        let total_now = live.saturating_add(self.heap.arena_slack());
        if intern_reclaim > 0
            && (live > self.heap.cap
                || total_now.saturating_add(self.heap.transient) > ceiling
                || total_now > self.heap.cap
                || self.gc_reclaim_slack)
        {
            let size = self.heap.intern_size();
            if size <= self.payable_work(walked) {
                let before = self.heap.intern_size() * crate::heap::INTERN_ENTRY;
                self.pay_work(&mut walked, size);
                crate::work::visit(crate::work::Work::Collector, size);
                self.heap.shrink_intern_for_cap();
                let delta =
                    before.saturating_sub(self.heap.intern_size() * crate::heap::INTERN_ENTRY);
                self.gc_kept = self.gc_kept.saturating_sub(delta);
                live = live.saturating_sub(delta);
            } else if (size as u64) <= max_call_work {
                return Err(self.out_of_fuel());
            }
        }

        // If actual live memory already fails the active cap/ceiling check, reclaiming empty arena pages cannot
        // save this collection: fail fast with `Limit::Memory`.
        if live.saturating_add(self.heap.transient) > ceiling
            || (self.gc_strict_cap && live > self.heap.cap)
        {
            return Ok(live);
        }

        let total_now = live.saturating_add(self.heap.arena_slack());
        let aggressive =
            total_now.saturating_add(self.heap.transient) > ceiling || self.gc_reclaim_slack;
        if !aggressive && total_now <= self.heap.cap {
            return Ok(live);
        }

        macro_rules! reclaim_arena {
            ($arena:expr) => {
                if let Some(work) = $arena.reclaim_work(aggressive) {
                    if work <= self.payable_work(walked) {
                        self.pay_work(&mut walked, work);
                        crate::work::visit(crate::work::Work::Collector, work);
                        $arena.reclaim_empty_pages(aggressive);
                        self.heap.refresh_arena_slack();
                        self.heap.refresh_hot_arena_mode();
                    } else if (work as u64) <= max_call_work {
                        return Err(self.out_of_fuel());
                    }
                }
            };
        }

        reclaim_arena!(self.heap.tables);
        reclaim_arena!(self.heap.strings);
        reclaim_arena!(self.heap.functions);
        reclaim_arena!(self.heap.cells);
        reclaim_arena!(self.heap.userdata);
        reclaim_arena!(self.heap.threads);

        Ok(live)
    }

    /// The end of the sweep: live memory is what was kept, plus only what was charged in already-swept arenas/slots.
    /// Empty arena pages are dropped when retained storage exceeds `cap` or on explicit/OOM reclamation, keeping
    /// cross-arena headroom open and RSS aligned with live memory.
    fn gc_end_sweep(&mut self) -> Result<(), LuaError> {
        self.heap.release_quarantines();
        let ceiling = self.heap.cap.saturating_add(self.heap.cap / 4);
        let mut live = (self.gc_kept + self.gc_protos + self.heap.swept_delta)
            .saturating_sub(self.heap.swept_refund);
        let total = live.saturating_add(self.heap.arena_slack());
        if live > self.heap.cap
            || total.saturating_add(self.heap.transient) > ceiling
            || total > self.heap.cap
            || self.gc_reclaim_slack
        {
            live = self.reclaim_storage_for_cap(live, ceiling)?;
        }
        let total = live.saturating_add(self.heap.arena_slack());
        let live_objects = live.saturating_sub(self.live_overhead_bytes());
        let strict_cap = self.gc_strict_cap;
        self.heap.memory = live;
        self.gc_last_live = live;
        self.heap.swept_delta = 0;
        self.heap.swept_refund = 0;
        self.heap.swept_freed_slots = 0;
        self.heap.gc_alloc = 0;
        self.heap.phase = Phase::Idle;
        self.sweep_proto_pool();
        self.gc_shrink = false;
        self.gc_reclaim_slack = false;
        self.gc_strict_cap = false;
        if total <= self.heap.cap {
            self.gc_oom_recovered = false;
        }
        self.heap.ceiling_dirty = total.saturating_add(self.heap.transient) > ceiling;
        if let Some(cache) = self.run_cache.as_mut() {
            cache.clear(self.gc_epoch);
        }
        self.gc_threshold = if self.gc_requested {
            0
        } else {
            self.next_runway(live_objects)
        };
        let defer_for_finalizers =
            !strict_cap && self.finalizer_depth == 0 && !self.heap.finalizers.is_empty();
        if (!defer_for_finalizers && live > self.heap.cap)
            || total.saturating_add(self.heap.transient) > ceiling
        {
            return Err(LuaError::Limit(Limit::Memory));
        }
        Ok(())
    }

    // --- userdata `__gc` finalization ------------------------------------------------------------------------

    /// Drains all committed pending `__gc` finalizers in reverse creation order under the active fuel and
    /// recursion limits. Propagates Lua runtime errors (matching PUC Lua 5.1) while keeping any remaining
    /// finalizers safely rooted for subsequent collections.
    pub(crate) fn run_finalizers(&mut self) -> Result<(), LuaError> {
        if self.heap.finalizers.is_empty() {
            return Ok(());
        }
        self.check_active()?;
        if self.heap.phase != Phase::Idle {
            return Ok(());
        }
        self.with_finalizer_scope(|vm| {
            while vm.invoke_next_finalizer()? {}
            vm.release_empty_finalizers();
            Ok(())
        })
    }

    /// Runs at most one committed pending `__gc` finalizer (for `gc_step`). Returns `true` iff no pending
    /// finalizers remain afterwards.
    pub(crate) fn run_one_finalizer(&mut self) -> Result<bool, LuaError> {
        if self.heap.finalizers.is_empty() {
            return Ok(true);
        }
        self.check_active()?;
        if self.heap.phase != Phase::Idle {
            return Ok(false);
        }
        self.with_finalizer_scope(|vm| {
            let _ = vm.invoke_next_finalizer()?;
            vm.release_empty_finalizers();
            Ok(vm.heap.finalizers.is_empty())
        })
    }

    /// Runs all remaining unfinalized userdata `__gc` finalizers during state teardown (`Lua::close` / `lua_close`),
    /// in strict reverse creation order, catching and ignoring Lua runtime errors so remaining finalizers still run,
    /// while strictly enforcing fuel and pass bounds (`MAX_CLOSE_PASSES`) so hostile finalizers cannot hang teardown.
    pub(crate) fn close_finalizers(&mut self) -> Result<(), LuaError> {
        const MAX_CLOSE_PASSES: usize = 10;
        self.check_active()?;
        self.gc_requested = false;
        for _ in 0..MAX_CLOSE_PASSES {
            // An earlier pass's finalizer may have started an incremental GC cycle:
            // abort `Phase::Marking` without separating dead-only finalizers, or finish `Phase::Sweeping`
            // so no condemned objects remain before close separation.
            match self.heap.phase {
                Phase::Idle => {}
                Phase::Marking => self.abort_marking_for_close(),
                Phase::Sweeping => match self.gc_complete() {
                    Ok(()) | Err(LuaError::Limit(Limit::Memory)) => {}
                    Err(other) => return Err(other),
                },
            }
            let had_pending = !self.heap.finalizers.is_empty();
            self.separate_all_unfinalized_for_close()?;
            if had_pending && self.heap.finalizers.len() > 1 {
                let n = self.heap.finalizers.len();
                let work = n.saturating_mul(usize::BITS as usize - n.leading_zeros() as usize);
                self.charge_gc_fuel((work / GC_OBJECTS_PER_FUEL) as u64)?;
                self.heap
                    .finalizers
                    .sort_by_reverse_creation(&self.heap.userdata);
            }
            if self.heap.finalizers.is_empty() {
                break;
            }
            self.run_finalizers_protected()?;
        }
        self.release_empty_finalizers();
        Ok(())
    }

    /// Moves all currently live unfinalized userdata with non-nil `__gc` from `udata_head` into `finalizers`
    /// in reverse creation order, paying collector fuel per userdata inspected.
    fn separate_all_unfinalized_for_close(&mut self) -> Result<(), LuaError> {
        debug_assert_eq!(
            self.heap.phase,
            Phase::Idle,
            "close separation must not run while condemned objects or marking cursors exist"
        );
        if !self.heap.has_any_gc {
            return Ok(());
        }
        let mut cursor = self.heap.udata_head;
        let mut walked = 0usize;
        while let Some(idx) = cursor {
            if self.payable_work(walked) == 0 {
                return Err(self.out_of_fuel());
            }
            self.pay_work(&mut walked, 1);
            crate::work::visit(crate::work::Work::Collector, 1);
            let next = self.heap.userdata_next(idx);
            self.heap.separate_one_for_close(idx);
            cursor = next;
        }
        Ok(())
    }

    /// Drains `self.heap.finalizers` with each finalizer wrapped in `protect` (ignoring runtime errors,
    /// propagating `LuaError::Limit`).
    fn run_finalizers_protected(&mut self) -> Result<(), LuaError> {
        if self.heap.finalizers.is_empty() {
            return Ok(());
        }
        self.with_finalizer_scope(|vm| {
            loop {
                let saved_top = vm.top;
                let saved_site = vm.call_site;
                match vm.protect(Vm::invoke_next_finalizer)? {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => {
                        vm.top = saved_top;
                        vm.call_site = saved_site;
                    }
                }
            }
            vm.release_empty_finalizers();
            Ok(())
        })
    }

    /// Only finalizer execution enters Lua during unmetered host GC. Nested calls share that
    /// frame's budget, and a top-level host operation debits the tick for the script it ran.
    fn with_finalizer_scope<T>(
        &mut self,
        f: impl FnOnce(&mut Vm) -> Result<T, LuaError>,
    ) -> Result<T, LuaError> {
        self.with_metered_lua_fuel(|vm| {
            let guard = FinalizerGuard::enter(vm)?;
            f(guard.vm)
        })
    }

    /// Looks up the current `__gc` metamethod on `ud`'s metatable (fresh at invocation time, matching Lua 5.1 / LuaJIT).
    fn finalizer_metamethod(&self, ud: LocalHandle) -> SlotVal {
        match self.heap.userdata.get(ud).metatable {
            Some(mt) => self.heap.raw_get(mt, SlotVal::string(self.names.gc)),
            None => SlotVal::NIL,
        }
    }

    /// Pops and executes the next non-nil `__gc` finalizer from `self.heap.finalizers`.
    /// Returns `Ok(true)` if a finalizer was invoked, `Ok(false)` if the queue became empty.
    fn invoke_next_finalizer(&mut self) -> Result<bool, LuaError> {
        let mut skipped = 0usize;
        let (tm, ud, saved_slot) = loop {
            let Some(&ud) = self.heap.finalizers.front() else {
                return Ok(false);
            };
            let tm = self.finalizer_metamethod(ud);
            if tm.is_nil() {
                if self.payable_work(skipped) == 0 {
                    return Err(self.out_of_fuel());
                }
                self.pay_work(&mut skipped, 1);
                crate::work::visit(crate::work::Work::Collector, 1);
                let _ = self.heap.finalizers.pop_front();
                continue;
            }
            // Charge entry fuel and reserve stack space BEFORE popping `ud` so fuel/memory exhaustion
            // before invocation leaves `ud` safely rooted at the front of `finalizers`.
            self.charge_fuel(4)?;
            crate::work::visit(crate::work::Work::Steps, 4);
            let saved_slot = self.stack.len();
            self.reserve_stack_rooted(saved_slot + 2, &[tm])?;
            let ud = self
                .heap
                .finalizers
                .pop_front()
                .expect("checked front above");
            break (tm, ud, saved_slot);
        };
        let saved_top = self.top;
        let saved_frames = self.frames.len();
        let saved_conts = self.conts.len();
        let saved_site = self.call_site;
        self.stack.push(tm);
        self.stack.push(SlotVal::userdata(ud));
        let result = self.call_value_as(saved_slot, 1, CallSite::Native);
        self.call_site = saved_site;
        match result {
            Ok(_) => {
                self.stack.truncate(saved_slot);
                self.top = saved_top;
                if self.yielding {
                    self.yielding = false;
                    return Err(self.error(YIELD_BOUNDARY_ERROR));
                }
                Ok(true)
            }
            Err(err) => {
                if self.frames.len() == saved_frames && self.conts.len() == saved_conts {
                    self.stack.truncate(saved_slot);
                    self.top = saved_top;
                }
                Err(err)
            }
        }
    }

    fn release_empty_finalizers(&mut self) {
        if self.heap.finalizers.is_empty() && self.heap.phase != Phase::Sweeping {
            let released = self.heap.finalizers.release_bytes();
            self.heap.memory = self.heap.memory.saturating_sub(released);
        }
    }

    /// Marks one value `Black` and grays what it refers to; returns the work it was (0 for a value already `Black`).
    pub(super) fn trace(&mut self, value: SlotVal) -> usize {
        let heap = &mut self.heap;
        match value.decode() {
            SlotKind::String(s) => usize::from(heap.strings.mark_black(s)),
            SlotKind::Table(t) => {
                if !heap.tables.mark_black(t) {
                    return 0;
                }
                let (mt, entries, array_len) = {
                    let table = heap.tables.get_gc(t);
                    (table.metatable, table.entry_count(), table.array().len())
                };
                if let Some(mt) = mt {
                    heap.gray_value(SlotVal::table(mt));
                }
                let mode = heap.weak_mode(t);
                match mode {
                    WeakMode::Strong => {
                        heap.partial = Some(Partial::Table {
                            id: t,
                            entries,
                            array: None,
                            mode: WeakMode::Strong,
                        });
                    }
                    WeakMode::Values => {
                        heap.weak.push(WeakMode::Values, t);
                        heap.partial = Some(Partial::Table {
                            id: t,
                            entries,
                            array: None,
                            mode: WeakMode::Values,
                        });
                    }
                    WeakMode::Keys => {
                        heap.weak.push(WeakMode::Keys, t);
                        if array_len > 0 {
                            heap.partial = Some(Partial::Table {
                                id: t,
                                entries: 0,
                                array: Some(array_len),
                                mode: WeakMode::Keys,
                            });
                        }
                    }
                    WeakMode::Both => {
                        heap.weak.push(WeakMode::Both, t);
                    }
                }
                1
            }
            SlotKind::Function(f) => {
                if !heap.functions.mark_black(f) {
                    return 0;
                }
                match heap.functions.get_gc(f) {
                    Function::Lua {
                        proto,
                        upvalues,
                        env,
                    } => {
                        let len = upvalues.len();
                        let env = *env;
                        let proto = (proto.visited.load(Ordering::Relaxed) != self.gc_epoch)
                            .then(|| proto.clone());
                        for i in 0..len {
                            let uv = match heap.functions.get_gc(f) {
                                Function::Lua { upvalues, .. } => upvalues.as_slice()[i],
                                Function::Native { .. } => unreachable!("checked Lua"),
                            };
                            heap.gray_value(uv);
                        }
                        heap.gray_value(SlotVal::table(env));
                        let proto_work = if let Some(proto) = proto {
                            proto.visited.store(self.gc_epoch, Ordering::Relaxed);
                            self.gc_protos += proto.bytes();
                            heap.gray_value(SlotVal::string(proto.source));
                            if !proto.constants.is_empty() || !proto.protos.is_empty() {
                                heap.partial = Some(Partial::Proto {
                                    proto,
                                    const_idx: 0,
                                    child_idx: 0,
                                    parents: Vec::new(),
                                });
                            }
                            1
                        } else {
                            0
                        };
                        1 + len + proto_work
                    }
                    Function::Native { upvalues, .. } => {
                        let len = upvalues.len();
                        for i in 0..len {
                            let uv = match heap.functions.get(f) {
                                Function::Native { upvalues, .. } => upvalues[i],
                                Function::Lua { .. } => unreachable!("checked native"),
                            };
                            heap.gray_value(uv);
                        }
                        1 + len
                    }
                }
            }
            SlotKind::Cell(c) => {
                if !heap.cells.mark_black(c) {
                    return 0;
                }
                let inner = *heap.cells.get_gc(c);
                heap.gray_value(inner);
                1
            }
            SlotKind::Userdata(u) => {
                if !heap.userdata.mark_black(u) {
                    return 0;
                }
                let (mt, env, extra) = {
                    let ud = heap.userdata.get_gc(u);
                    let extra = ud
                        .data
                        .downcast_ref::<crate::stdlib::buffer::StringBuffer>()
                        .map(crate::stdlib::buffer::StringBuffer::gc_roots);
                    (ud.metatable, ud.env, extra)
                };
                if let Some(mt) = mt {
                    heap.gray_value(SlotVal::table(mt));
                }
                if let Some(env) = env {
                    heap.gray_value(SlotVal::table(env));
                }
                let mut work = 1;
                if let Some(roots) = extra {
                    for root in roots.into_iter().flatten() {
                        heap.gray_value(root);
                        work += 1;
                    }
                }
                work
            }
            SlotKind::Thread(t) => {
                if !heap.threads.mark_black(t) {
                    return 0;
                }
                // Frames and continuations are bounded by the call depth; the stack, as large as the frames'
                // registers, goes in pieces.
                // The coroutine that resumed this one needs no edge: the call that resumed it holds this coroutine
                // (or the function `wrap` made) in its own stack, which is a root or reached in turn from main's.
                let (frame_count, cont_count, stack_len, env) = {
                    let thread = heap.threads.get(t);
                    (
                        thread.frames.len(),
                        thread.conts.len(),
                        thread.stack.len(),
                        thread.env,
                    )
                };
                if let Some(env) = env {
                    heap.gray_value(SlotVal::table(env));
                }
                for i in 0..frame_count {
                    let function = heap.threads.get(t).frames[i].function;
                    heap.gray_value(SlotVal::function(function));
                }
                let mut cont_work = 0;
                for i in 0..cont_count {
                    let cont = &heap.threads.get(t).conts[i];
                    cont_work += cont.gc_work();
                    let roots = cont.gc_roots();
                    for root in roots.into_iter().flatten() {
                        heap.gray_value(root);
                    }
                }
                heap.partial = Some(Partial::Thread {
                    id: t,
                    stack: stack_len,
                });
                1 + frame_count + cont_work
            }
            SlotKind::Nil | SlotKind::Boolean(_) | SlotKind::Number(_) => 0,
        }
    }
}

/// RAII scope guarding `native_depth`, `finalizer_depth`, and fuel clamping during `__gc` finalizer execution.
struct FinalizerGuard<'a> {
    vm: &'a mut Vm,
    prev_native_depth: u32,
    prev_finalizer_depth: u32,
}

impl<'a> FinalizerGuard<'a> {
    fn enter(vm: &'a mut Vm) -> Result<Self, LuaError> {
        let prev_native_depth = vm.native_depth;
        vm.enter_native()?;
        let prev_finalizer_depth = vm.finalizer_depth;
        vm.finalizer_depth += 1;
        Ok(Self {
            vm,
            prev_native_depth,
            prev_finalizer_depth,
        })
    }
}

impl Drop for FinalizerGuard<'_> {
    fn drop(&mut self) {
        self.vm.native_depth = self.prev_native_depth;
        self.vm.finalizer_depth = self.prev_finalizer_depth;
    }
}

#[cfg(test)]
mod tests {
    use super::{Continuation, Frame, SlotVal, Vm};
    use crate::vm::cont::ContKind;
    use crate::{Keys, Limits, Lua, Value};

    #[test]
    fn frames_and_continuations_signal_new_gray_functions_once() {
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash: [193, 271],
                random: 0,
            },
        )
        .unwrap();
        let functions = lua
            .exec("mark_progress", b"return function() end, function() end")
            .unwrap();
        let [Value::Function(body), Value::Function(handler)] = functions.as_slice() else {
            panic!("expected two Lua functions");
        };
        let frame = Frame {
            function: body.to_local(),
            pc: 0,
            base: 1,
            slot: 0,
            want: 1,
            registers: 1,
            flags: 0,
            native_c_depth: 0,
            varargs: (0, 0),
            metamethod: None,
            lua_chain: 1,
            env_level: 1,
        };
        let continuations = [Continuation::new(
            1,
            ContKind::Protect {
                slot: 1,
                want: 1,
                handler: SlotVal::function(handler.to_local()),
            },
        )];
        let vm = lua.vm();
        vm.gc_start().unwrap();
        assert!(Vm::push_frames(&[frame], &mut vm.heap));
        assert!(!Vm::push_frames(&[frame], &mut vm.heap));
        assert!(Vm::push_conts(&continuations, &mut vm.heap));
        assert!(!Vm::push_conts(&continuations, &mut vm.heap));
        vm.gc_complete().unwrap();
        assert!(vm.debug_info_of(functions[0]).is_some());
        assert!(vm.debug_info_of(functions[1]).is_some());
    }

    #[test]
    fn tight_cap_churn_has_guaranteed_runway_with_current_and_zero_gc_fuel() {
        let keys = Keys {
            hash: [193, 271],
            random: 0,
        };
        let setup = b"live = {} for i = 1, 20000 do live[i] = {} end\n\
                      tnew = require('table.new')\n\
                      bnew = require('string.buffer').new";
        // Measure churn across empty tables (pinned-tail and trailing garbage), pre-sized array/hash tables,
        // coroutines, string buffers, and repeated strings at tight through loose caps under both normal GC
        // pricing and simulated zero-fuel automatic GC.
        let workloads: &[(&str, &[u8], usize, usize)] = &[
            (
                "pinned_tail",
                b"for i = 1, 80000 do live[1] = {} end return #live",
                80_000 * crate::heap::TABLE_SIZE,
                2,
            ),
            (
                "trailing_garbage",
                b"for i = 1, 80000 do local _ = {} end return #live",
                80_000 * crate::heap::TABLE_SIZE,
                2,
            ),
            (
                "table_new_array_4096",
                b"for i = 1, 400 do local _ = tnew(4096, 0) end return #live",
                400 * (crate::heap::TABLE_SIZE + 4096 * size_of::<SlotVal>()),
                8,
            ),
            (
                "table_new_hash_4096",
                b"for i = 1, 150 do local _ = tnew(0, 4096) end return #live",
                150 * (crate::heap::TABLE_SIZE + crate::table::Table::planned_bytes(0, 4096).unwrap()),
                12,
            ),
            (
                "coroutine_create",
                b"local function f() end for i = 1, 30000 do local _ = coroutine.create(f) end return #live",
                30_000 * (crate::vm::THREAD_BYTES + 4 * crate::value::SLOT_BYTES),
                3,
            ),
            (
                "string_rep_4096",
                b"for i = 1, 2000 do local _ = string.rep('x', 4096) end return #live",
                2000 * (crate::heap::STRING_OVERHEAD + 4096),
                4,
            ),
            (
                "buffer_new_4096",
                b"for i = 1, 2000 do local _ = bnew(4096) end return #live",
                2000 * (crate::heap::USERDATA_SIZE + 4096),
                4,
            ),
        ];
        for &(name, churn, allocated, max_pct_above_live) in workloads {
            let base_live = {
                let mut lua = Lua::new(
                    Limits::DEFAULT
                        .with_memory(64 << 20)
                        .with_fuel_per_call(1 << 28)
                        .with_fuel_per_tick(1 << 28),
                    keys,
                )
                .unwrap();
                lua.exec("setup", setup).unwrap();
                let func = lua.load("churn", churn).unwrap();
                lua.pin(func).unwrap();
                lua.call(func, &[]).unwrap();
                lua.collect().unwrap();
                lua.memory()
            };
            let fits = |cap: usize| -> bool {
                let budget = 200_000_000u64;
                let Ok(mut lua) = Lua::new(
                    Limits::DEFAULT
                        .with_memory(cap)
                        .with_fuel_per_call(budget)
                        .with_fuel_per_tick(budget),
                    keys,
                ) else {
                    return false;
                };
                if lua.exec("setup", setup).is_err() {
                    return false;
                }
                let Ok(func) = lua.load("churn", churn) else {
                    return false;
                };
                if lua.pin(func).is_err() || lua.collect().is_err() {
                    return false;
                }
                lua.begin_tick();
                lua.call(func, &[]).is_ok()
            };
            let (mut lo, mut hi) = (base_live.saturating_sub(1024), base_live + (512 << 10));
            assert!(fits(hi), "{name}: must fit at base_live + 512 KiB");
            while hi - lo > 1024 {
                let mid = lo + (hi - lo) / 2;
                if fits(mid) {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            let min_cap = hi;
            assert!(
                min_cap <= base_live + base_live * max_pct_above_live / 100,
                "{name}: tight-cap regression: min_cap={min_cap} > 1.{max_pct_above_live:02}x base_live={base_live}"
            );
            for zero_fuel in [false, true] {
                let mut fuel_2x = 0u64;
                for &pct in &[200usize, 120, 110, 105, 101, 100] {
                    let cap = min_cap * pct / 100;
                    let budget = 200_000_000u64;
                    let mut lua = Lua::new(
                        Limits::DEFAULT
                            .with_memory(cap)
                            .with_fuel_per_call(budget)
                            .with_fuel_per_tick(budget),
                        keys,
                    )
                    .unwrap();
                    lua.exec("setup", setup).unwrap();
                    let func = lua.load("churn", churn).unwrap();
                    lua.pin(func).unwrap();
                    lua.collect().unwrap();
                    lua.begin_tick();
                    lua.vm().gc_charge_fuel = !zero_fuel;
                    let epoch_before = lua.vm().gc_epoch;
                    let fuel_before = lua.tick_fuel_left();
                    let res = lua.call(func, &[]);
                    let spent = fuel_before - lua.tick_fuel_left();
                    let cycles = lua.vm().gc_epoch - epoch_before;
                    assert!(
                        res.is_ok(),
                        "{name} zero_fuel={zero_fuel} pct={pct}% cap={cap} min_cap={min_cap} base={base_live}: {res:?}"
                    );
                    if pct == 200 {
                        fuel_2x = spent;
                    }
                    // Every byte allocated must pay proportional fuel even when automatic GC itself costs 0 fuel.
                    let min_expected_fuel = (allocated / 32) as u64;
                    assert!(
                        spent >= min_expected_fuel,
                        "{name} zero_fuel={zero_fuel} pct={pct}%: spent {spent} < {min_expected_fuel} for {allocated} allocated bytes"
                    );
                    let min_runway = (cap / 8).max(1);
                    let max_cycles = (allocated.div_ceil(min_runway) + 5) as u64;
                    assert!(
                        cycles <= max_cycles,
                        "{name} zero_fuel={zero_fuel} pct={pct}%: {cycles} GC cycles > {max_cycles}"
                    );
                    assert!(
                        spent <= fuel_2x.saturating_mul(3),
                        "{name} zero_fuel={zero_fuel} pct={pct}%: fuel {spent} > 3x of 2x-cap {fuel_2x}"
                    );
                }
            }
        }
    }

    #[test]
    fn weak_valued_newindex_field_and_setfenv_stores_survive_oom_retry() {
        let keys = Keys {
            hash: [193, 271],
            random: 0,
        };
        let scripts: &[(&str, &str)] = &[
            (
                "field_store_weak_newindex",
                "local N = 4096\n\
                 local obj = {}\n\
                 local function build()\n\
                     local T = {}\n\
                     for i = 1, N - 1 do T[-i] = i end\n\
                     local mt = setmetatable({}, { __mode = 'v' })\n\
                     mt.__newindex = T\n\
                     setmetatable(obj, mt)\n\
                 end\n\
                 local function clobber(a,b,c,d,e,f,g,h) local x,y,z,w = 1,2,3,4 return x end\n\
                 build()\n\
                 clobber(1,2,3,4,5,6,7,8)\n\
                 for i = 1, 2000 do obj[-N - i] = i end\n\
                 return obj[-N - 2000]",
            ),
            (
                "setfenv_global_store_weak_newindex",
                "local N = 4096\n\
                 local env = setmetatable({}, setmetatable({}, { __mode = 'v' }))\n\
                 local function build()\n\
                     local T = {}\n\
                     for i = 1, N - 1 do T['k' .. i] = i end\n\
                     getmetatable(env).__newindex = T\n\
                 end\n\
                 local function clobber(a,b,c,d,e,f,g,h) local x,y,z,w = 1,2,3,4 return x end\n\
                 build()\n\
                 clobber(1,2,3,4,5,6,7,8)\n\
                 local f = setfenv(function()\n\
                     g1 = 1; g2 = 2; g3 = 3; g4 = 4; g5 = 5\n\
                     return g5\n\
                 end, env)\n\
                 return f()",
            ),
        ];

        for &(name, script) in scripts {
            // 1. Sweep tight caps around the boundary where table growth triggers emergency GC.
            let mut passed = 0usize;
            for cap in (200_000..=1_400_000).step_by(25_000) {
                let limits = Limits::DEFAULT
                    .with_memory(cap)
                    .with_fuel_per_call(50_000_000)
                    .with_fuel_per_tick(50_000_000);
                let mut lua = Lua::new(limits, keys).unwrap();
                match lua.exec(name, script.as_bytes()) {
                    Ok(_) => passed += 1,
                    Err(crate::Error::Limit(crate::Limit::Memory)) => {}
                    Err(other) => panic!("{name} cap={cap}: unexpected error {other:?}"),
                }
            }
            assert!(passed > 0, "{name}: must pass at higher caps");

            // 2. Run with forced emergency collection at every OOM-retry site.
            let limits = Limits::DEFAULT
                .with_memory(16 << 20)
                .with_fuel_per_call(100_000_000)
                .with_fuel_per_tick(100_000_000);
            let mut forced = Lua::new(limits, keys).unwrap();
            forced.vm().gc_force_oom_collect = true;
            forced.vm().gc_force_oom_stride = 1;
            let actual = forced.exec(name, script.as_bytes()).unwrap();
            assert!(
                actual.len() == 1 && matches!(actual[0], Value::Nil | Value::Number(_)),
                "{name}: unexpected forced OOM result {actual:?}"
            );
        }
    }

    #[test]
    fn forced_oom_collection_at_every_retry_site_preserves_outputs() {
        let keys = Keys {
            hash: [193, 271],
            random: 0,
        };
        let cases: &[(&str, &str)] = &[
            (
                "weak_newindex_basic",
                "local obj = setmetatable({}, setmetatable({}, {__mode='v'}))\n\
                 do local mt = getmetatable(obj); mt.__newindex = {} end\n\
                 local function f(a,b,c,d,e,g) return a end f(1,2,3,4,5,6)\n\
                 obj.x = 1 return 'a ok'",
            ),
            (
                "weak_keys_insert",
                "local w = setmetatable({}, {__mode='k'})\n\
                 for i = 1, 80 do w[{}] = {} end\n\
                 for i = 1, 80 do w[{i}] = {i}; w[function() return i end] = {i} end\n\
                 rawset(w, {}, {}) table.insert(w, {}) return 'b ok'",
            ),
            (
                "strings_format_concat",
                "local n = 0\n\
                 for i = 1, 60 do\n\
                   local s = ('abc'):rep(i) .. i .. 'x' .. tostring(i) .. ('q'):upper()\n\
                   n = n + #s + #string.rep(12345, 3) + #(i .. ''):reverse() + #string.char(65,66,i%200)\n\
                   n = n + #table.concat({i, 'a', i+1}, '-'..i) + #string.format('%s:%d', s, i)\n\
                   n = n + #string.upper(i*1.2345678901234e100) + #string.lower(-i*1.2345678901234e-300)\n\
                   n = n + #string.sub(i*1e15, 2, 5) + #string.reverse(i/3)\n\
                 end\n\
                 return n",
            ),
            (
                "coroutines_nested",
                "local function mk(depth) return coroutine.wrap(function(...) local a = {...}\n\
                   if depth > 0 then local r = mk(depth-1)({}, 'x'..depth, function() return depth end) a[#a+1] = r end\n\
                   coroutine.yield({depth}) return a[1] end) end\n\
                 for i = 1, 15 do local c = mk(4) c({i}, {i+1}) c() end\n\
                 return coroutine.wrap(function(...) local t = {...} return #t, t[1][1] end)({7}, {}, {})",
            ),
            (
                "newproxy_and_weak_finalizer",
                "local n = 0\n\
                 for i = 1, 40 do\n\
                   local p = newproxy(true)\n\
                   getmetatable(p).__index = {i}\n\
                   local q = newproxy(p)\n\
                   assert(getmetatable(q).__index[1] == i)\n\
                   local r = newproxy(true)\n\
                   local mt = setmetatable(getmetatable(r), {__mode='v'})\n\
                   mt.__gc = function() n = n + 1 end\n\
                 end\n\
                 collectgarbage('collect')\n\
                 return 'e ok'",
            ),
            (
                "weak_metamethods",
                "local mt = setmetatable({__mode='v'}, {__mode='v'})\n\
                 local f_call = function(self, a, b) local t = {a, b, {}} return t[1] end\n\
                 local f_concat = function(a, b) return {} end\n\
                 local f_add = function(a, b) return setmetatable({}, mt) end\n\
                 local f_lt = function(a, b) local x = {} return true end\n\
                 local f_tostr = function() local t = {} return ('z'):rep(40) end\n\
                 mt.__call, mt.__concat, mt.__add, mt.__lt, mt.__tostring = f_call, f_concat, f_add, f_lt, f_tostr\n\
                 local keep = {f_call, f_concat, f_add, f_lt, f_tostr}\n\
                 for i = 1, 20 do\n\
                   local o = setmetatable({}, mt)\n\
                   local _ = o({}, {}); _ = o .. 'x'; _ = 'y' .. o; _ = o + 1; _ = o < o; _ = tostring(o)\n\
                 end\n\
                 for i = 1, 20 do\n\
                   local m = setmetatable({}, {__mode='v'})\n\
                   local o = setmetatable({}, m)\n\
                   local a, b = {}, {}\n\
                   m.__call = function(self, x, y, c, d, e, f, g, h) local t = {x, y} local u = {t} return i end\n\
                   assert((o(a, b) or i) == i)\n\
                 end\n\
                 return 'f ok'",
            ),
            (
                "weak_index_newindex_handlers",
                "for i = 1, 25 do\n\
                   local m = setmetatable({}, {__mode='v'})\n\
                   local o = setmetatable({}, m)\n\
                   m.__index = function(t, k) local a = {k} return {a} end\n\
                   local v = o.foo\n\
                   local val = {i}\n\
                   m.__newindex = function(t, k, v) local a = {k, v} rawset(t, k, a) end\n\
                   o.bar = val\n\
                   m.__newindex = setmetatable({}, setmetatable({}, {__mode='v'}))\n\
                   o.baz = val\n\
                 end\n\
                 return 'g ok'",
            ),
            (
                "stdlib_callbacks_and_load",
                "local t = {}\n\
                 for i = 1, 60 do table.insert(t, {i}) table.insert(t, 1, {i}) end\n\
                 table.sort(t, function(a, b) local x = {a} return a[1] < b[1] end)\n\
                 table.foreach(t, function(k, v) local z = {v} end)\n\
                 local s = string.gsub(('ab'):rep(20), 'a', function(c) local x = {c} return c .. '1' .. #x end)\n\
                 s = s .. string.gsub('hello world', '%w+', setmetatable({}, {__index = function(t, k) return k:upper() .. '!' end}))\n\
                 for w in s:gmatch('%w+') do local q = {w} end\n\
                 local f = loadstring('local a, b, c = ... return function() return {a, b, c} end')\n\
                 assert(#f({}, {}, {})() == 3)\n\
                 local ok = pcall(function() local u = {} error({u}) end)\n\
                 return ok, select('#', unpack({1,2,3,{},{}})), #s",
            ),
            (
                "extensions_buffer_and_setfenv",
                "local tnew = require('table.new')\n\
                 local tclone = require('table.clone')\n\
                 local sb = require('string.buffer')\n\
                 for i = 1, 20 do\n\
                   local a = tnew(i, i); a.x = {}\n\
                   local b = tclone({{i}, x = {i}}); assert(b.x[1] == i)\n\
                   local buf = sb.new(64):put('k', i, setmetatable({i}, {__tostring = function(t) return 't' .. t[1] end}))\n\
                   local _ = sb.decode(sb.encode({a = i, b = {i}}))\n\
                   buf:reset()\n\
                 end\n\
                 local env = setmetatable({}, setmetatable({}, {__mode='v'}))\n\
                 getmetatable(env).__newindex = {}\n\
                 local f = setfenv(function() x = 1 y = {} z = 'a' .. 1 end, env)\n\
                 f()\n\
                 return 'i ok'",
            ),
            (
                "chained_weak_newindex",
                "local function mk()\n\
                   local m = setmetatable({}, {__mode='v'})\n\
                   local o = setmetatable({}, m)\n\
                   m.__newindex = setmetatable({}, setmetatable({}, {__mode='v'}))\n\
                   getmetatable(m.__newindex).__newindex = {}\n\
                   return o\n\
                 end\n\
                 local o = mk(); local k = 'k'\n\
                 local function clob(a,b,c,d,e,f,g,h,i,j) return a end\n\
                 clob(1,2,3,4,5,6,7,8,9,10); o[1] = 1\n\
                 o = mk(); clob(1,2,3,4,5,6,7,8,9,10); o[k] = 2\n\
                 return 'j ok'",
            ),
        ];

        let describe = |lua: &mut Lua, values: &[Value]| -> Vec<String> {
            values
                .iter()
                .map(|v| match *v {
                    Value::Nil => "nil".to_owned(),
                    Value::Boolean(b) => b.to_string(),
                    Value::Number(n) => format!("{n:?}"),
                    Value::String(s) => format!(
                        "str:{:?}",
                        String::from_utf8_lossy(lua.vm().heap.string(s.to_local()))
                    ),
                    other => format!("{other:?}"),
                })
                .collect()
        };
        let limits = Limits::DEFAULT
            .with_memory(16 << 20)
            .with_fuel_per_call(200_000_000)
            .with_fuel_per_tick(200_000_000);
        for &(name, script) in cases {
            let mut normal = Lua::new(limits, keys).unwrap();
            let expected = normal.exec(name, script.as_bytes()).unwrap();
            let expected_desc = describe(&mut normal, &expected);
            let mut forced = Lua::new(limits, keys).unwrap();
            forced.vm().gc_force_oom_collect = true;
            forced.vm().gc_force_oom_stride = 1;
            let actual = forced.exec(name, script.as_bytes()).unwrap_or_else(|e| {
                panic!("{name}: forced emergency collection failed: {e:?}");
            });
            let actual_desc = describe(&mut forced, &actual);
            assert_eq!(
                actual_desc, expected_desc,
                "{name}: forced collection output mismatch"
            );
        }
    }

    #[test]
    fn cross_arena_holes_reclaim_empty_pages_and_succeed_without_gc_thrash() {
        let keys = Keys {
            hash: [193, 271],
            random: 0,
        };
        let budget = 50_000_000u64;
        // Measure live memory of 20,000 live tables, set cap just above live (~1.01x), allocate 6,000
        // temporary tables (both overwrite-pinned and tail-pinned via `local pin = {}`), then churn strings.
        // Paged arena reclamation drops the empty table pages so strings succeed cleanly with bounded GC cycles.
        let base_live = {
            let mut lua = Lua::new(
                Limits::DEFAULT
                    .with_memory(64 << 20)
                    .with_fuel_per_call(budget)
                    .with_fuel_per_tick(budget),
                keys,
            )
            .unwrap();
            lua.exec("setup", b"live = {} for i = 1, 20000 do live[i] = {} end")
                .unwrap();
            lua.collect().unwrap();
            lua.memory()
        };
        for (name, trap) in [
            (
                "overwrite_first",
                &b"live = {} for i = 1, 20000 do live[i] = {} end for i = 1, 6000 do live[1] = {} end"[..],
            ),
            (
                "tail_pinned",
                &b"live = {} for i = 1, 20000 do live[i] = {} end for i = 1, 6000 do local _ = {} end pin = {}"[..],
            ),
        ] {
            let cap = base_live + 32_768;
            let mut lua = Lua::new(
                Limits::DEFAULT
                    .with_memory(cap)
                    .with_fuel_per_call(budget)
                    .with_fuel_per_tick(budget),
                keys,
            )
            .unwrap();
            lua.exec("trap", trap).unwrap();
            let epoch_before = lua.vm().gc_epoch;
            let res = lua.exec(
                "cross_arena",
                b"for i = 1, 50000 do local _ = 'str_payload_xxxxxxxxxxxxxxxx_' .. i end return #live",
            );
            let cycles = lua.vm().gc_epoch - epoch_before;
            assert!(
                res.is_ok(),
                "{name}: cross-arena holes must reclaim empty pages and succeed, got {res:?} after {cycles} cycles"
            );
            assert!(
                cycles <= 16,
                "{name}: cross-arena string churn must not thrash GC: cycles={cycles}"
            );
        }
    }
}
