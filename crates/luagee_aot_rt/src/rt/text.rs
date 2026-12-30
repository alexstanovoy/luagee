//! Texts under way.
//!
//! A text is no object until it is done, and code of the program may run before that: a `__tostring`, the function of a
//! `gsub`, a reader of sources. Each may begin another one. So what a text takes is counted from its first byte on, as
//! *passing*: a collection finds it neither alive nor dead, but no more may be held for it. It is asked for before it is
//! allocated, and taken off again whichever way the work on it ends.

use super::Vm;
use super::error::R;
use super::num::number;
use super::value::Value;
use luagee_core::fuel::ByteFuel;

/// The most storage that is kept for the next text.
const KEPT: usize = 1 << 20;

/// The least storage a text gets.
const LEAST: usize = 8;

/// A text that grows. [`Vm::with_text`] lends one, and a string buffer's is one while something is put into it.
#[derive(Debug)]
pub struct Text {
    bytes: Vec<u8>,
    /// How much of its storage is counted: all but what small pieces made of it since the last look.
    counted: usize,
    /// How long it may get before anybody has to be asked, and at all.
    unasked: usize,
    longest: usize,
    /// Incremental byte-copy fuel accumulator matching the interpreter's buffer accounting.
    fuel: ByteFuel,
}

impl std::ops::Deref for Text {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Pieces that the program's own code has in it: they are few and short, so the next look at the text sees to them.
impl Text {
    #[inline(always)]
    pub fn push(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    #[inline(always)]
    pub fn extend_from_slice(&mut self, piece: &[u8]) {
        self.bytes.extend_from_slice(piece);
    }
}

/// What goes into a text that has room for it.
impl Text {
    /// A text in storage that is counted.
    fn of(bytes: Vec<u8>, longest: usize) -> Text {
        let counted = bytes.capacity();
        Text {
            bytes,
            counted,
            unasked: counted.min(longest),
            longest,
            fuel: ByteFuel::new(),
        }
    }

    pub(super) fn extend(&mut self, bytes: impl Iterator<Item = u8>) {
        self.bytes.extend(bytes);
    }

    #[inline(always)]
    pub(super) fn fill(&mut self, count: usize, byte: u8) {
        if count > 0 {
            self.bytes.resize(self.bytes.len() + count, byte);
        }
    }
}

impl Vm {
    /// Runs code that puts a text together, in storage that is kept for that: most are short, and need none of their own.
    #[inline]
    pub fn with_text<T>(&mut self, work: impl FnOnce(&mut Vm, &mut Text) -> R<T>) -> R<T> {
        self.with_text_up_to(self.longest(), work)
    }

    /// The same for a text that has a limit of its own.
    #[inline]
    pub(super) fn with_text_up_to<T>(
        &mut self,
        longest: usize,
        work: impl FnOnce(&mut Vm, &mut Text) -> R<T>,
    ) -> R<T> {
        let bytes = std::mem::take(&mut self.x.scratch);
        // What is kept is counted among the rest that is held; from here on it is passing, too.
        self.x.account.passing += bytes.capacity() as isize;
        let mut text = Text::of(bytes, longest);
        text.bytes.clear();
        let outcome = work(self, &mut text);
        self.keep_text(text);
        outcome
    }

    /// A string whose text some code puts together.
    pub fn built(&mut self, build: impl FnOnce(&mut Vm, &mut Text) -> R<()>) -> R<Value> {
        self.with_text(|vm, text| {
            build(vm, text)?;
            vm.finished(text)
        })
    }

    /// The string a text becomes, which has nothing in it after that.
    #[inline(always)]
    pub(super) fn finished(&mut self, text: &mut Text) -> R<Value> {
        self.check_length(text.len())?;
        if text.bytes.capacity() <= KEPT {
            return Ok(self.str(text));
        }
        let bytes = std::mem::take(&mut text.bytes);
        self.pass(-(text.counted as isize));
        (text.counted, text.unasked) = (0, 0);
        Ok(self.str(&bytes))
    }

