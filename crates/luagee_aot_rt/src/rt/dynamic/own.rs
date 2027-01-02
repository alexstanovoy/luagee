//! The program's own functions as units.
//!
//! Compiled code goes by what the analysis found of the program. Where a stranger made that untrue, or calls a function
//! with what its code was not made for, the evaluator runs the function instead, and takes over calls under way where
//! they are. The compiler writes each function down for that, in the characters of the facts; it is read when it is first
//! needed.

#[cfg(any(feature = "open", test))]
use super::super::Op as Arithmetic;
#[cfg(any(feature = "open", test))]
use super::super::codec::Reader;
use super::super::codec::Writer;
#[cfg(feature = "open")]
use super::super::error::R;
use super::super::error::Site;
#[cfg(any(feature = "open", test))]
use super::super::num;
use super::super::share::Shared;
#[cfg(feature = "open")]
use super::super::value::NIL;
use super::super::value::Value;
#[cfg(feature = "open")]
use super::super::{SLOTS, Vm};
use super::PLACE;
#[cfg(feature = "open")]
use super::unit::Function;
use super::unit::{Capture, FUNCTION, Form, MADE, Made, Op, Other, Part, UNIT, Unit, Want, Whose};

/// A function as the compiler hands it over.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Code {
    pub params: u32,
    pub vararg: bool,
    /// Each with its place, whose texts are counted from the first one such places go by.
    pub ops: Vec<(Op, Site)>,
    pub constants: Vec<Value>,
    pub made: Vec<Made>,
    pub forms: Vec<Form>,
}

impl Code {
    /// The exact decoded [`Unit::size`] of this function, identical on every platform.
    pub fn unit_size(&self) -> usize {
        let made: usize = self
            .made
            .iter()
            .map(|made| {
                MADE.saturating_add(made.held.len().saturating_mul(size_of::<Capture>()))
                    .saturating_add(made.others.len().saturating_mul(size_of::<Other>()))
            })
            .sum();
        let forms: usize = self
            .forms
            .iter()
            .map(|form| MADE.saturating_add(form.parts.len().saturating_mul(size_of::<Part>())))
            .sum();
        UNIT.saturating_add(FUNCTION)
            .saturating_add(self.constants.len().saturating_mul(size_of::<Value>()))
            .saturating_add(self.ops.len().saturating_mul(
                size_of::<Op>() + size_of::<Site>() + size_of::<std::sync::atomic::AtomicU32>(),
            ))
            .saturating_add(made)
            .saturating_add(forms)
    }
}

/// One decoded own-function unit: `here` is lent to an active call without touching the refcount,
/// while `again` backs recursive calls into the same function.
#[cfg_attr(not(feature = "open"), allow(dead_code))]
struct OwnEntry {
    here: Option<Shared<Unit>>,
    again: Shared<Unit>,
}

/// What an [`OwnEntry`] takes on the heap, the same on every platform.
#[cfg(feature = "open")]
const OWN_ENTRY: usize = 2 * PLACE;

#[cfg(all(target_pointer_width = "64", feature = "open"))]
const _: () = {
    assert!(size_of::<OwnEntry>() == OWN_ENTRY);
    assert!(size_of::<Option<Box<OwnEntry>>>() == PLACE);
};

/// The program's own units, as far as they were needed.
#[derive(Default)]
pub(super) struct Own {
    /// Where each function begins.
    starts: Vec<u32>,
    units: Vec<Option<Box<OwnEntry>>>,
    /// The bytes those take that were needed.
    read: usize,
}

impl Own {
    pub fn size(&self) -> usize {
        self.starts.capacity() * size_of::<u32>() + self.units.capacity() * PLACE + self.read
    }
}

#[cfg(feature = "open")]
impl Vm {
    /// The unit of one of the program's functions, lent from its entry when not already in use.
    #[inline(always)]
    pub(super) fn own_unit(&mut self, f: u32) -> R<Shared<Unit>> {
        if let Some(Some(entry)) = self.x.loads.own.units.get_mut(f as usize) {
            return Ok(entry
                .here
                .take()
                .unwrap_or_else(|| Shared::clone(&entry.again)));
        }
        self.read_own(f as usize)
    }

