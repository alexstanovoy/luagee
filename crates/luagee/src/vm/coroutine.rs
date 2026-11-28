//! Coroutine lifecycle: creation, thread state switching, resume/yield, and dead stack reclamation.

use crate::heap::{Function, Phase};
use crate::value::{LocalHandle, SLOT_BYTES, SlotVal};

use super::{CallSite, Exec, LuaError, THREAD_BYTES, ThreadState, ThreadStatus, Vm};

impl Vm {
    pub(crate) fn new_thread(&mut self, function: SlotVal) -> Result<LocalHandle, LuaError> {
        let ceiling = self.heap.ceiling();
        let before = self.heap.memory;
        self.threads.reserve(
            &mut self.heap.memory,
            ceiling,
            THREAD_BYTES,
            THREAD_BYTES,
            &mut self.heap.fuel,
        )?;
        let charged = self.heap.memory - before;
        let mut thread = ThreadState::new();
        thread.stack.push(function);
        self.heap.barrier(function);
        let id = self.threads.insert(thread);
        if self.heap.phase == Phase::Sweeping {
            if self.threads.is_sweep_done() {
                self.heap.swept_delta = self
                    .heap
                    .swept_delta
                    .saturating_add(charged.saturating_sub(THREAD_BYTES));
            } else if (id.index() as usize) < self.threads.swept_cursor() {
                self.heap.swept_delta = self.heap.swept_delta.saturating_add(THREAD_BYTES);
            }
        }
        Ok(id)
    }

    /// Makes `to` the running thread, storing the current one's stack.
    fn switch(&mut self, to: LocalHandle) {
        let from = self.current;
        let thread = self.threads.get_mut(from);
        std::mem::swap(&mut thread.stack, &mut self.stack);
        std::mem::swap(&mut thread.frames, &mut self.frames);
        std::mem::swap(&mut thread.charged, &mut self.stack_charged);
        thread.top = self.top;
        // A coroutine traced before it ran has new values on its stack now: it is traced again (and that is paid as
        // tracing is), rather than its whole stack copied here at every switch.
        if self.heap.phase == Phase::Marking {
            self.threads.unmark(from);
            self.heap.gray.push(SlotVal::Thread(from));
            self.heap.count_gray();
            // A half-traced coroutine needs nothing more: the one stopping is traced again whole, and the one starting
            // leaves an empty stack in its slot (its own is the running stack, a root), where the trace ends.
        }
        let thread = self.threads.get_mut(to);
        std::mem::swap(&mut thread.stack, &mut self.stack);
        std::mem::swap(&mut thread.frames, &mut self.frames);
        // Each coroutine's stack is counted on its own: what one grows is charged however large another's is.
        std::mem::swap(&mut thread.charged, &mut self.stack_charged);
        self.top = thread.top;
        self.current = to;
    }

    /// Resumes `co` with `args`; Ok(Ok(values)) when it yielded or returned, Ok(Err(error value)) when it failed.
    pub(crate) fn resume(
        &mut self,
        co: LocalHandle,
        args: Vec<SlotVal>,
    ) -> Result<Result<Vec<SlotVal>, SlotVal>, LuaError> {
        let status = self.threads.get(co).status;
        if status != ThreadStatus::Fresh && status != ThreadStatus::Suspended {
            let message = match status {
                ThreadStatus::Dead => "cannot resume dead coroutine",
                ThreadStatus::Running => "cannot resume running coroutine",
                _ => "cannot resume non-suspended coroutine",
            };
            return Ok(Err(self.new_string_slot(message.as_bytes())?));
        }
        let from = self.current;
        self.threads.get_mut(from).status = ThreadStatus::Normal;
        self.switch(co);
        let depth = self.native_depth;
        {
            let thread = self.threads.get_mut(co);
            thread.status = ThreadStatus::Running;
            thread.depth = depth;
        }
        let outcome = self.run_coroutine(status, args);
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
        let (results, status) = match outcome {
            Ok(Exec::Yielded) => {
                let pending = self
                    .threads
                    .get(co)
                    .pending
                    .expect("a yield leaves its values");
                let count = self.stack.len().saturating_sub(pending.values);
                let bytes = count.checked_mul(SLOT_BYTES);
                if bytes.is_none_or(|b| self.heap.add_transient(b).is_err()) {
                    self.release_dead_stack();
                    self.threads.get_mut(co).status = ThreadStatus::Dead;
                    self.switch(from);
                    self.threads.get_mut(from).status = ThreadStatus::Running;
                    return Err(LuaError::Limit(crate::Limit::Memory));
                }
                let values = self.stack[pending.values..].to_vec();
                self.stack.truncate(pending.values);
                self.heap.release_transient(bytes.expect("checked"));
                (Ok(values), ThreadStatus::Suspended)
            }
            Ok(Exec::Returned) => {
                let end = self.top.min(self.stack.len());
                let bytes = end.checked_mul(SLOT_BYTES);
                if bytes.is_none_or(|b| self.heap.add_transient(b).is_err()) {
                    self.release_dead_stack();
                    self.threads.get_mut(co).status = ThreadStatus::Dead;
                    self.switch(from);
                    self.threads.get_mut(from).status = ThreadStatus::Running;
                    return Err(LuaError::Limit(crate::Limit::Memory));
                }
                let values = self.stack[..end].to_vec();
                self.release_dead_stack();
                self.heap.release_transient(bytes.expect("checked"));
                (Ok(values), ThreadStatus::Dead)
            }
            Err(LuaError::Runtime(thrown)) => {
                self.release_dead_stack();
                (
                    Err(SlotVal::from_validated(thrown.value)),
                    ThreadStatus::Dead,
                )
            }
            Err(limit @ LuaError::Limit(_)) => {
                self.release_dead_stack();
                self.threads.get_mut(co).status = ThreadStatus::Dead;
                self.switch(from);
                self.threads.get_mut(from).status = ThreadStatus::Running;
                return Err(limit);
            }
        };
        self.threads.get_mut(co).status = status;
        self.switch(from);
        self.threads.get_mut(from).status = ThreadStatus::Running;
        Ok(results)
    }