    #[inline(always)]
    pub(super) fn keep_text(&mut self, text: Text) {
        // Most texts found room in what was kept, and nobody has kept another since.
        let same = text.bytes.capacity() == text.counted && text.counted <= KEPT;
        if same && self.x.scratch.capacity() == 0 {
            self.x.account.passing -= text.counted as isize;
            self.x.scratch = text.bytes;
            return;
        }
        self.keep_other_text(text);
    }

    /// Takes a suspended coroutine's output buffer into a `Text` for one synchronous step.
    pub(super) fn take_thread_text(
        &mut self,
        bytes: Vec<u8>,
        fuel: ByteFuel,
        tracked: u32,
    ) -> Text {
        let tracked_usize = tracked as usize;
        let thread = self.x.current as usize;
        self.x.threads[thread].code -= tracked;
        self.count_aside(-(tracked_usize as isize));
        self.pass(tracked_usize as isize);
        let longest = self.longest();
        Text {
            bytes,
            counted: tracked_usize,
            unasked: tracked_usize.min(longest),
            longest,
            fuel,
        }
    }

    /// Returns a `Text` back to the running coroutine's future storage so GC sweep accounts and frees it cleanly.
    pub(super) fn put_thread_text(
        &mut self,
        mut text: Text,
        before: u32,
    ) -> (Vec<u8>, ByteFuel, u32) {
        self.count_text(&mut text);
        let cap = text.counted;
        let tracked = u32::try_from(cap).unwrap_or(u32::MAX);
        self.pass(-(cap as isize));
        self.count_aside(tracked as isize);
        let thread = self.x.current as usize;
        self.x.threads[thread].code += tracked;
        // Only what the text grew by brings the next collection nearer, matching paid copy growth.
        let grown = isize::try_from(tracked.saturating_sub(before)).unwrap_or(isize::MAX);
        self.hasten(grown);
        (text.bytes, text.fuel, tracked)
    }

    /// Releases accounting for a coroutine-owned output buffer on error or completion.
    pub(super) fn drop_thread_text(&mut self, tracked: u32) {
        if tracked > 0 {
            let thread = self.x.current as usize;
            self.x.threads[thread].code -= tracked;
            self.count_aside(-(tracked as isize));
        }
    }

    #[inline(never)]
    fn keep_other_text(&mut self, mut text: Text) {
        self.count_text(&mut text);
        let counted = text.counted as isize;
        if text.counted > KEPT {
            self.pass(-counted);
            return;
        }
        self.x.account.passing -= counted;
        let other = std::mem::replace(&mut self.x.scratch, text.bytes);
        self.count_aside(-(other.capacity() as isize));
    }

    /// Counts what a text's storage grew by.
    fn count_text(&mut self, text: &mut Text) {
        let grown = text.bytes.capacity() as isize - text.counted as isize;
        text.counted = text.bytes.capacity();
        self.pass(grown);
    }

    /// The text of an object, taken out of it for as long as it grows: `bytes` counted among the object's until now.
    pub(super) fn take_text(&mut self, bytes: Vec<u8>) -> Text {
        let text = Text::of(bytes, self.longest());
        self.debt -= text.counted as isize;
        self.pass(text.counted as isize);
        text
    }

    /// And given back to it.
    pub(super) fn give_text(&mut self, mut text: Text) -> Vec<u8> {
        self.count_text(&mut text);
        self.pass(-(text.counted as isize));
        self.debt += text.counted as isize;
        text.bytes
    }

    /// Makes sure that a text may be so many bytes longer, and has room for them. What repeats a text there is, as often
    /// as it is told, asks each time: that gets far larger than all that is in memory, which nothing else would stop.
    #[inline(always)]
    pub(super) fn make_room(&mut self, text: &mut Text, more: usize) -> R<()> {
        self.burn(0)?;
        if text.bytes.len().saturating_add(more) <= text.unasked {
            return Ok(());
        }
        self.widen(text, more)
    }

