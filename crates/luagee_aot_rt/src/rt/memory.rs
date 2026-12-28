//! The limit on memory.
//!
//! What a program holds is counted in two parts. [`Vm::memory`] is what its objects take: the collector goes by it, and
//! it is the same on every platform. The [`Account`] has the rest: the places of arenas no object is in, stacks, the
//! index of strings, coroutines' code, texts under way. A collection measures that; until the next one only what grows
//! by itself, and seldom, is added to it. So what generated code does all the time, making objects, counts nothing it did not count
//! without a limit.
//!
//! As with the interpreter, a collection that finds more alive than the limit allows is the end of the program. Up to
//! the next collection it may hold a quarter more, and what does not fit into that either is refused before it is
//! allocated. No `pcall` catches either end.

use luagee_core::Limit;

use super::error::{R, Thrown};
use super::table::Spare;
use super::value::Value;
use super::{Cold, FUNC_SIZE, Limits, STR_SIZE, TABLE_SIZE, USER_SIZE, Vm, async_rt, trace};

/// Text up to this length is made without asking whether there is room for it.
const SMALL: usize = 1 << 16;

/// An arena that is full grows by this many places at least, and by this part of itself.
const PLACES: usize = 64;
const PART: usize = 16;

/// What a captured variable takes, and its mark.
pub(super) const CELL_SIZE: isize = 8;

/// No object is larger, but for what it holds elsewhere.
pub(crate) const OBJECT: usize = 128;

#[derive(Debug)]
pub(super) struct Account {
    limit: isize,
    /// The bytes held besides those of [`Vm::memory`], but for what waits for its next use ([`Spare`]).
    pub aside: isize,
    /// Those among them that code of the library holds only until it is done: no part of what is alive.
    pub passing: isize,
    /// The longest text a program may build, and the longest one that is not asked about.
    longest: usize,
    small: usize,
}

impl Default for Account {
    /// No limit.
    fn default() -> Account {
        Account {
            limit: isize::MAX / 2,
            aside: 0,
            passing: 0,
            longest: usize::MAX,
            small: SMALL,
        }
    }
}

impl Account {
    fn ceiling(&self) -> isize {
        self.limit + self.limit / 4
    }
}

/// Puts an object at the end of an arena.
#[inline(always)]
pub(super) fn push<T>(arena: &mut Vec<T>, object: T, size: isize, x: &mut Cold, debt: &mut isize) {
    if arena.len() == arena.capacity() {
        widen(arena, size, x, debt);
    }
    arena.push(object);
}

/// Gives an arena that is full more room: as much again, or less of it where memory is short. That is not refused: an
/// object is small, and how many a program makes before the next poll is bounded by its text. What goes too far is
/// found there. It is told no more than it needs: so the compiler of the generated code knows what stays as it was.
#[cold]
#[inline(never)]
fn widen<T>(arena: &mut Vec<T>, size: isize, x: &mut Cold, debt: &mut isize) {
    let before = arena.capacity();
    let most = usize::try_from(x.room(*debt) / 4 / size).unwrap_or(0);
    let more = before.min(most).max(before / PART).max(PLACES);
    arena.reserve_exact(more);
    x.account.aside += (arena.capacity() - before) as isize * size;
    x.part_with_spare(*debt);
    if x.held(*debt) > x.account.ceiling() {
        x.fall_due(debt);
    }
}

pub(super) fn bytes_of<T>(items: &[T]) -> isize {
    size_of_val(items) as isize
}

/// The bytes of the places of an arena that no object is in.
pub(super) fn vacant<T>(arena: &Vec<T>, objects: usize, size: isize) -> isize {
    (arena.capacity() - objects) as isize * size
}

impl Cold {
    fn held(&self, debt: isize) -> isize {
        self.base + debt + self.account.aside + self.spare.bytes() + self.texts.size() as isize
    }

    /// How many bytes more there may be. What waits for its next use is no obstacle: it goes if it is in the way.
    fn room(&self, debt: isize) -> isize {
        self.account.ceiling() - (self.held(debt) - self.spare.bytes())
    }

    #[inline]
    fn part_with_spare(&mut self, debt: isize) {
        if self.held(debt) > self.account.ceiling() {
            self.spare = Spare::default();
        }
    }

    /// Has the next poll collect.
    fn fall_due(&mut self, debt: &mut isize) {
        let used = self.base + *debt;
        *debt = (*debt).max(1);
        self.base = used - *debt;
    }

