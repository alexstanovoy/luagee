//! Coroutine lifecycle: creation, thread state switching, resume/yield, and dead stack reclamation.

use crate::heap::{Function, NativeFn, Phase, ResumableBuiltin, alloc_in_arena};
use crate::value::{LocalHandle, SLOT_BYTES, SlotVal};

use super::cont::CallStep;
use super::{
    CallSite, Exec, FRAME_BOUNDARY, LuaError, Pending, THREAD_BYTES, ThreadState, ThreadStatus, Vm,
};

const INITIAL_STACK_SLOTS: usize = 4;
const INITIAL_STACK_BYTES: usize = INITIAL_STACK_SLOTS * SLOT_BYTES;

impl ThreadState {
    fn seed_stack(&mut self, function: SlotVal) {
        debug_assert_eq!(self.stack.capacity(), 0);
        debug_assert_eq!(self.charged, 0);
        self.stack.reserve_exact(INITIAL_STACK_SLOTS);
        self.stack.push(function);
        self.charged = self.stack.capacity() * SLOT_BYTES;
        debug_assert_eq!(self.charged, INITIAL_STACK_BYTES);
    }
}

impl Vm {
    pub(crate) fn new_thread(&mut self, function: SlotVal) -> Result<LocalHandle, LuaError> {
        let bytes = THREAD_BYTES + INITIAL_STACK_BYTES;
        self.charge_fuel(luagee_core::fuel::THREAD_COST)?;
        let id = self.retry_oom_rooted(function, |vm| {
            let total_memory = vm.heap.total_memory();
            let ceiling = vm.heap.ceiling();
            alloc_in_arena(
                &mut vm.heap.threads,
                &mut vm.heap.memory,
                &mut vm.heap.gc_alloc,
                &mut vm.heap.arena_slack_bytes,
                total_memory,
                ceiling,
                (vm.heap.phase, &mut vm.heap.swept_delta),
                (bytes, bytes, THREAD_BYTES),
                || {
                    let mut thread = ThreadState::new();
                    thread.seed_stack(function);
                    thread
                },
            )
        })?;
        self.heap.barrier(function);
        Ok(id)
    }

    /// Creates a fresh coroutine with an empty stack (for C-API `lua_newthread` where the function is supplied at first resume).
    pub(crate) fn new_empty_thread_local(&mut self) -> Result<LocalHandle, LuaError> {
        let total_memory = self.heap.total_memory();
        let ceiling = self.heap.ceiling();
        alloc_in_arena(
            &mut self.heap.threads,
            &mut self.heap.memory,
            &mut self.heap.gc_alloc,
            &mut self.heap.arena_slack_bytes,
            total_memory,
            ceiling,
            (self.heap.phase, &mut self.heap.swept_delta),
            (THREAD_BYTES, THREAD_BYTES, THREAD_BYTES),
            ThreadState::new,
        )
    }

    /// Resumes `co` from host code, optionally seeding its entry function when `Fresh` and stack-empty,
    /// distinguishing yielded vs returned vs error outcomes.
    pub(crate) fn resume_host(
        &mut self,
        co: LocalHandle,
        func: Option<SlotVal>,
        args: Vec<SlotVal>,
    ) -> Result<super::ResumeOutcome, LuaError> {
        let status = self.heap.threads.get(co).status;
        if status == ThreadStatus::Fresh && self.heap.threads.get(co).stack.is_empty() {
            let Some(f) = func else {
                let msg = self.intern_string_value(b"cannot resume empty coroutine")?;
                return Ok(super::ResumeOutcome::Error(self.to_value(msg)));
            };
            self.heap.charge(INITIAL_STACK_BYTES)?;
            if self.is_thread_swept(co) {
                self.heap.swept_delta = self.heap.swept_delta.saturating_add(INITIAL_STACK_BYTES);
            }
            self.heap.barrier(f);
            self.heap.threads.get_mut(co).seed_stack(f);
        }
        let outcome = self.resume(co, args)?;
        let owner = self.owner;
        let final_status = self.heap.threads.get(co).status;
        Ok(match outcome {
            Ok(values) => {
                let values = values
                    .into_iter()
                    .map(|v| self.heap.to_value(v, owner))
                    .collect();
                if final_status == ThreadStatus::Suspended {
                    super::ResumeOutcome::Yielded(values)
                } else {
                    super::ResumeOutcome::Returned(values)
                }
            }
            Err(err) => super::ResumeOutcome::Error(self.heap.to_value(err, owner)),
        })
    }