    /// Gives a text as much storage again as it has, or less where memory is short.
    #[cold]
    #[inline(never)]
    fn widen(&mut self, text: &mut Text, more: usize) -> R<()> {
        self.count_text(text);
        let (length, longest) = (text.bytes.len().saturating_add(more), text.longest);
        if length > longest {
            return Err(self.error("string length overflow"));
        }
        let before = text.counted;
        let wanted = if length <= before {
            before
        } else {
            let most = before.saturating_add(self.memory_left()).min(longest);
            before.saturating_mul(2).max(LEAST).min(most).max(length)
        };
        if self.is_long(wanted) {
            self.admit(wanted - before)?;
        }
        text.bytes.reserve_exact(wanted - text.bytes.len());
        self.count_text(text);
        text.unasked = text.counted.min(longest);
        Ok(())
    }

    /// Charges incremental byte-copy fuel on `text` for `added` bytes (checking length overflow first, matching `VmBuf`).
    #[inline(always)]
    pub(super) fn charge_text(&mut self, text: &mut Text, added: usize) -> R<()> {
        let Some(total) = text.bytes.len().checked_add(added) else {
            return Err(self.error("string length overflow"));
        };
        if total > text.longest {
            return Err(self.error("string length overflow"));
        }
        let cost = text.fuel.add(added);
        if cost > 0 {
            self.pay(cost)?;
        }
        Ok(())
    }

    /// Appends some bytes (charging incremental byte-copy fuel).
    #[inline(always)]
    pub fn add(&mut self, text: &mut Text, bytes: &[u8]) -> R<()> {
        self.charge_text(text, bytes.len())?;
        self.make_room(text, bytes.len())?;
        text.bytes.extend_from_slice(bytes);
        Ok(())
    }

    /// Appends some bytes without charging byte fuel (for internal scratch copies or pre-charged writes).
    #[inline(always)]
    pub(super) fn add_raw_unpaid(&mut self, text: &mut Text, bytes: &[u8]) -> R<()> {
        self.make_room(text, bytes.len())?;
        text.bytes.extend_from_slice(bytes);
        Ok(())
    }

    /// Appends a single byte (charging incremental byte-copy fuel).
    #[inline(always)]
    pub(super) fn add_byte(&mut self, text: &mut Text, byte: u8) -> R<()> {
        self.charge_text(text, 1)?;
        self.make_room(text, 1)?;
        text.bytes.push(byte);
        Ok(())
    }

    /// Appends a part of a string (charging incremental byte-copy fuel).
    #[inline(always)]
    pub(super) fn add_part(
        &mut self,
        text: &mut Text,
        s: Value,
        start: usize,
        end: usize,
    ) -> R<()> {
        self.charge_text(text, end - start)?;
        self.add_unpaid(text, s, start, end)
    }

    /// The same where the fuel for it was spent (or internal scratch copy).
    #[inline(always)]
    pub(super) fn add_unpaid(
        &mut self,
        text: &mut Text,
        s: Value,
        start: usize,
        end: usize,
    ) -> R<()> {
        self.make_room(text, end - start)?;
        text.bytes
            .extend_from_slice(&self.bytes(s, &mut [0; 8])[start..end]);
        Ok(())
    }

    /// Appends the text of a number (charging decimal-format exponent fuel and byte-copy fuel).
    pub(super) fn add_number(&mut self, text: &mut Text, n: f64) -> R<()> {
        match number::format_int_bytes(n, &mut [0; 24]) {
            Some(digits) => self.add(text, digits),
            None => {
                let fmt_cost = number::default_format_fuel(n);
                if fmt_cost > 0 {
                    self.pay(fmt_cost)?;
                }
                self.add(text, number::format(n).as_bytes())
            }
        }
    }

    /// Appends a string, or a number's text; false for any other value.
    #[inline(always)]
    pub(super) fn add_value(&mut self, text: &mut Text, value: Value) -> R<bool> {
        if value.is_str() {
            self.add_part(text, value, 0, self.str_len(value))?;
        } else if value.is_num() {
            self.add_number(text, value.f())?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}