    /// Returns a lent own-function unit handle to its entry when available.
    #[inline(always)]
    pub(super) fn keep_own_unit(&mut self, f: u32, unit: Shared<Unit>) {
        if let Some(Some(entry)) = self.x.loads.own.units.get_mut(f as usize)
            && entry.here.is_none()
        {
            debug_assert!(
                Shared::ptr_eq(&entry.again, &unit),
                "lent own unit handle still matches its prototype entry"
            );
            entry.here = Some(unit);
        }
    }

    #[cold]
    fn read_own(&mut self, f: usize) -> R<Shared<Unit>> {
        let program = self.x.program;
        let Some(watched) = self.watched() else {
            unreachable!("only a program that loads code has its functions evaluated");
        };
        if self.x.loads.own.starts.is_empty() {
            let count = program.protos.len();
            self.admit(count * (size_of::<u32>() + PLACE))?;
            let own = Own {
                starts: starts(watched.code),
                units: (0..count).map(|_| None).collect(),
                read: 0,
            };
            self.count_aside(own.size() as isize);
            self.x.loads.own = own;
        }
        let starts = &self.x.loads.own.starts;
        let end = starts
            .get(f + 1)
            .map_or(watched.code.len(), |end| *end as usize);
        let code = &watched.code[starts[f] as usize..end];
        let size = encoded_size(code);
        self.admit(size.saturating_add(OWN_ENTRY))?;
        let proto = &program.protos[f];
        let unit = unit(read(code), watched.texts, (proto.line, proto.end_line));
        debug_assert_eq!(unit.size(), size, "the compiler counted all of it");
        let total = unit.size() + OWN_ENTRY;
        self.x.loads.own.read += total;
        self.count_aside(total as isize);
        let unit = Shared::new(unit);
        // Hand `unit` straight to this call (`here: None`); it returns into `here` when the call ends.
        self.x.loads.own.units[f] = Some(Box::new(OwnEntry {
            here: None,
            again: Shared::clone(&unit),
        }));
        Ok(unit)
    }
}

#[cfg(feature = "open")]
impl Vm {
    /// One of the program's tables, made of the values from a place of the stack on as its compiled code makes it. The
    /// class it is of may be another where the program has one such table already.
    pub(super) fn make_form(
        &mut self,
        form: &Form,
        (class, index): (u32, Option<u32>),
        first: usize,
    ) -> R<Value> {
        // Where the items are, and the keys with their values, each with the number of items before it.
        let (mut items, mut keyed, mut at) = (Vec::new(), Vec::new(), first);
        for part in &form.parts {
            match part {
                Part::Item => items.push(at),
                Part::Keyed => {
                    keyed.push((at, items.len()));
                    at += 1;
                }
            }
            at += 1;
        }
        let fixed_items = items.len();
        if form.open {
            // Where the list is as long as expected, its values are items like any other.
            let expected = (form.whole as usize).saturating_sub(items.len());
            let end = self.top.min(at + expected);
            items.extend(at..end);
            at = at.max(end);
        }
        let t = self.start_form(form, (class, index), &items);
        let before_numbered = keyed
            .iter()
            .find(|(at, _)| self.stack[*at].is_num())
            .map_or(items.len(), |(_, before)| *before);
        for (i, at) in items[..before_numbered].iter().enumerate() {
            self.put_item(t, i + 1, self.stack[*at])?;
        }
        let mut numbered = false;
        for (i, (at, before)) in keyed.iter().enumerate() {
            let (key, value) = (self.stack[*at], self.stack[at + 1]);
            self.set_any(t, key, value)?;
            // An item written after a numbered key is stored after it, too.
            numbered |= key.is_num();
            let end = keyed.get(i + 1).map_or(items.len(), |(_, before)| *before);
            for i in (*before..end).filter(|_| numbered) {
                self.put_item(t, i + 1, self.stack[items[i]])?;
            }
        }
        if form.open {
            let more = self.top - at;
            for i in 0..more {
                self.stray(t, Value::int(1), self.stack[at + i])?;
            }
            let last_keyed_before = keyed.last().map_or(0, |(_, before)| *before);
            let pending = (fixed_items - last_keyed_before) % 50 + (items.len() - fixed_items);
            self.extend(t, items.len(), pending, at, more)?;
        }
        Ok(t)
    }

