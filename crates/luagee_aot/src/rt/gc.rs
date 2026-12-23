//! The collector: stop the world, mark, sweep. It runs only where the generated code polls it, so between two polls
//! no object moves or dies; what is live there is the shadow stack below `top`, the statics and the poll's own list.

use std::mem::{replace, take};

use super::async_rt::{Status, Thread};
use super::error::R;
use super::table::{Spare, Table};
use super::value::{NIL, Value};
use super::{Cold, Func, Tm, User, Vm};

/// The least allocation between two collections, in bytes.
pub(super) const FLOOR: isize = 1 << 20;

/// So many objects are swept, and so many bytes marked, for one unit of fuel.
const OBJECTS: usize = 4;
const LIVE_BYTES: usize = 256;

/// Two collections in a row mark with one of these bits each; a free place has both. It counts as seen, so a reference
/// to it that is out of date leads nowhere.
pub(super) const FREE: u8 = 1 | 2;

/// So many places of an arena are swept, or passed over, together.
const BLOCK: usize = 256;

/// Under stress an arena of up to so many places grows rather than use one again: whoever goes on with an object the
/// collector was not told of finds its place empty, not another object that happens to do as well.
const UNUSED: usize = 2048;

/// The free places of an arena, each linked to the next one up.
#[derive(Default)]
pub(super) struct Places {
    /// The lowest, which the next object takes. 0 is none: the first place of an arena is never free.
    pub next: u32,
    /// The blocks the last sweep left something in.
    held: Vec<bool>,
    /// How long the arena was when its free places were withdrawn: up to there nothing was made since.
    withdrawn: usize,
}

impl Places {
    /// Frees what is dead behind the first `kept` places of an arena, and gives the bytes of what lives. `look` clears
    /// a dead object, or tells the size of a living one.
    ///
    /// Where no object went since the last sweep, all is as that one left it, and a block it emptied is passed over:
    /// a program that needed a large arena once does not pay for it at every collection.
    pub fn sweep<T>(
        &mut self,
        arena: &mut [T],
        kept: usize,
        link: impl Fn(&mut T, u32),
        mut look: impl FnMut(usize, &mut T) -> Option<isize>,
    ) -> isize {
        let untouched = match take(&mut self.next) {
            0 => arena.len(),
            next => next as usize,
        };
        let withdrawn = take(&mut self.withdrawn);
        let mut live = 0;
        let blocks = arena[kept..].chunks_mut(BLOCK);
        self.held.resize(blocks.len(), true);
        for (n, (block, held)) in blocks.zip(&mut self.held).enumerate().rev() {
            let start = kept + n * BLOCK;
            if (start >= untouched || start + BLOCK <= withdrawn) && !*held {
                // Its links are there, but for the last, which leads out of it.
                if let Some(last) = block.last_mut() {
                    link(last, replace(&mut self.next, start as u32));
                }
                continue;
            }
            *held = false;
            for (i, place) in block.iter_mut().enumerate().rev() {
                if let Some(size) = look(start + i, place) {
                    live += size;
                    *held = true;
                } else {
                    link(place, replace(&mut self.next, (start + i) as u32));
                }
            }
        }
        live
    }

    /// Has the next objects made at the end of an arena of some length, and leaves alone what is free in it.
    fn withdraw(&mut self, len: usize) {
        (self.next, self.withdrawn) = (0, len);
    }
}

/// How a table holds its keys and values, from its metatable's `__mode`.
#[derive(Clone, Copy)]
struct Weak {
    keys: bool,
    values: bool,
}

#[derive(Default)]
struct Marker {
    epoch: u8,
    gray: Vec<Value>,
    /// Tables with weak keys or values met so far.
    weak: Vec<(usize, Weak)>,
}

impl Vm {
    /// Collects once enough was allocated since the last time. `live` is what the polling code still needs. Only a
    /// finalizer can fail.
    #[inline(always)]
    pub fn poll(&mut self, live: &[Value]) -> R<()> {
        if self.debt > 0 {
            self.collect_unless_hosting(live)
        } else {
            Ok(())
        }
    }

    /// What a host's function holds nobody told the collector: it waits until that function is over.
    #[inline(never)]
    #[cold]
    fn collect_unless_hosting(&mut self, live: &[Value]) -> R<()> {
        if self.x.hosting > 0 {
            Ok(())
        } else {
            self.collect(live)
        }
    }

