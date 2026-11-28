//! Incremental tri-color mark-and-sweep garbage collector.
//!
//! Marking traces a few gray values at each of the collector's points (between two instructions), behind a write
//! barrier; then the roots are traced once more and the sweep frees what is unmarked, a few slots at each point.
//! Every step pays fuel as it goes and stops when the fuel is gone, so the collector's work never outruns the
//! call's fuel; the next point goes on from there. Memory is recounted from what the sweep kept, plus what was
//! charged in already-swept arenas/slots while it ran.

use std::rc::Rc;

use crate::Limit;
use crate::heap::{Function, Heap, Partial, Phase};
use crate::proto::Proto;
use crate::table::Table;
use crate::value::{LOCAL_HANDLE_BYTES, SLOT_BYTES, SlotVal};

use super::{FRAME_BYTES, Frame, GC_OBJECTS_PER_FUEL, GcStress, LuaError, THREAD_BYTES, Vm};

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

/// The most units of one object traced at once.
pub(super) const TRACE_PIECE: usize = 4096;

/// The work (gray values traced, slots swept) of one step of an incremental collection.
pub(super) const GC_STEP: usize = 256;

/// The smallest collection threshold.
pub(super) const MIN_THRESHOLD: usize = 1 << 20;

/// The counted bytes of a function object.
fn function_bytes(function: &Function) -> usize {
    crate::heap::FUNCTION_SIZE
        + match function {
            Function::Lua { upvalues, .. } => upvalues.len() * LOCAL_HANDLE_BYTES,
            Function::Native { upvalues, .. } => upvalues.len() * SLOT_BYTES,
        }
}

impl Vm {
    /// `collectgarbage("collect")`: a whole collection at the next instruction.
    pub(crate) fn request_collection(&mut self) {
        self.gc_requested = true;
        self.gc_threshold = 0;
    }

    /// The collector's point between two instructions: a step of the collection under way, else the start of one
    /// when memory reached the threshold. A requested collection, a stress mode or memory past the cap run whole
    /// collections now. Fails when, after a collection, what is alive is still over the cap.
    #[inline]
    pub(crate) fn gc_point(&mut self) -> Result<(), LuaError> {
        if self.gc_requested || self.gc_stress == GcStress::Full {
            return self.collect();
        }
        if self.heap.phase == Phase::Idle {
            if self.heap.memory < self.gc_threshold {
                return Ok(());
            }
            self.gc_start()?;
        }
        // Past the cap, finish now rather than let allocation outrun the collection.
        if self.heap.memory > self.heap.cap {
            self.gc_shrink = true;
            return self.gc_complete();
        }
        self.gc_advance(self.gc_stress.step())
    }

    /// A whole collection now: the one under way finished, then a new one from the start (the host's `collect`,
    /// `collectgarbage("collect")`).
    pub(crate) fn collect(&mut self) -> Result<(), LuaError> {
        self.gc_requested = false;
        self.gc_shrink = true;
        self.gc_complete()?;
        self.gc_shrink = true;
        self.gc_start()?;
        self.gc_complete()
    }