    fn put_item(&mut self, t: Value, i: usize, value: Value) -> R<()> {
        self.stray(t, Value::int(1), value)?;
        self.put_int(t, i as i64, value)
    }

    /// The table with all the room it gets, and nothing in it. Counted is what compiled code counts.
    fn start_form(
        &mut self,
        form: &Form,
        (class, index): (u32, Option<u32>),
        items: &[usize],
    ) -> Value {
        let slots = match self.x.program.layouts.get(class as usize) {
            Some(names) => names.len(),
            None => 0,
        };
        let (more, keys) = (slots.saturating_sub(SLOTS), form.keys as usize);
        let whole = (form.whole as usize).min(items.len());
        let t = match index {
            Some(index) if form.data => {
                self.init_table(index as usize, class, more, &[], keys);
                Value::table(index)
            }
            Some(index) => {
                let items: Vec<Value> = items[..whole].iter().map(|at| self.stack[*at]).collect();
                self.init_table(index as usize, class, more, &items, keys);
                self.tables[index as usize].arr.clear();
                Value::table(index)
            }
            None if more == 0 && keys == 0 => self.new_table(class),
            None => self.make_table(class, more, &[], keys),
        };
        if whole > 0 && (index.is_none() || form.data) {
            self.allocated((whole * size_of::<Value>()) as isize);
            let items = &mut self.tables[t.at()].arr;
            if items.capacity() < whole {
                *items = Vec::with_capacity(whole);
            }
        }
        t
    }
}

#[cfg(feature = "open")]
fn unit(code: Code, texts: u32, (line, end_line): (u32, u32)) -> Unit {
    let site = |(_, site): &(Op, Site)| Site {
        chunk: texts + site.chunk,
        names: (texts + site.names.0, site.names.1),
        ..*site
    };
    let function = Function {
        hints: std::iter::repeat_with(Default::default)
            .take(code.ops.len())
            .collect(),
        sites: code.ops.iter().map(site).collect(),
        ops: code.ops.iter().map(|(op, _)| *op).collect(),
        params: code.params,
        vararg: code.vararg,
        frame_blind: false,
        captures: Box::default(),
        line,
        end_line,
    };
    Unit {
        slot: 0,
        source: NIL,
        texts: Box::default(),
        constants: code.constants.into(),
        functions: Box::new([function]),
        made: code.made.into(),
        forms: code.forms.into(),
    }
}

// --- all functions ------------------------------------------------------------------------------------------

/// Writes all functions of a program: how long each is, and they themselves.
pub fn write_all(functions: &[Code]) -> Vec<u8> {
    let written: Vec<Vec<u8>> = functions.iter().map(write).collect();
    let mut out = Writer::default();
    out.number(written.len());
    written.iter().for_each(|code| out.number(code.len()));
    written.iter().for_each(|code| out.raw(code));
    out.done()
}

#[cfg(any(feature = "open", test))]
fn starts(code: &'static [u8]) -> Vec<u32> {
    let mut from = Reader::new(code);
    let lengths: Vec<usize> = (0..from.number()).map(|_| from.number()).collect();
    let mut at = code.len() - from.left();
    let begins = lengths.iter().map(|length| {
        at += length;
        (at - length) as u32
    });
    begins.collect()
}

// --- a function ---------------------------------------------------------------------------------------------

fn write(code: &Code) -> Vec<u8> {
    let mut out = Writer::default();
    out.number(code.unit_size());
    out.number(code.params as usize * 2 + usize::from(code.vararg));
    out.number(code.constants.len());
    code.constants
        .iter()
        .for_each(|value| write_value(&mut out, *value));
    out.number(code.made.len());
    code.made.iter().for_each(|made| write_made(&mut out, made));
    out.number(code.forms.len());
    code.forms
        .iter()
        .for_each(|form| write_form(&mut out, form));
    let chunk = code
        .ops
        .iter()
        .find(|(op, _)| fails(*op))
        .map_or(0, |(_, site)| site.chunk);
    out.number(chunk as usize);
    out.number(code.ops.len());
    let mut last = Site::default();
    for (op, site) in &code.ops {
        write_op(&mut out, *op);
        if fails(*op) {
            write_site(&mut out, site, &mut last);
        }
    }
    out.done()
}