    /// Releases a dead coroutine's stack and frame `Vec` capacities and refunds their charged bytes.
    fn release_dead_stack(&mut self) {
        let released = self.stack_charged;
        self.stack = Vec::new();
        self.frames = Vec::new();
        self.top = 0;
        self.threads.get_mut(self.current).pending = None;
        self.heap.memory = self.heap.memory.saturating_sub(released);
        if self.heap.phase == Phase::Sweeping
            && (self.threads.is_sweep_done()
                || (self.current.index() as usize) < self.threads.swept_cursor())
        {
            let from_delta = released.min(self.heap.swept_delta);
            self.heap.swept_delta -= from_delta;
            self.gc_kept = self.gc_kept.saturating_sub(released - from_delta);
        }
        self.stack_charged = 0;
    }

    /// Runs the coroutine just switched to. Its loop nests in the native that resumes it (`coroutine.resume`, a
    /// `wrap` function), whose call counted the level: a resume is one native level, as a metamethod is.
    fn run_coroutine(
        &mut self,
        status: ThreadStatus,
        args: Vec<SlotVal>,
    ) -> Result<Exec, LuaError> {
        // The coroutine runs its own instructions: no native of this thread is running in it.
        let caller = std::mem::replace(&mut self.call_site, CallSite::None);
        let result = (|| {
            if let Some((function, count)) = self.prepare_coroutine(status, args)? {
                let produced = self.call_native(function, 0, count, CallSite::Native)?;
                if self.yielding {
                    self.yielding = false;
                    return Err(self.error("attempt to yield across a C-call boundary"));
                }
                self.top = produced;
                return Ok(Exec::Returned);
            }
            // A coroutine's only boundary is its first frame: a yield across any other is refused.
            self.execute(0)
        })();
        self.call_site = caller;
        result.map_err(|e| self.locate(e, None))
    }

    // Setup owns argument and frame temporaries only until execution begins.
    #[inline(never)]
    fn prepare_coroutine(
        &mut self,
        status: ThreadStatus,
        args: Vec<SlotVal>,
    ) -> Result<Option<(LocalHandle, usize)>, LuaError> {
        if status == ThreadStatus::Fresh {
            for arg in &args {
                self.push(*arg)?;
            }
            let count = args.len();
            let (function, count) = self.callable(0, count)?;
            if let Function::Native { .. } = self.heap.functions.get(function) {
                return Ok(Some((function, count)));
            }
            self.push_frame(function, 0, count, -1, true)?;
        } else {
            let pending = self
                .threads
                .get_mut(self.current)
                .pending
                .take()
                .expect("a suspended coroutine has a pending yield");
            self.stack.truncate(pending.slot);
            if pending.protected {
                self.push(SlotVal::Boolean(true))?;
            }
            for arg in &args {
                self.push(*arg)?;
            }
            self.place_results(
                pending.slot,
                args.len() + usize::from(pending.protected),
                pending.slot,
                pending.want,
            )?;
            let frame = self.frames.last().expect("a suspended frame");
            let frame_top = frame.base + usize::from(frame.registers);
            if self.stack.len() < frame_top {
                self.set_stack(frame_top)?;
            }
        }
        Ok(None)
    }
}