    #[inline(never)]
    #[cold]
    pub fn collect(&mut self, live: &[Value]) -> R<()> {
        self.x.epoch ^= FREE;
        let mut m = Marker {
            epoch: self.x.epoch,
            ..Marker::default()
        };
        m.gray.extend_from_slice(live);
        self.mark_roots(&mut m);
        self.trace(&mut m);
        self.clear_weak(&m, true);
        self.condemn(&mut m);
        self.trace(&mut m);
        self.clear_weak(&m, false);
        let live_bytes = self.sweep(m.epoch);
        self.debt = if self.x.stress {
            1
        } else {
            -live_bytes.max(FLOOR)
        };
        self.x.base = live_bytes - self.debt;
        if self.x.condemned.is_empty() {
            Ok(())
        } else {
            self.run_finalizers(live)
        }
    }

    /// What a collection costs in fuel: it looks at the values in use, and at every object, dead ones too.
    pub(super) fn collection_work(&self) -> usize {
        let objects = self.tables.len()
            + self.funcs.len()
            + self.strs.len()
            + self.cells.len()
            + self.x.users.len();
        objects / OBJECTS + usize::try_from(self.memory()).unwrap_or(0) / LIVE_BYTES
    }

    /// The bytes in use, as `collectgarbage("count")` reports them.
    pub fn memory(&self) -> isize {
        self.x.base + self.debt
    }

    /// Whether to collect at every chance.
    pub fn set_stress(&mut self, stress: bool) {
        self.x.stress = stress;
        if stress {
            let used = self.memory();
            self.debt = self.debt.max(1);
            self.x.base = used - self.debt;
        }
    }