/// The exact decoded [`Unit::size`] stored at the start of an encoded own function.
#[cfg(any(feature = "open", test))]
fn encoded_size(code: &'static [u8]) -> usize {
    Reader::new(code).number()
}

#[cfg(any(feature = "open", test))]
fn read(code: &'static [u8]) -> Code {
    let from = &mut Reader::new(code);
    let _size = from.number();
    let params = from.number() as u32;
    let constants_len = from.number().min(from.left());
    let mut constants = Vec::with_capacity(constants_len);
    for _ in 0..constants_len {
        constants.push(read_value(from));
    }
    let made_len = from.number().min(from.left());
    let mut made = Vec::with_capacity(made_len);
    for _ in 0..made_len {
        made.push(read_made(from));
    }
    let forms_len = from.number().min(from.left());
    let mut forms = Vec::with_capacity(forms_len);
    for _ in 0..forms_len {
        forms.push(read_form(from));
    }
    let mut last = Site {
        chunk: from.number() as u32,
        ..Site::default()
    };
    let ops_len = from.number().min(from.left());
    let mut ops = Vec::with_capacity(ops_len);
    for _ in 0..ops_len {
        let op = read_op(from);
        let site = if fails(op) {
            read_site(from, &mut last)
        } else {
            Site::default()
        };
        ops.push((op, site));
    }
    Code {
        params: params / 2,
        vararg: params % 2 == 1,
        ops,
        constants,
        made,
        forms,
    }
}

/// Most places are on the line of the last one or the next, and have at most one name: they take a character or two.
fn write_site(out: &mut Writer, site: &Site, last: &mut Site) {
    let (first, count) = site.names;
    out.wide(away(site.line, last.line) * 3 + u64::from(count.min(2)));
    if count > 0 {
        out.wide(away(first, last.names.0));
        last.names.0 = first;
    }
    if count >= 2 {
        out.number(count as usize - 2);
    }
    last.line = site.line;
}

#[cfg(any(feature = "open", test))]
fn read_site(from: &mut Reader, last: &mut Site) -> Site {
    let (away, mut count) = {
        let both = from.wide();
        (both / 3, (both % 3) as u32)
    };
    last.line = near(last.line, away);
    if count > 0 {
        last.names.0 = near(last.names.0, from.wide());
    }
    if count == 2 {
        count += from.number() as u32;
    }
    Site {
        names: if count > 0 {
            (last.names.0, count)
        } else {
            (0, 0)
        },
        ..*last
    }
}

/// How far a number is from the last one of its kind, and to which side.
fn away(n: u32, last: u32) -> u64 {
    let away = i64::from(n) - i64::from(last);
    away.unsigned_abs() << 1 | u64::from(away < 0)
}

#[cfg(any(feature = "open", test))]
fn near(last: u32, away: u64) -> u32 {
    let distance = (away >> 1) as u32;
    match away % 2 {
        0 => last.wrapping_add(distance),
        _ => last.wrapping_sub(distance),
    }
}

/// Integers of moderate size are short, and so are the numbers of constants and objects.
fn write_value(out: &mut Writer, value: Value) {
    let n = value.is_num().then(|| value.f());
    let n = n.filter(|n| n.abs() < 1e12 && n.trunc() == *n && (*n != 0.0 || n.is_sign_positive()));
    match n {
        Some(n) => out.wide((n.abs() as u64) << 2 | u64::from(n < 0.0) << 1 | 1),
        None => {
            out.number(0);
            out.wide(value.0.rotate_left(16));
        }
    }
}

#[cfg(any(feature = "open", test))]
fn read_value(from: &mut Reader) -> Value {
    match from.wide() {
        0 => Value(from.wide().rotate_right(16)),
        n if n & 2 != 0 => Value::num(num::neg((n >> 2) as f64)),
        n => Value::num((n >> 2) as f64),
    }
}

fn write_option(out: &mut Writer, n: Option<u32>) {
    out.number(n.map_or(0, |n| n as usize + 1));
}