    /// Counts side-table bytes and marks collection due if adding them crosses the ceiling.
    #[inline]
    pub(super) fn count_aside_and_check(&mut self, bytes: isize, debt: &mut isize) {
        self.account.aside += bytes;
        if bytes > 0 {
            self.part_with_spare(*debt);
            if self.held(*debt) > self.account.ceiling() {
                self.fall_due(debt);
            }
        }
    }
}

impl Vm {
    /// The bytes a program holds, all told.
    pub(crate) fn held(&self) -> isize {
        self.x.held(self.debt)
    }

    pub(super) fn limit_memory(&mut self, limits: &Limits) {
        let limit = isize::try_from(limits.memory).unwrap_or(isize::MAX);
        self.x.account.limit = limit.min(isize::MAX / 2);
        self.x.account.longest = limits.string_length;
        self.x.account.small = limits.string_length.min(SMALL);
        if !self.x.stress {
            self.collect_after((-self.debt).max(1));
        }
    }

    /// Has the next collection wait for so many more bytes: never so many that what lives and what may be collected
    /// come to more than the ceiling together.
    pub(super) fn collect_after(&mut self, bytes: isize) {
        let used = self.memory();
        self.debt = -bytes.min(self.x.account.limit / 4).max(1);
        self.x.base = used - self.debt;
    }

    /// Has the next poll collect.
    pub(super) fn fall_due(&mut self) {
        self.x.fall_due(&mut self.debt);
    }

    /// Has the next collection come so many bytes sooner. What is held stays what it is.
    pub(super) fn hasten(&mut self, bytes: isize) {
        if bytes <= 0 {
            return;
        }
        let max_debt = isize::MAX - self.debt.max(0);
        let max_base = self.x.base.saturating_sub(isize::MIN);
        let shift = bytes.min(max_debt).min(max_base);
        self.debt += shift;
        self.x.base -= shift;
    }

    /// Makes sure that there is room for so many bytes more, before they are allocated.
    #[inline]
    pub(crate) fn admit(&mut self, bytes: usize) -> R<()> {
        let bytes = isize::try_from(bytes).unwrap_or(isize::MAX);
        if self.held().saturating_add(bytes) <= self.x.account.ceiling() {
            return Ok(());
        }
        self.make_way(bytes)
    }

    /// What only waits for its next use goes first.
    #[cold]
    #[inline(never)]
    fn make_way(&mut self, bytes: isize) -> R<()> {
        self.x.spare = Spare::default();
        let scratch = std::mem::take(&mut self.x.scratch);
        self.count_aside(-(scratch.capacity() as isize));
        if self.held().saturating_add(bytes) <= self.x.account.ceiling() {
            return Ok(());
        }
        Err(self.out_of_memory())
    }

    #[cold]
    pub(super) fn out_of_memory(&mut self) -> Thrown {
        self.end(Limit::Memory)
    }

    /// Tells the storage of tables how much more there may be.
    pub(super) fn allow_growth(&mut self) {
        self.x.spare.room = self.x.room(self.debt);
    }

    /// Lets what waits for its next use go if there is too much with it.
    #[inline]
    pub(super) fn part_with_spare(&mut self) {
        self.x.part_with_spare(self.debt);
    }

    #[inline(always)]
    pub(super) fn longest_unasked(&self) -> usize {
        self.x.account.small
    }

    /// Whether text of some length is asked about before it is made.
    #[inline(always)]
    pub(super) fn is_long(&self, length: usize) -> bool {
        length > self.longest_unasked()
    }

    /// How many bytes more there may be, for work that has a limit of its own.
    pub(super) fn memory_left(&self) -> usize {
        usize::try_from(self.x.room(self.debt)).unwrap_or(0)
    }

    /// The longest text there may be.
    pub(super) fn longest(&self) -> usize {
        self.x.account.longest
    }