    /// Makes `to` the running thread, storing the current one's stack, frames, and continuations.
    fn switch(&mut self, to: LocalHandle) {
        let from = self.current;
        let thread = self.heap.threads.get_mut(from);
        std::mem::swap(&mut thread.stack, &mut self.stack);
        std::mem::swap(&mut thread.frames, &mut self.frames);
        std::mem::swap(&mut thread.conts, &mut self.conts);
        std::mem::swap(&mut thread.cont_extra, &mut self.cont_extra);
        std::mem::swap(&mut thread.charged, &mut self.stack_charged);
        std::mem::swap(&mut thread.native_c_frames, &mut self.native_c_frames);
        thread.top = self.top;
        // A coroutine traced before it ran has new values on its stack/continuations now: it is traced again (and
        // that is paid as tracing is), rather than its whole stack copied here at every switch.
        if self.heap.phase == Phase::Marking {
            self.heap.regray_thread(from);
            // A half-traced coroutine needs nothing more: the one stopping is traced again whole, and the one starting
            // leaves an empty stack in its slot (its own is the running stack, a root), where the trace ends.
        }
        let thread = self.heap.threads.get_mut(to);
        std::mem::swap(&mut thread.stack, &mut self.stack);
        std::mem::swap(&mut thread.frames, &mut self.frames);
        std::mem::swap(&mut thread.conts, &mut self.conts);
        std::mem::swap(&mut thread.cont_extra, &mut self.cont_extra);
        // Each coroutine's stack is counted on its own: what one grows is charged however large another's is.
        std::mem::swap(&mut thread.charged, &mut self.stack_charged);
        std::mem::swap(&mut thread.native_c_frames, &mut self.native_c_frames);
        self.top = thread.top;
        self.current = to;
    }

    /// Resumes `co` with `args`; Ok(Ok(values)) when it yielded or returned, Ok(Err(error value)) when it failed.
    pub(crate) fn resume(
        &mut self,
        co: LocalHandle,
        args: Vec<SlotVal>,
    ) -> Result<Result<Vec<SlotVal>, SlotVal>, LuaError> {
        let status = self.heap.threads.get(co).status;
        if status != ThreadStatus::Fresh && status != ThreadStatus::Suspended {
            let message = match status {
                ThreadStatus::Dead => "cannot resume dead coroutine",
                ThreadStatus::Running => "cannot resume running coroutine",
                _ => "cannot resume non-suspended coroutine",
            };
            return Ok(Err(self.intern_string_value(message.as_bytes())?));
        }
        let from = self.current;
        let caller_depth = self.frames.len()
            + self
                .conts
                .last()
                .map_or(0, |c| c.depth_cont_prefix as usize);
        let prev_resumed = self.resumed_depth;
        self.resumed_depth = prev_resumed.saturating_add(caller_depth);
        self.heap.threads.get_mut(from).status = ThreadStatus::Normal;
        self.switch(co);
        let depth = self.native_depth;
        {
            let thread = self.heap.threads.get_mut(co);
            thread.status = ThreadStatus::Running;
            thread.depth = depth;
        }
        let outcome = self.run_coroutine(status, args);
        self.resumed_depth = prev_resumed;
        self.finish_resume(co, from, outcome)
    }