#[cfg(any(feature = "open", test))]
fn read_option(from: &mut Reader) -> Option<u32> {
    from.number().checked_sub(1).map(|n| n as u32)
}

fn write_capture(out: &mut Writer, capture: Capture) {
    out.number(match capture {
        Capture::Me => 0,
        Capture::Local(place) => 1 + 2 * place as usize,
        Capture::Captured(i) => 2 + 2 * i as usize,
    });
}

#[cfg(any(feature = "open", test))]
fn read_capture(from: &mut Reader) -> Capture {
    match from.number() as u32 {
        0 => Capture::Me,
        n if n % 2 == 1 => Capture::Local(n / 2),
        n => Capture::Captured(n / 2 - 1),
    }
}

fn write_made(out: &mut Writer, made: &Made) {
    out.number(made.function as usize);
    write_option(out, made.index);
    out.number(made.held.len());
    made.held
        .iter()
        .for_each(|capture| write_capture(out, *capture));
    out.number(made.others.len());
    for other in &made.others {
        let (Other::Static(capture) | Other::Known(capture, _)) = other;
        out.number(usize::from(matches!(other, Other::Known(..))));
        write_capture(out, *capture);
        if let Other::Known(_, value) = other {
            write_value(out, *value);
        }
    }
}

#[cfg(any(feature = "open", test))]
fn read_made(from: &mut Reader) -> Made {
    let function = from.number() as u32;
    let index = read_option(from);
    let held_len = from.number().min(from.left());
    let held = (0..held_len).map(|_| read_capture(from)).collect();
    let others_len = from.number().min(from.left());
    let others = (0..others_len)
        .map(|_| match from.number() {
            0 => Other::Static(read_capture(from)),
            _ => Other::Known(read_capture(from), read_value(from)),
        })
        .collect();
    Made {
        function,
        index,
        held,
        others,
    }
}

fn write_form(out: &mut Writer, form: &Form) {
    out.number(form.number as usize);
    write_option(out, form.index);
    out.number(form.whole as usize);
    out.number(form.keys as usize);
    out.number(usize::from(form.data) * 2 + usize::from(form.open));
    out.number(form.parts.len());
    let mut parts = form.parts.iter().peekable();
    while let Some(part) = parts.next() {
        let mut more = 0;
        while parts.next_if_eq(&part).is_some() {
            more += 1;
        }
        out.number(more * 2 + usize::from(*part == Part::Keyed));
    }
}

#[cfg(any(feature = "open", test))]
fn read_form(from: &mut Reader) -> Form {
    let (number, index) = (from.number() as u32, read_option(from));
    let (whole, keys, flags) = (from.number() as u32, from.number() as u32, from.number());
    let count = from.number();
    let mut parts = Vec::with_capacity(count.min(from.left()));
    while parts.len() < count {
        let run = from.number();
        let part = if run % 2 == 1 {
            Part::Keyed
        } else {
            Part::Item
        };
        parts.extend(std::iter::repeat_n(part, run / 2 + 1));
    }
    Form {
        parts: parts.into(),
        number,
        index,
        whole,
        keys,
        open: flags & 1 != 0,
        data: flags & 2 != 0,
    }
}

// --- instructions -------------------------------------------------------------------------------------------

/// Whether an instruction can fail, call something or store something: then it has a place in the program.
fn fails(op: Op) -> bool {
    matches!(
        op,
        Op::Global(_)
            | Op::SetGlobal(_)
            | Op::Index
            | Op::Store(..)
            | Op::Method(_)
            | Op::Arithmetic(_)
            | Op::Negate
            | Op::Length
            | Op::Equal
            | Op::Less { .. }
            | Op::Concat(_)
            | Op::Call(..)
            | Op::Tail(_)
            | Op::Count(..)
            | Op::Step(..)
            | Op::Key
            | Op::Module(..)
            // These store something that may not be what compiled code expects, which is told with its place.
            | Op::Check(..)
            | Op::Object(..)
            | Op::Field(_)
    )
}

#[cfg(any(feature = "open", test))]
const ARITHMETIC: [Arithmetic; 6] = [
    Arithmetic::Add,
    Arithmetic::Sub,
    Arithmetic::Mul,
    Arithmetic::Div,
    Arithmetic::Mod,
    Arithmetic::Pow,
];