    /// Runs the collection under way to its end.
    fn gc_complete(&mut self) -> Result<(), LuaError> {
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
    fn gc_advance(&mut self, budget: usize) -> Result<(), LuaError> {
        match self.heap.phase {
            Phase::Idle => Ok(()),
            Phase::Marking => {
                if self.trace_gray(budget)? {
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
    fn push_roots(&mut self) -> Result<(), LuaError> {
        let names = &self.names;
        let fixed = [
            names.index,
            names.newindex,
            names.call,
            names.add,
            names.sub,
            names.mul,
            names.div,
            names.modulo,
            names.pow,
            names.unm,
            names.concat,
            names.len,
            names.eq,
            names.lt,
            names.le,
            names.tostring,
            names.metatable,
            names.name,
        ]
        .map(SlotVal::String);
        let registry = [
            Some(SlotVal::Table(self.globals)),
            Some(SlotVal::Table(self.loaded)),
            self.string_meta.map(SlotVal::Table),
            Some(SlotVal::Thread(self.main)),
            Some(SlotVal::Thread(self.current)),
        ];
        let roots = self.stack.len()
            + self.pinned.len()
            + self.temp_roots.len()
            + 2 * self.frames.len()
            + fixed.len()
            + registry.len();
        self.charge_fuel(roots.div_ceil(GC_OBJECTS_PER_FUEL) as u64)?;
        crate::work::visit(crate::work::Work::Collector, roots);
        let gray = &mut self.heap.gray;
        let objects = |value: &&SlotVal| value.is_gc_object();
        gray.extend(self.stack.iter().filter(objects));
        gray.extend(self.pinned.iter().filter(objects));
        gray.extend(self.temp_roots.iter().filter(objects));
        Self::push_frames(&self.frames, gray);
        gray.extend(registry.into_iter().flatten());
        gray.extend(fixed);
        self.heap.count_gray();
        Ok(())
    }

    /// What a list of frames holds beyond its stack: the functions running, and the handlers of `xpcall`s waiting.
    fn push_frames(frames: &[Frame], gray: &mut crate::heap::Gray) {
        for frame in frames {
            gray.push(SlotVal::Function(frame.function));
            if let Some(catch) = frame.catch {
                gray.push(catch.handler);
            }
        }
    }

    pub(super) fn gc_start(&mut self) -> Result<(), LuaError> {
        assert_eq!(self.heap.phase, Phase::Idle, "one collection at a time");
        self.gc_epoch += 1;
        self.gc_protos = 0;
        self.gc_threshold = 0;
        self.heap.gray.clear();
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
        self.threads.begin_collection();
        self.push_roots()
    }

    /// Collect again when memory doubles (at least a megabyte later), never past the cap; at once under stress.
    pub(crate) fn next_threshold(&self, live: usize) -> usize {
        if self.gc_stress == GcStress::Off {
            (live * 2).max(live + MIN_THRESHOLD).min(self.heap.cap)
        } else {
            0
        }
    }

    /// Traces gray values until none is left (true) or `budget` work is done (false), paying fuel as it goes: no work
    /// is done that the fuel left does not pay for, and a large object is traced in pieces across calls.
    pub(super) fn trace_gray(&mut self, budget: usize) -> Result<bool, LuaError> {
        let affordable = self.affordable_work();
        let mut traced = 0usize;
        let done = loop {
            let room = budget.min(affordable).saturating_sub(traced);
            if let Some(partial) = self.heap.partial {
                if room == 0 {
                    break false;
                }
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
            let work = self.trace(value);
            crate::work::visit(crate::work::Work::Collector, work);
            traced += work;
        };
        self.heap.count_gray();
        self.charge_fuel((traced / GC_OBJECTS_PER_FUEL) as u64)?;
        if !done && traced < budget {
            return Err(self.out_of_fuel());
        }
        Ok(done)
    }

    /// Whether tracing `value` would be no work: it refers to nothing, or it is marked already.
    fn is_traced(&self, value: SlotVal) -> bool {
        let heap = &self.heap;
        match value {
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) => true,
            SlotVal::String(s) => heap.strings.is_marked(s),
            SlotVal::Table(t) => heap.tables.is_marked(t),
            SlotVal::Function(f) => heap.functions.is_marked(f),
            SlotVal::Cell(c) => heap.cells.is_marked(c),
            SlotVal::Userdata(u) => heap.userdata.is_marked(u),
            SlotVal::Thread(t) => self.threads.is_marked(t),
        }
    }

    /// Traces up to `room` (at least one) units of the partly traced object; returns the work done. A string found
    /// is marked at once (it refers to nothing), so that a large table of strings does not fill the worklist.
    fn trace_piece(&mut self, partial: Partial, room: usize) -> usize {
        let Heap {
            tables,
            strings,
            gray,
            partial: left,
            ..
        } = &mut self.heap;
        let mut reached = |value: SlotVal| match value {
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) => {}
            SlotVal::String(s) => {
                strings.mark(s);
            }
            object => gray.push(object),
        };
        let work = match partial {
            Partial::Table { id, entries, array } => {
                let table = tables.get(id);
                let entries = entries.min(table.entry_count());
                if array.is_none() && entries > 0 {
                    let from = entries.saturating_sub(room);
                    for index in (from..entries).rev() {
                        // A removed key is never looked at again: its key need not stay alive.
                        let (key, value) = table.entry(index);
                        if !value.is_nil() {
                            reached(key);
                            reached(value);
                        }
                    }
                    *left = Some(Partial::Table {
                        id,
                        entries: from,
                        array: None,
                    });
                    entries - from
                } else {
                    let end = array
                        .unwrap_or(table.array().len())
                        .min(table.array().len());
                    let from = end.saturating_sub(room);
                    table.array()[from..end]
                        .iter()
                        .for_each(|&value| reached(value));
                    *left = (from > 0).then_some(Partial::Table {
                        id,
                        entries: 0,
                        array: Some(from),
                    });
                    end - from
                }
            }
            Partial::Thread { id, stack } => {
                let thread = self.threads.get(id);
                let end = stack.min(thread.stack.len());
                let from = end.saturating_sub(room);
                thread.stack[from..end]
                    .iter()
                    .for_each(|&value| reached(value));
                *left = (from > 0).then_some(Partial::Thread { id, stack: from });
                end - from
            }
        };
        crate::work::visit(crate::work::Work::Collector, work);
        // An empty remainder is one unit: the piece that finds it so.
        work.max(1)
    }

    /// The collector work the fuel left pays for.
    fn affordable_work(&self) -> usize {
        self.heap.fuel.affordable(GC_OBJECTS_PER_FUEL)
    }

    fn out_of_fuel(&mut self) -> LuaError {
        self.heap.fuel.exhaust()
    }

    /// The end of marking: the roots once more (they changed while marking went on) and every gray value traced; then
    /// the sweep begins. Out of fuel on the way, marking stays unfinished, and the next point ends it.
    fn gc_end_marking(&mut self) -> Result<(), LuaError> {
        self.push_roots()?;
        let done = self.trace_gray(usize::MAX)?;
        assert!(done, "an unbounded trace ends with no gray value left");
        debug_assert!(
            self.heap.partial.is_none(),
            "an unbounded trace ends every partial object"
        );
        // The worklist is empty until the next collection: its storage goes back, and out of the count with the sweep.
        self.heap.gray.release();
        self.heap.phase = Phase::Sweeping;
        self.gc_arena = SweepArena::Strings;
        self.gc_kept = 0;
        self.heap.swept_delta = 0;
        Ok(())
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
            let heap = &self.heap;
            let unswept = match self.gc_arena {
                SweepArena::Strings => heap.strings.unswept(),
                SweepArena::Tables => heap.tables.unswept(),
                SweepArena::Functions => heap.functions.unswept(),
                SweepArena::Cells => heap.cells.unswept(),
                SweepArena::Userdata => heap.userdata.unswept(),
                SweepArena::Threads => self.threads.unswept(),
                SweepArena::Done => 0,
            };
            let step = (budget - walked)
                .min(unswept)
                .min(self.payable_work(walked));
            if step == 0 {
                return Err(self.out_of_fuel());
            }
            self.pay_work(&mut walked, step);
            let heap = &mut self.heap;
            let (kept, slots) = match self.gc_arena {
                SweepArena::Strings => heap.sweep_strings(step),
                SweepArena::Tables => heap.tables.sweep(step, Table::bytes, |_, _| ()),
                SweepArena::Functions => heap.functions.sweep(step, function_bytes, |_, _| ()),
                SweepArena::Cells => heap
                    .cells
                    .sweep(step, |_| crate::heap::CELL_SIZE, |_, _| ()),
                SweepArena::Userdata => {
                    heap.userdata
                        .sweep(step, |u| crate::heap::USERDATA_SIZE + u.bytes, |_, _| ())
                }
                SweepArena::Threads => {
                    let current = self.current.index() as usize;
                    let running_bytes = THREAD_BYTES
                        + self.stack.capacity() * SLOT_BYTES
                        + self.frames.capacity() * FRAME_BYTES;
                    self.threads.sweep_indexed(
                        step,
                        |index, thread| {
                            if index == current {
                                running_bytes
                            } else {
                                thread.bytes()
                            }
                        },
                        |_, _| (),
                    )
                }
                SweepArena::Done => (0, 0),
            };
            debug_assert_eq!(slots, step, "a paid step walks every slot it paid for");
            crate::work::visit(crate::work::Work::Collector, slots);
            self.gc_kept += kept;
        }
    }

    /// The collector's units of work (4 a fuel, rounded down over a run of them) the fuel left pays for, after a run
    /// that already did `done` units and paid for them.
    fn payable_work(&self, done: usize) -> usize {
        let paid = done / GC_OBJECTS_PER_FUEL;
        let left = usize::try_from(self.heap.fuel.left).unwrap_or(usize::MAX);
        left.saturating_add(paid)
            .saturating_mul(GC_OBJECTS_PER_FUEL)
            .saturating_add(GC_OBJECTS_PER_FUEL - 1)
            .saturating_sub(done)
    }

    /// Pays for `units` more of a run that did `done` units: never fails for `units` up to `payable_work(done)`.
    fn pay_work(&mut self, done: &mut usize, units: usize) {
        let owed = (*done + units) / GC_OBJECTS_PER_FUEL - *done / GC_OBJECTS_PER_FUEL;
        self.heap.fuel.left -= owed as u64;
        *done += units;
    }

    fn shrink_swept_arena(&mut self, walked: &mut usize) {
        if !self.gc_shrink {
            return;
        }
        let work = match self.gc_arena {
            SweepArena::Strings if self.heap.strings.is_swept() => self.heap.strings.shrinkable(),
            SweepArena::Tables if self.heap.tables.is_swept() => self.heap.tables.shrinkable(),
            SweepArena::Functions if self.heap.functions.is_swept() => {
                self.heap.functions.shrinkable()
            }
            SweepArena::Cells if self.heap.cells.is_swept() => self.heap.cells.shrinkable(),
            SweepArena::Userdata if self.heap.userdata.is_swept() => {
                self.heap.userdata.shrinkable()
            }
            SweepArena::Threads if self.threads.is_swept() => self.threads.shrinkable(),
            _ => None,
        };
        let Some(work) = work else {
            return;
        };
        if work > self.payable_work(*walked) {
            return;
        }
        self.pay_work(walked, work);
        crate::work::visit(crate::work::Work::Collector, work);
        match self.gc_arena {
            SweepArena::Strings => self.heap.strings.shrink(),
            SweepArena::Tables => self.heap.tables.shrink(),
            SweepArena::Functions => self.heap.functions.shrink(),
            SweepArena::Cells => self.heap.cells.shrink(),
            SweepArena::Userdata => self.heap.userdata.shrink(),
            SweepArena::Threads => self.threads.shrink(),
            SweepArena::Done => {}
        }
    }

    /// When the arena being swept is done: counts its storage (and what goes with it), ends its sweep and returns
    /// true; false while it has slots left. Shrinking the string index or arena walks it: done, paid before as part of
    /// the run `walked` counts, when the fuel left pays for it, else left for another collection.
    fn gc_arena_swept(&mut self, walked: &mut usize) -> bool {
        if self.gc_arena == SweepArena::Strings && self.heap.strings.is_swept() {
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
            SweepArena::Strings if heap.strings.is_swept() => {
                heap.strings.end_sweep(crate::heap::STRING_OVERHEAD)
                    + heap.intern_size() * crate::heap::INTERN_ENTRY
            }
            SweepArena::Tables if heap.tables.is_swept() => {
                heap.tables.end_sweep(crate::heap::TABLE_SIZE)
            }
            SweepArena::Functions if heap.functions.is_swept() => {
                heap.functions.end_sweep(crate::heap::FUNCTION_SIZE)
            }
            SweepArena::Cells if heap.cells.is_swept() => {
                heap.cells.end_sweep(crate::heap::CELL_SIZE)
            }
            SweepArena::Userdata if heap.userdata.is_swept() => {
                heap.userdata.end_sweep(crate::heap::USERDATA_SIZE)
            }
            // Each thread's stack and frames (including the running thread's) were counted when its slot was swept.
            SweepArena::Threads if self.threads.is_swept() => {
                self.threads.end_sweep(THREAD_BYTES)
                    + self.heap.gray.bytes()
                    + self.pinned.capacity() * SLOT_BYTES
                    + self.temp_roots.capacity() * SLOT_BYTES
            }
            _ => return false,
        };
        self.gc_kept += storage;
        true
    }

    /// The end of the sweep: memory is what was kept, plus only what was charged in already-swept arenas/slots
    /// (avoiding double-counting objects that the sweep itself visited and counted in `gc_kept`).
    fn gc_end_sweep(&mut self) -> Result<(), LuaError> {
        let live = self.gc_kept + self.gc_protos + self.heap.swept_delta;
        self.heap.memory = live;
        self.heap.swept_delta = 0;
        self.heap.phase = Phase::Idle;
        self.gc_shrink = false;
        self.gc_threshold = if self.gc_requested {
            0
        } else {
            self.next_threshold(live)
        };
        if live > self.heap.cap
            || live.saturating_add(self.heap.transient)
                > self.heap.cap.saturating_add(self.heap.cap / 4)
        {
            return Err(LuaError::Limit(Limit::Memory));
        }
        Ok(())
    }

    /// Marks one value and grays what it refers to; returns the work it was (0 for a value already marked).
    pub(super) fn trace(&mut self, value: SlotVal) -> usize {
        let heap = &mut self.heap;
        match value {
            SlotVal::String(s) => usize::from(heap.strings.mark(s)),
            SlotVal::Table(t) => {
                if !heap.tables.mark(t) {
                    return 0;
                }
                let table = heap.tables.get(t);
                if let Some(mt) = table.metatable {
                    heap.gray.push(SlotVal::Table(mt));
                }
                self.heap.partial = Some(Partial::Table {
                    id: t,
                    entries: table.entry_count(),
                    array: None,
                });
                1
            }
            SlotVal::Function(f) => {
                if !heap.functions.mark(f) {
                    return 0;
                }
                match heap.functions.get(f) {
                    Function::Lua {
                        proto,
                        upvalues,
                        env,
                    } => {
                        let (proto, cells, env) = (proto.clone(), upvalues.clone(), *env);
                        heap.gray.extend(cells.iter().map(|c| SlotVal::Cell(*c)));
                        heap.gray.push(SlotVal::Table(env));
                        1 + cells.len() + self.trace_proto(proto)
                    }
                    Function::Native { upvalues, .. } => {
                        let upvalues = upvalues.to_vec();
                        let work = 1 + upvalues.len();
                        heap.gray.extend(upvalues);
                        work
                    }
                }
            }
            SlotVal::Cell(c) => {
                if !heap.cells.mark(c) {
                    return 0;
                }
                let inner = *heap.cells.get(c);
                heap.gray.push(inner);
                1
            }
            SlotVal::Userdata(u) => {
                if !heap.userdata.mark(u) {
                    return 0;
                }
                if let Some(mt) = heap.userdata.get(u).metatable {
                    heap.gray.push(SlotVal::Table(mt));
                }
                1
            }
            SlotVal::Thread(t) => {
                if !self.threads.mark(t) {
                    return 0;
                }
                // Frames are bounded by the call depth; the stack, as large as the frames' registers, goes in pieces.
                // The coroutine that resumed this one needs no edge: the call that resumed it holds this coroutine
                // (or the function `wrap` made) in its own stack, which is a root or reached in turn from main's.
                let thread = self.threads.get(t);
                Self::push_frames(&thread.frames, &mut self.heap.gray);
                self.heap.partial = Some(Partial::Thread {
                    id: t,
                    stack: thread.stack.len(),
                });
                1 + thread.frames.len()
            }
            SlotVal::Nil | SlotVal::Boolean(_) | SlotVal::Number(_) => 0,
        }
    }

    /// Grays a function's constants and its nested functions' (once per collection); returns the work.
    fn trace_proto(&mut self, proto: Rc<Proto>) -> usize {
        let epoch = self.gc_epoch;
        let mut protos = vec![proto];
        let mut work = 0;
        while let Some(proto) = protos.pop() {
            if proto.visited.replace(epoch) == epoch {
                continue;
            }
            self.gc_protos += proto.bytes();
            self.heap.gray.extend_from_slice(&proto.constants);
            self.heap.gray.push(SlotVal::String(proto.source));
            protos.extend(proto.protos.iter().cloned());
            work += 1 + proto.constants.len();
        }
        work
    }
}