    // Completion runs after nested execution, keeping its copy/error temporaries out of each retained driver.
    #[inline(never)]
    fn finish_resume(
        &mut self,
        co: LocalHandle,
        from: LocalHandle,
        outcome: Result<Exec, LuaError>,
    ) -> Result<Result<Vec<SlotVal>, SlotVal>, LuaError> {
        if self.retired {
            return Err(self.error(luagee_core::RETIRED_MESSAGE));
        }
        let copy_values = |vm: &mut Self, range: std::ops::Range<usize>, release: bool| {
            let bytes = range
                .len()
                .checked_mul(SLOT_BYTES)
                .ok_or(LuaError::Limit(crate::Limit::Memory))?;
            #[cfg(test)]
            if vm.gc_force_oom_collect && vm.can_oom_recover() {
                vm.maybe_force_oom_collect(&[SlotVal::thread(co), SlotVal::thread(from)])?;
            }
            if vm.heap.add_transient(bytes).is_err() {
                let mut vm = vm.oom_root_guard(&[SlotVal::thread(co), SlotVal::thread(from)]);
                vm.add_transient(bytes)?;
            }
            let values = vm.stack[range.clone()].to_vec();
            if release {
                vm.release_dead_stack();
            } else {
                vm.stack.truncate(range.start);
            }
            vm.heap.release_transient(bytes);
            Ok(values)
        };
        let (result, status) = match outcome {
            Ok(Exec::Yielded) => {
                let start = self
                    .heap
                    .threads
                    .get(co)
                    .pending
                    .expect("a yield leaves its values")
                    .values;
                match copy_values(self, start..self.stack.len(), false) {
                    Ok(values) => (Ok(Ok(values)), ThreadStatus::Suspended),
                    Err(limit) => {
                        self.report_unwound_missing(0);
                        self.release_dead_stack();
                        self.heap.threads.get_mut(co).errored = true;
                        (Err(limit), ThreadStatus::Dead)
                    }
                }
            }
            Ok(Exec::Returned) => {
                let end = self.top.min(self.stack.len());
                match copy_values(self, 0..end, true) {
                    Ok(values) => (Ok(Ok(values)), ThreadStatus::Dead),
                    Err(limit) => {
                        self.release_dead_stack();
                        self.heap.threads.get_mut(co).errored = true;
                        (Err(limit), ThreadStatus::Dead)
                    }
                }
            }
            Err(LuaError::Runtime(thrown)) => {
                self.report_unwound_missing(0);
                self.release_dead_stack();
                self.heap.threads.get_mut(co).errored = true;
                (
                    Ok(Err(SlotVal::from_validated(thrown.value))),
                    ThreadStatus::Dead,
                )
            }
            Err(limit @ LuaError::Limit(_)) => {
                self.report_unwound_missing(0);
                self.release_dead_stack();
                self.heap.threads.get_mut(co).errored = true;
                (Err(limit), ThreadStatus::Dead)
            }
        };
        self.heap.threads.get_mut(co).status = status;
        self.switch(from);
        self.heap.threads.get_mut(from).status = ThreadStatus::Running;
        result
    }

    /// Releases a dead coroutine's stack, frame, and continuation capacities and refunds their charged bytes.
    fn release_dead_stack(&mut self) {
        let released = self.stack_charged;
        self.stack = Vec::new();
        self.frames = Vec::new();
        self.conts = Vec::new();
        self.cont_extra = 0;
        self.top = 0;
        self.heap.threads.get_mut(self.current).pending = None;
        self.heap.memory = self.heap.memory.saturating_sub(released);
        if self.is_current_thread_swept() {
            let from_delta = released.min(self.heap.swept_delta);
            self.heap.swept_delta -= from_delta;
            self.gc_kept = self.gc_kept.saturating_sub(released - from_delta);
        }
        self.stack_charged = 0;
    }

    /// Runs the coroutine just switched to. Its loop nests in the native that resumes it (`coroutine.resume`, a
    /// `wrap` function), whose call counted the level.
    fn run_coroutine(
        &mut self,
        status: ThreadStatus,
        args: Vec<SlotVal>,
    ) -> Result<Exec, LuaError> {
        // The coroutine runs its own instructions: no native of this thread is running in it.
        let caller = std::mem::replace(&mut self.call_site, CallSite::None);
        let prev_frame_base = std::mem::replace(&mut self.exec_frame_base, 0);
        let prev_cont_base = std::mem::replace(&mut self.exec_cont_base, 0);
        debug_assert_eq!(self.err_native_c_frames, 0);
        let handling = self.handling.take();
        let result = match self.prepare_coroutine(status, args) {
            Ok(CoroutineEntry::Execute) => self.execute(),
            Ok(CoroutineEntry::Native(function, count)) => {
                self.run_coroutine_native(function, count)
            }
            Ok(CoroutineEntry::Resumable(builtin, count)) => {
                self.run_coroutine_resumable(builtin, count)
            }
            Err(e) => Err(e),
        };
        self.err_native_c_frames = 0;
        self.exec_frame_base = prev_frame_base;
        self.handling = handling;
        self.exec_cont_base = prev_cont_base;
        self.call_site = caller;
        result.map_err(|e| self.locate(e, None))
    }