fn write_want(out: &mut Writer, want: Want) {
    out.number(match want {
        Want::All => 0,
        Want::Exactly(count) => 1 + count as usize,
    });
}

#[cfg(any(feature = "open", test))]
fn read_want(from: &mut Reader) -> Want {
    match from.number() as u32 {
        0 => Want::All,
        count => Want::Exactly(count - 1),
    }
}

/// The number of an instruction, and those of what it takes, but for values, lists and variables' places.
fn numbered(op: Op) -> (usize, Vec<u32>) {
    match op {
        // The most frequent ones take one character.
        Op::Local(place) => (0, vec![place]),
        Op::SetLocal(place) => (1, vec![place]),
        Op::Text(number) => (2, vec![number]),
        Op::Global(name) => (3, vec![name]),
        Op::Index => (4, vec![]),
        Op::Store(target, value) => (5, vec![target, value]),
        Op::Method(name) => (6, vec![name]),
        Op::Arithmetic(op) => (7 + op as usize, vec![]),
        Op::Call(place, _) => (13, vec![place]),
        Op::Unless(to) => (14, vec![to]),
        Op::Jump(to) => (15, vec![to]),
        Op::Cut(place) => (16, vec![place]),
        Op::Return(place) => (17, vec![place]),
        Op::Burn(units) => (18, vec![units]),
        Op::Static(k, _) => (19, vec![k]),
        Op::Captured(i) => (20, vec![i]),
        Op::Equal => (21, vec![]),
        Op::Not => (22, vec![]),
        Op::Less { or_equal, swapped } => (
            23 + usize::from(or_equal) * 2 + usize::from(swapped),
            vec![],
        ),
        Op::Decide(by, to) => (27 + usize::from(by), vec![to]),
        Op::Concat(count) => (29, vec![count]),
        Op::Fixed(_, i) => (30, vec![i]),
        Op::Object(place, number) => (31, vec![place, number]),
        Op::Constant(_) => (32, vec![]),
        Op::SetCaptured(i) => (33, vec![i]),
        Op::SetGlobal(name) => (34, vec![name]),
        Op::Rest(_) => (35, vec![]),
        Op::Negate => (36, vec![]),
        Op::Length => (37, vec![]),
        Op::Adjust(place, count) => (38, vec![place, count]),
        Op::Table(items, keys) => (39, vec![items, keys]),
        Op::Items(place, first, open) => (40, vec![place, first, u32::from(open)]),
        Op::Field(place) => (41, vec![place]),
        Op::Closure(number) => (42, vec![number]),
        Op::Tail(place) => (43, vec![place]),
        Op::Count(place, to) => (44, vec![place, to]),
        Op::Again(place, to) => (45, vec![place, to]),
        Op::Step(place, count) => (46, vec![place, count]),
        Op::Leave(place, to) => (47, vec![place, to]),
        Op::Poll => (48, vec![]),
        Op::SetStatic(k, _) => (49, vec![k]),
        Op::Me => (50, vec![]),
        Op::Share(place) => (51, vec![place]),
        Op::Function(number) => (52, vec![number]),
        Op::Tell(number, function) => (53, vec![number, function]),
        Op::Once(function) => (54, vec![function]),
        Op::Key => (55, vec![]),
        Op::Check(var, Whose::Own) => (56, vec![var]),
        Op::Expect(_) => (57, vec![]),
        Op::Check(var, Whose::Captured) => (58, vec![var]),
        Op::Sound(to) => (59, vec![to]),
        Op::Module(name, function) => (60, vec![name, function]),
    }
}

fn write_op(out: &mut Writer, op: Op) {
    let (number, takes) = numbered(op);
    out.number(number);
    takes.iter().for_each(|n| out.number(*n as usize));
    match op {
        Op::Constant(value) | Op::Fixed(value, _) | Op::Expect(value) => write_value(out, value),
        Op::Call(_, want) | Op::Rest(want) => write_want(out, want),
        Op::Static(_, place) | Op::SetStatic(_, place) => write_capture(out, place),
        _ => {}
    }
}