    fn mark_roots(&mut self, m: &mut Marker) {
        m.gray.extend_from_slice(&self.stack[..self.top]);
        m.gray.extend_from_slice(&self.s);
        let x = &self.x;
        m.gray.extend_from_slice(&x.roots);
        m.gray.extend_from_slice(&x.pins);
        m.gray.extend_from_slice(&x.loading);
        m.gray.extend(&x.condemned);
        m.gray.extend([x.err, x.string_meta]);
        x.trace.children(&mut m.gray);
        let active = x
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| t.status == Status::Active);
        m.gray.extend(active.map(|(i, _)| Value::thread(i as u32)));
        let (tables, funcs) = (
            super::lib::TABLES + x.program.pinned_tables,
            1 + super::lib::FUNCTIONS + x.program.pinned_funcs,
        );
        m.gray.extend((0..tables as u32).map(Value::table));
        m.gray.extend((0..funcs as u32).map(Value::func));
    }

    fn trace(&mut self, m: &mut Marker) {
        loop {
            while let Some(value) = m.gray.pop() {
                self.visit(value, m);
            }
            // An entry with a weak key keeps its value only while something else keeps the key.
            for i in 0..m.weak.len() {
                let (table, weak) = m.weak[i];
                if weak.keys && !weak.values {
                    for entry in self.tables[table].entries() {
                        if entry.value.is_object() && self.is_marked(entry.key, m.epoch) {
                            m.gray.push(entry.value);
                        }
                    }
                }
            }
            m.gray.retain(|&v| !self.is_marked(v, m.epoch));
            if m.gray.is_empty() {
                return;
            }
        }
    }

    #[inline(always)]
    fn is_marked(&self, value: Value, epoch: u8) -> bool {
        let i = value.at();
        match value {
            _ if !value.is_object() => true,
            _ if value.is_table() => self.tables[i].mark & epoch != 0,
            _ if value.is_heap_str() => i < self.x.constants || self.strs[i].mark & epoch != 0,
            _ if value.is_func() => self.funcs[i].mark & epoch != 0,
            _ if value.is_user() => self.x.users[i].mark & epoch != 0,
            _ if value.is_cell() => self.x.cell_marks.get(i).is_some_and(|m| m & epoch != 0),
            _ => self.x.threads[i].mark & epoch != 0,
        }
    }

    fn visit(&mut self, value: Value, m: &mut Marker) {
        if self.is_marked(value, m.epoch) {
            return;
        }
        let i = value.at();
        if value.is_table() {
            let weak = self.weakness(&self.tables[i]);
            let t = &mut self.tables[i];
            t.mark = m.epoch;
            if t.meta != 0 {
                m.gray.push(Value::table(t.meta));
            }
            m.gray.extend(t.slots.iter().filter(|v| v.is_object()));
            m.gray.extend(t.more.iter().filter(|v| v.is_object()));
            if weak.keys || weak.values {
                m.weak.push((i, weak));
            }
            if !weak.values {
                for item in &t.arr {
                    // Strings lead nowhere: many are seen here, and none has to wait.
                    if item.is_heap_str() {
                        self.strs[item.at()].mark = m.epoch;
                    } else if item.is_object() {
                        m.gray.push(*item);
                    }
                }
            }
            for entry in t.entries() {
                if !weak.keys && entry.key.is_object() {
                    m.gray.push(entry.key);
                }
                if !weak.keys && !weak.values && entry.value.is_object() {
                    m.gray.push(entry.value);
                }
            }
            // Strings are values, never removed from a weak table.
            if weak.keys || weak.values {
                let strings = t
                    .arr
                    .iter()
                    .copied()
                    .chain(t.entries().iter().flat_map(|e| [e.key, e.value]));
                m.gray.extend(strings.filter(|v| v.is_heap_str()));
            }
        } else if value.is_heap_str() {
            self.strs[i].mark = m.epoch;
        } else if value.is_func() {
            let f = &mut self.funcs[i];
            f.mark = m.epoch;
            m.gray
                .extend(f.up.iter().chain(f.more.iter()).filter(|v| v.is_object()));
            m.gray.push(Value::table(f.env));
        } else if value.is_user() {
            let user = &mut self.x.users[i];
            user.mark = m.epoch;
            m.gray.push(Value::table(user.meta));
            user.data.children(&mut m.gray);
        } else if value.is_cell() {
            if self.x.cell_marks.len() < self.cells.len() {
                self.x.cell_marks.resize(self.cells.len(), 0);
            }
            self.x.cell_marks[i] = m.epoch;
            m.gray.push(self.cells[i]);
        } else {
            let thread = &mut self.x.threads[i];
            thread.mark = m.epoch;
            thread.children(&mut m.gray);
            if let Some(trace) = self.x.traces.get(i) {
                trace.children(&mut m.gray);
            }
        }
    }

    fn weakness(&self, t: &Table) -> Weak {
        let mode = match t.meta {
            0 => NIL,
            meta => self.metamethod_of(meta, Tm::Mode),
        };
        let mut scratch = [0; 8];
        let mode: &[u8] = match mode.is_str() {
            true => self.bytes(mode, &mut scratch),
            false => b"",
        };
        Weak {
            keys: mode.contains(&b'k'),
            values: mode.contains(&b'v'),
        }
    }

    /// Drops the entries of weak tables whose object died: values before finalizers run, keys after.
    fn clear_weak(&mut self, m: &Marker, before_finalizers: bool) {
        for &(table, weak) in &m.weak {
            let mut t = replace(&mut self.tables[table], Table::new(0));
            let dead = |v: Value| !self.is_marked(v, m.epoch) && v != Value::table(table as u32);
            // As a weak value, a userdata is gone once its finalizer ran, even if that kept it alive.
            let gone = |v: Value| dead(v) || (v.is_user() && !self.x.users[v.at()].finalize);
            if weak.values {
                t.arr
                    .iter_mut()
                    .filter(|v| gone(**v))
                    .for_each(|v| *v = NIL);
            }
            let len = t.hash_len as usize;
            for entry in &mut t.hash[..len] {
                let key_died = weak.keys && dead(entry.key);
                if (weak.values && gone(entry.value)) || (key_died && !before_finalizers) {
                    entry.value = NIL;
                    if key_died {
                        entry.key = NIL;
                    }
                    t.absent.set(0);
                }
            }
            self.tables[table] = t;
        }
    }

    /// Queues the dead userdata with a `__gc` metamethod, newest first; they live until it ran.
    fn condemn(&mut self, m: &mut Marker) {
        let mut condemned = Vec::new();
        for i in (0..self.x.users.len()).rev() {
            let user = &self.x.users[i];
            if user.mark != m.epoch
                && user.finalize
                && user.meta != 0
                && self.metamethod_of(user.meta, Tm::Gc) != NIL
            {
                condemned.push((user.serial, Value::user(i as u32)));
            }
        }
        condemned.sort_unstable_by_key(|&(serial, _)| std::cmp::Reverse(serial));
        for (_, user) in condemned {
            self.x.users[user.at()].finalize = false;
            m.gray.push(user);
            self.x.condemned.push_back(user);
        }
    }

    /// Runs the queued finalizers. One that collects runs those after it before it ends itself; one that fails leaves
    /// them to the next collection, and its error to the code that asked for this one.
    #[cold]
    fn run_finalizers(&mut self, live: &[Value]) -> R<()> {
        let base = self.top;
        self.reserve(live.len());
        self.stack[base..base + live.len()].copy_from_slice(live);
        self.top += live.len();
        let mut outcome = Ok(());
        while outcome.is_ok() {
            let Some(user) = self.x.condemned.pop_front() else {
                break;
            };
            let finalizer = self.metamethod_of(self.x.users[user.at()].meta, Tm::Gc);
            // It may be gone since the userdata died.
            if finalizer != NIL {
                outcome = self.invoke(finalizer, &[user]).map(|_| ());
            }
        }
        self.top = base;
        outcome
    }

    fn sweep(&mut self, epoch: u8) -> isize {
        let strings = self.sweep_strings(epoch);
        let Cold {
            free,
            spare,
            tables,
            funcs,
            cell_marks,
            users,
            threads,
            stress,
            hosted,
            texts,
            ..
        } = &mut *self.x;
        *texts = crate::host::Texts::default();
        // A table made once keeps its index; what it held is gone with it.
        for t in self.tables[..*tables]
            .iter_mut()
            .filter(|t| t.mark != epoch)
        {
            *t = Table::new(0);
        }
        *spare = Spare::default();
        let link = |t: &mut Table, next| t.meta = next;
        let tables = free.tables.sweep(&mut self.tables, *tables, link, |_, t| {
            if t.mark == epoch {
                return Some(super::TABLE_SIZE + t.storage());
            }
            // A small array's storage serves the next table made here.
            if t.arr.capacity() > 8 {
                spare.keep_array(take(&mut t.arr));
            }
            t.arr.clear();
            if !t.hash.is_empty() {
                spare.keep_hash(take(&mut t.hash));
            }
            if !t.more.is_empty() {
                spare.keep_fields(take(&mut t.more));
            }
            (t.hash_len, t.mark, t.flags) = (0, FREE, 0);
            t.absent.set(0);
            if *stress {
                t.slots.fill(NIL);
            }
            None
        });
        let link = |f: &mut Func, next| f.proto = next;
        let funcs = free.funcs.sweep(&mut self.funcs, *funcs, link, |_, f| {
            let lives = f.mark == epoch;
            if !lives && f.mark != FREE && f.proto == super::HOSTED {
                hosted.remove(f.up[0].f() as usize);
            }
            if *stress && !lives {
                *f = Func::new(super::call::unset, super::call::spill, 0);
            }
            f.mark = if lives { epoch } else { FREE };
            lives.then_some(super::FUNC_SIZE)
        });
        cell_marks.resize(self.cells.len(), 0);
        let link = |cell: &mut Value, next| *cell = Value(u64::from(next));
        let cells = free.cells.sweep(&mut self.cells, 1, link, |i, _| {
            let lives = cell_marks[i] == epoch;
            cell_marks[i] = if lives { epoch } else { FREE };
            lives.then_some(8)
        });
        let users_len = users.len();
        let link = |user: &mut User, next| user.meta = next;
        let users = free.users.sweep(users, 1, link, |_, user| {
            if user.mark == epoch {
                return Some(super::USER_SIZE);
            }
            *user = User {
                mark: FREE,
                ..User::default()
            };
            None
        });
        free.threads.sweep(threads, 1, Thread::link, |_, thread| {
            if thread.mark == epoch {
                return Some(0);
            }
            thread.release();
            thread.mark = FREE;
            None
        });
        if *stress {
            for (places, len) in [
                (&mut free.strs, self.strs.len()),
                (&mut free.tables, self.tables.len()),
                (&mut free.funcs, self.funcs.len()),
                (&mut free.cells, self.cells.len()),
                (&mut free.users, users_len),
                (&mut free.threads, threads.len()),
            ] {
                if len <= UNUSED {
                    places.withdraw(len);
                }
            }
        }
        strings + tables + funcs + cells + users
    }
}