    #[cold]
    #[inline(never)]
    fn run_coroutine_native(
        &mut self,
        function: LocalHandle,
        count: usize,
    ) -> Result<Exec, LuaError> {
        let produced = self.call_native(function, 0, count, CallSite::Native)?;
        if self.yielding {
            self.yielding = false;
            self.heap.threads.get_mut(self.current).pending = Some(Pending {
                values: 0,
                slot: 0,
                want: -1,
            });
            return Ok(Exec::Yielded);
        }
        self.top = produced;
        Ok(Exec::Returned)
    }

    #[cold]
    #[inline(never)]
    fn run_coroutine_resumable(
        &mut self,
        builtin: ResumableBuiltin,
        count: usize,
    ) -> Result<Exec, LuaError> {
        match self.start_resumable_builtin(builtin, 0, count, -1, CallSite::Native) {
            Ok(CallStep::Done) => Ok(Exec::Returned),
            Ok(CallStep::Yielded) => Ok(Exec::Yielded),
            Ok(CallStep::Frame) => self.execute(),
            Err(LuaError::Runtime(thrown)) => {
                self.catch(thrown)?;
                self.execute()
            }
            Err(limit) => Err(limit),
        }
    }

    // Setup owns argument and frame temporaries only until execution begins.
    #[inline(never)]
    fn prepare_coroutine(
        &mut self,
        status: ThreadStatus,
        args: Vec<SlotVal>,
    ) -> Result<CoroutineEntry, LuaError> {
        let transfer_fuel = luagee_core::fuel::coroutine_transfer(args.len());
        if transfer_fuel > 0 {
            self.charge_fuel(transfer_fuel)?;
        }
        if status == ThreadStatus::Fresh {
            let count = args.len();
            self.push_slot_vec(args)?;
            let (function, count) = self.callable(0, count)?;
            match self.heap.functions.get(function) {
                Function::Native {
                    function: NativeFn::Resumable(builtin),
                    ..
                } => return Ok(CoroutineEntry::Resumable(*builtin, count)),
                Function::Native { .. } => return Ok(CoroutineEntry::Native(function, count)),
                Function::Lua { .. } => {
                    self.push_frame(function, 0, count, -1, FRAME_BOUNDARY, None)?;
                }
            }
        } else {
            let co_depth = self.frames.len()
                + self
                    .conts
                    .last()
                    .map_or(0, |c| c.depth_cont_prefix as usize);
            if self.resumed_depth > 0
                && self.resumed_depth.saturating_add(co_depth) > self.limits.call_depth as usize
            {
                let err = self.error("stack overflow");
                return Err(self.locate_nowhere(err));
            }
            let pending = self
                .heap
                .threads
                .get_mut(self.current)
                .pending
                .take()
                .expect("a suspended coroutine has a pending yield");
            let count = args.len();
            self.stack.truncate(pending.slot);
            self.push_slot_vec(args)?;
            self.place_results(pending.slot, count, pending.slot, pending.want)?;
            let has_waiting_cont = self
                .conts
                .last()
                .is_some_and(|c| c.depth == self.frames.len());
            if !has_waiting_cont {
                self.restore_frame_top()?;
            }
        }
        Ok(CoroutineEntry::Execute)
    }
}