    /// Text of some length may be made.
    #[inline(always)]
    pub(crate) fn check_length(&mut self, length: usize) -> R<()> {
        if self.is_long(length) {
            return self.check_long(length);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn check_long(&mut self, length: usize) -> R<()> {
        if length > self.x.account.longest {
            return Err(self.error("string length overflow"));
        }
        self.admit(length)
    }

    /// Counts bytes outside of objects that were just allocated, or given back.
    #[inline]
    pub(super) fn count_aside(&mut self, bytes: isize) {
        self.x.account.aside += bytes;
    }

    /// Roots a host-pinned value, matching the interpreter's pin list growth fuel and memory accounting.
    pub(crate) fn pin_value(&mut self, value: Value) -> R<()> {
        self.pay(1_u64)?;
        if self.x.pins.len() == self.x.pins.capacity() {
            let growth = self.x.pins.capacity().max(4);
            self.pay(1 + self.x.pins.len() as u64 / 8)?;
            let bytes = growth
                .checked_mul(size_of::<Value>())
                .ok_or_else(|| self.out_of_memory())?;
            self.admit(bytes)?;
            let before = self.x.pins.capacity();
            self.x.pins.reserve_exact(growth);
            let added = (self.x.pins.capacity() - before) * size_of::<Value>();
            self.x.count_aside_and_check(added as isize, &mut self.debt);
        }
        self.x.pins.push(value);
        Ok(())
    }

    /// Counts bytes that code of the library holds until it is done, or gave back.
    pub(super) fn pass(&mut self, bytes: isize) {
        self.x.account.passing += bytes;
        self.count_aside(bytes);
        if bytes > 0 && self.held() > self.x.account.ceiling() {
            self.fall_due();
        }
    }

    /// Runs code that holds so many bytes in a way of its own.
    #[cfg(feature = "open")]
    pub(super) fn passing<T>(&mut self, bytes: usize, work: impl FnOnce(&mut Vm) -> R<T>) -> R<T> {
        self.admit(bytes)?;
        let bytes = bytes as isize;
        self.pass(bytes);
        let outcome = work(self);
        self.pass(-bytes);
        outcome
    }

    /// Whether more is held than may be: some of it is garbage, or the program is at its end.
    pub(crate) fn is_over(&self) -> bool {
        let (held, account) = (self.held(), &self.x.account);
        held - account.passing > account.limit || held > account.ceiling()
    }

    /// Before a host's call: what earlier ones left is garbage, and this one may have no loop of its own to collect it.
    pub(crate) fn tidy_between_calls(&mut self, live: &[Value]) -> R<()> {
        if self.is_over() {
            self.fall_due();
        }
        self.poll_openly(live)
    }

    /// While a host's function runs nothing is collected, so all it can do about memory is to end.
    pub(super) fn check_ceiling(&mut self) -> R<()> {
        self.admit(0)
    }

    /// The end of a collection: what lives must be within the limit. Where only empty places are too many, they go.
    pub(super) fn check_live(&mut self) -> R<()> {
        if self.is_over() {
            self.give_back();
            if self.is_over() {
                return Err(self.out_of_memory());
            }
        }
        Ok(())
    }

    /// What is held besides objects and the arenas' vacant places.
    pub(super) fn measure_rest(&self) -> isize {
        let x = &self.x;
        let stacks = x.stacks.iter().map(|stack| bytes_of(stack)).sum::<isize>();
        let traces = x.traces.iter().chain([&x.trace]).map(trace::Trace::size);
        let buffers = x.scratch.capacity() + x.out.capacity() + x.cell_marks.capacity();
        let values = x.pins.capacity() + x.roots.capacity();
        let watch = x.watch.as_ref().map_or(0, |watch| watch.size());
        let hosted = x.hosted.size() + x.loads.size() + watch + x.orders.size() + x.waitlist.size();
        bytes_of(&self.stack)
            + bytes_of(&self.s)
            + bytes_of(&self.n)
            + stacks
            + traces.sum::<isize>()
            + x.interner.size()
            + (buffers + 8 * values + hosted) as isize
            + x.account.passing
    }

    /// Everything a program holds, looked at one by one.
    pub(super) fn measure(&self) -> isize {
        let x = &self.x;
        let tables = self.tables.iter().map(super::Table::storage);
        let funcs = self.funcs.iter().map(|f| bytes_of(&f.more));
        let strs = self.strs.iter().map(|s| s.size() - STR_SIZE);
        let users = x.users.iter().map(|user| user.size() - USER_SIZE);
        let threads = x.threads.iter().map(async_rt::Thread::size);
        let objects = tables.chain(funcs).chain(strs).chain(users).chain(threads);
        objects.sum::<isize>()
            + vacant(&self.tables, 0, TABLE_SIZE)
            + vacant(&self.funcs, 0, FUNC_SIZE)
            + vacant(&self.strs, 0, STR_SIZE)
            + vacant(&self.cells, 0, CELL_SIZE)
            + vacant(&x.users, 0, USER_SIZE)
            + vacant(&x.threads, 0, async_rt::PLACE_SIZE)
            + x.spare.bytes()
            + x.texts.size() as isize
            + self.measure_rest()
    }
}