#[cfg(any(feature = "open", test))]
fn read_op(from: &mut Reader) -> Op {
    let number = from.number();
    let mut n = || from.number() as u32;
    match number {
        0 => Op::Local(n()),
        1 => Op::SetLocal(n()),
        2 => Op::Text(n()),
        3 => Op::Global(n()),
        4 => Op::Index,
        5 => Op::Store(n(), n()),
        6 => Op::Method(n()),
        7..=12 => Op::Arithmetic(ARITHMETIC[number - 7]),
        13 => Op::Call(n(), read_want(from)),
        14 => Op::Unless(n()),
        15 => Op::Jump(n()),
        16 => Op::Cut(n()),
        17 => Op::Return(n()),
        18 => Op::Burn(n()),
        19 => Op::Static(n(), read_capture(from)),
        20 => Op::Captured(n()),
        21 => Op::Equal,
        22 => Op::Not,
        23..=26 => Op::Less {
            or_equal: number >= 25,
            swapped: number.is_multiple_of(2),
        },
        27 | 28 => Op::Decide(number == 28, n()),
        29 => Op::Concat(n()),
        30 => {
            let i = n();
            Op::Fixed(read_value(from), i)
        }
        31 => Op::Object(n(), n()),
        32 => Op::Constant(read_value(from)),
        33 => Op::SetCaptured(n()),
        34 => Op::SetGlobal(n()),
        35 => Op::Rest(read_want(from)),
        36 => Op::Negate,
        37 => Op::Length,
        38 => Op::Adjust(n(), n()),
        39 => Op::Table(n(), n()),
        40 => Op::Items(n(), n(), n() != 0),
        41 => Op::Field(n()),
        42 => Op::Closure(n()),
        43 => Op::Tail(n()),
        44 => Op::Count(n(), n()),
        45 => Op::Again(n(), n()),
        46 => Op::Step(n(), n()),
        47 => Op::Leave(n(), n()),
        48 => Op::Poll,
        49 => Op::SetStatic(n(), read_capture(from)),
        50 => Op::Me,
        51 => Op::Share(n()),
        52 => Op::Function(n()),
        53 => Op::Tell(n(), n()),
        54 => Op::Once(n()),
        55 => Op::Key,
        56 => Op::Check(n(), Whose::Own),
        57 => Op::Expect(read_value(from)),
        58 => Op::Check(n(), Whose::Captured),
        59 => Op::Sound(n()),
        60 => Op::Module(n(), n()),
        _ => unreachable!("the compiler wrote it for this very runtime"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::value::{FALSE, NIL, TRUE};
    use super::*;

    /// One of every kind of instruction.
    fn all() -> Vec<Op> {
        let less = |or_equal, swapped| Op::Less { or_equal, swapped };
        let mut ops = vec![
            Op::Constant(NIL),
            Op::Constant(TRUE),
            Op::Constant(FALSE),
            Op::Text(3),
            Op::Local(70),
            Op::SetLocal(1),
            Op::Captured(2),
            Op::SetCaptured(4),
            Op::Global(5),
            Op::SetGlobal(6),
            Op::Rest(Want::All),
            Op::Rest(Want::Exactly(2)),
            Op::Index,
            Op::Store(7, 9),
            Op::Method(8),
            Op::Negate,
            Op::Length,
            Op::Not,
            Op::Equal,
            less(false, false),
            less(false, true),
            less(true, false),
            less(true, true),
            Op::Concat(3),
            Op::Jump(1000),
            Op::Unless(12),
            Op::Decide(true, 13),
            Op::Decide(false, 14),
            Op::Cut(5),
            Op::Adjust(6, 7),
            Op::Table(1, 2),
            Op::Items(3, 4, true),
            Op::Field(5),
            Op::Closure(6),
            Op::Call(7, Want::Exactly(0)),
            Op::Call(7, Want::All),
            Op::Tail(8),
            Op::Return(9),
            Op::Count(1, 20),
            Op::Again(1, 21),
            Op::Step(2, 3),
            Op::Leave(2, 22),
            Op::Burn(17),
            Op::Poll,
            Op::Static(3, Capture::Local(4)),
            Op::Static(3, Capture::Captured(0)),
            Op::SetStatic(5, Capture::Local(0)),
            Op::Fixed(Value::int(-3), 6),
            Op::Me,
            Op::Share(2),
            Op::Check(40, Whose::Own),
            Op::Expect(TRUE),
            Op::Check(42, Whose::Captured),
            Op::Sound(43),
            Op::Module(44, 45),
            Op::Function(3),
            Op::Object(4, 5),
            Op::Tell(1 << 31, 12),
            Op::Once(9),
            Op::Key,
        ];
        ops.extend(ARITHMETIC.map(Op::Arithmetic));
        let numbers = [0.0, 1.0, -1.0, 0.5, 1e300, f64::INFINITY, 1e12, -1e11];
        ops.extend(numbers.map(|n| Op::Constant(Value::num(n))));
        ops.push(Op::Constant(Value(0x8000_0000_0000_0000)));
        ops
    }

    #[test]
    fn a_function_is_read_as_it_was_written() {
        let names = [(0, 0), (5, 1), (3, 2), (1_000_000, 7)];
        let site = |i: usize| Site {
            chunk: 4,
            line: [7, 7, 9, 1, 80_000][i % 5],
            names: names[i % 4],
        };
        let ops = all().into_iter().enumerate();
        let ops = ops.map(|(i, op)| (op, if fails(op) { site(i) } else { Site::default() }));
        let code = Code {
            params: 3,
            vararg: true,
            ops: ops.collect(),
            constants: vec![
                Value::short(b"abc"),
                Value::heap_str(40, false),
                Value::func(5),
            ],
            made: vec![Made {
                function: 7,
                index: Some(0),
                held: Box::new([Capture::Local(2), Capture::Captured(3), Capture::Me]),
                others: Box::new([
                    Other::Static(Capture::Local(0)),
                    Other::Known(Capture::Captured(1), TRUE),
                ]),
            }],
            forms: vec![Form {
                number: 9 | 1 << 31,
                index: None,
                whole: 2,
                keys: 1,
                data: true,
                parts: Box::new([Part::Item, Part::Keyed, Part::Keyed, Part::Item]),
                open: true,
            }],
        };
        let empty = Code::default();
        let written = write_all(&[empty.clone(), code.clone()]);
        assert!(written.iter().all(u8::is_ascii_graphic));
        let written: &'static [u8] = written.leak();
        let starts = starts(written);
        let slice0 = &written[starts[0] as usize..starts[1] as usize];
        let slice1 = &written[starts[1] as usize..];
        assert_eq!(encoded_size(slice0), empty.unit_size());
        assert_eq!(encoded_size(slice1), code.unit_size());
        let decoded0 = read(slice0);
        let decoded1 = read(slice1);
        assert_eq!(decoded0, empty);
        assert_eq!(decoded1, code);
        #[cfg(feature = "open")]
        {
            assert_eq!(unit(decoded0, 0, (1, 1)).size(), encoded_size(slice0));
            assert_eq!(unit(decoded1, 0, (1, 10)).size(), encoded_size(slice1));
        }
    }

    #[test]
    fn encoded_unit_size_matches_actual_unit_size_for_large_constant_data() {
        const N: usize = 4_000;
        let ops: Vec<(Op, Site)> = (0..N)
            .map(|i| (Op::Constant(Value::num(i as f64 + 0.125)), Site::default()))
            .collect();
        let code = Code {
            params: 0,
            vararg: false,
            ops,
            constants: (0..N).map(|i| Value::num(i as f64 + 0.25)).collect(),
            made: Vec::new(),
            forms: vec![Form {
                number: 1,
                index: None,
                whole: N as u32,
                keys: 0,
                data: true,
                parts: vec![Part::Item; N].into(),
                open: false,
            }],
        };
        let written: &'static [u8] = write_all(std::slice::from_ref(&code)).leak();
        let starts = starts(written);
        let slice = &written[starts[0] as usize..];
        let exact = encoded_size(slice);
        assert_eq!(exact, code.unit_size());
        assert!(
            exact * 10 < 256 + slice.len() * 64,
            "exact decoded size ({exact}) should avoid huge over-admission from encoded length ({})",
            slice.len()
        );
        #[cfg(feature = "open")]
        assert_eq!(unit(read(slice), 0, (1, 100)).size(), exact);
    }
}