enum CoroutineEntry {
    Execute,
    Native(LocalHandle, usize),
    Resumable(ResumableBuiltin, usize),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GcStress, Keys, Limits, Lua, ResumeOutcome};
    use std::sync::{Arc, Mutex};

    #[test]
    fn fresh_coroutine_stacks_are_charged_and_refunded_without_sweep_drift() {
        const COUNT: usize = 1000;
        let mut measurements = Vec::new();
        for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
            let mut lua = Lua::new(
                Limits::DEFAULT,
                Keys {
                    hash: [17, 19],
                    random: 0,
                },
            )
            .unwrap();
            lua.set_gc_stress(stress);
            let stack_charges = Arc::new(Mutex::new(Vec::new()));
            let seen = stack_charges.clone();
            let entry = lua
                .function(
                    "empty",
                    Arc::new(move |vm, _| {
                        seen.lock().unwrap().push(vm.stack_charged);
                        Ok(0)
                    }),
                )
                .unwrap();
            lua.pin(entry).unwrap();
            let vm = lua.vm();
            let mut threads = Vec::new();
            for _ in 0..COUNT {
                let co = vm.create_thread(entry).unwrap();
                vm.pin(crate::Value::Thread(co)).unwrap();
                threads.push(co);
            }
            let initial_charge: usize = threads
                .iter()
                .map(|co| vm.heap.threads.get(co.to_local()).charged)
                .sum();
            vm.collect().unwrap();
            let before = vm.memory();
            for co in threads {
                assert!(
                    matches!(vm.resume_thread(co, None, &[]), Ok(ResumeOutcome::Returned(values)) if values.is_empty())
                );
            }
            let after = vm.memory();
            vm.collect().unwrap();
            measurements.push((
                stress,
                initial_charge,
                before as isize - after as isize,
                after as isize - vm.memory() as isize,
                stack_charges.lock().unwrap().iter().sum::<usize>(),
            ));
        }
        let stack_bytes = COUNT * 4 * SLOT_BYTES;
        for (stress, initial, refunded, drift, running) in measurements {
            assert_eq!(
                (initial, refunded, drift, running),
                (stack_bytes, stack_bytes as isize, 0, stack_bytes),
                "{stress:?}"
            );
        }
    }

    #[test]
    fn host_seeded_coroutine_charges_its_stack_on_first_resume() {
        for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
            let mut lua = Lua::new(
                Limits::DEFAULT,
                Keys {
                    hash: [17, 19],
                    random: 0,
                },
            )
            .unwrap();
            lua.set_gc_stress(stress);
            let entry = lua
                .function(
                    "stack_charge",
                    Arc::new(|vm, _| {
                        let charged = vm.stack_charged;
                        vm.results(&[crate::Value::Number(charged as f64)])
                    }),
                )
                .unwrap();
            let vm = lua.vm();
            let co = vm.new_empty_thread().unwrap();
            let before = vm.memory();
            let Ok(ResumeOutcome::Returned(values)) = vm.resume_thread(co, Some(entry), &[]) else {
                panic!("host-seeded coroutine must return");
            };
            assert_eq!(
                values,
                [crate::Value::Number((4 * SLOT_BYTES) as f64)],
                "{stress:?}"
            );
            assert_eq!(vm.memory(), before, "{stress:?}");
        }
    }

    #[test]
    fn preloaded_and_host_seeded_coroutines_refund_after_the_thread_slot_is_swept() {
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash: [17, 19],
                random: 0,
            },
        )
        .unwrap();
        lua.set_gc_stress(GcStress::Incremental);
        let entry = lua.function("entry", Arc::new(|_, _| Ok(0))).unwrap();
        lua.pin(entry).unwrap();
        let vm = lua.vm();
        let preloaded = vm.create_thread(entry).unwrap();
        let empty = vm.new_empty_thread().unwrap();
        let trailing = vm.new_empty_thread().unwrap();
        for thread in [preloaded, empty, trailing] {
            vm.pin(thread.into()).unwrap();
        }

        vm.gc_start().unwrap();
        for _ in 0..8192 {
            if vm.is_thread_swept(empty.to_local()) {
                break;
            }
            vm.gc_advance(1).unwrap();
        }
        assert!(vm.is_thread_swept(preloaded.to_local()));
        assert!(vm.is_thread_swept(empty.to_local()));
        assert!(!vm.is_thread_swept(trailing.to_local()));

        let before = vm.gc_kept + vm.heap.swept_delta;
        assert!(matches!(
            vm.resume_thread(preloaded, None, &[]),
            Ok(ResumeOutcome::Returned(_))
        ));
        assert_eq!(
            vm.gc_kept + vm.heap.swept_delta,
            before - INITIAL_STACK_BYTES
        );
        let before = vm.gc_kept + vm.heap.swept_delta;
        assert!(matches!(
            vm.resume_thread(empty, Some(entry), &[]),
            Ok(ResumeOutcome::Returned(_))
        ));
        assert_eq!(vm.gc_kept + vm.heap.swept_delta, before);
        vm.gc_complete().unwrap();
    }
}
