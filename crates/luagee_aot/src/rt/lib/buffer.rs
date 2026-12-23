//! LuaJIT's `string.buffer`: growing strings, and its binary form of Lua values.

use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::fuel::BYTES;
use super::super::num::{self, NAN};
use super::super::value::{FALSE, NIL, TRUE, Value};
use super::super::{Tm, UserData, Vm};
use super::base::MAX_RESULTS;
use super::{BUFFER, BUFFER_META};

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("new", new),
    ("encode", encode),
    ("decode", decode),
    ("free", reset),
    ("reset", reset),
    ("skip", skip),
    ("set", set),
    ("put", put),
    ("putf", putf),
    ("get", get),
    ("tostring", tostring),
    ("encode ", encode_into),
    ("decode ", decode_from),
    ("__len", len),
    ("__concat", concat),
];

/// The first functions belong to the module, the rest to buffers.
const MODULE: usize = 3;
const DEPTH: u32 = 100;
const LONGEST: i32 = 0x7fff_ff00;

const TAG_NIL: u8 = 0;
const TAG_FALSE: u8 = 1;
const TAG_TRUE: u8 = 2;
const TAG_INT: u8 = 6;
const TAG_NUM: u8 = 7;
const TAG_TABLE: u8 = 8;
const TAG_DICT_META: u8 = 14;
const TAG_DICT_STR: u8 = 15;
const TAG_STR: u32 = 32;

#[derive(Default)]
pub struct Buffer {
    bytes: Vec<u8>,
    read: usize,
    /// The dictionaries of common strings and metatables: by index and by value.
    strings: Value,
    metas: Value,
}

impl Default for Value {
    fn default() -> Value {
        NIL
    }
}

impl Buffer {
    pub fn children(&self) -> [Value; 2] {
        [self.strings, self.metas]
    }

    /// The bytes it holds besides itself.
    pub(in super::super) fn size(&self) -> isize {
        (size_of::<Buffer>() + self.bytes.capacity()) as isize
    }

    fn unread(&self) -> &[u8] {
        &self.bytes[self.read..]
    }
}

pub(super) fn open(vm: &mut Vm) -> R<()> {
    for (i, (name, _)) in FUNCTIONS.iter().enumerate() {
        let table = if i < MODULE { BUFFER } else { BUFFER_META };
        let f = super::function("string.buffer", name).unwrap_or(NIL);
        vm.set_field(table, name.trim_end(), f)?;
        if *name == "tostring" {
            vm.put(BUFFER_META, Tm::ToString.name(), f)?;
        }
    }
    let name = vm.str(b"buffer");
    vm.put(BUFFER_META, Tm::Metatable.name(), name)?;
    vm.put(BUFFER_META, Tm::Index.name(), BUFFER_META)
}

impl Vm {
    fn buffer(&mut self, v: Value) -> Option<&mut Buffer> {
        if !v.is_user() {
            return None;
        }
        match &mut self.x.users[v.at()].data {
            UserData::Buffer(buffer) => Some(buffer),
            _ => None,
        }
    }

    /// Appends what a buffer has left to read.
    fn copy_unread(&mut self, from: Value, out: &mut Vec<u8>) {
        if let Some(buffer) = self.buffer(from) {
            out.extend_from_slice(buffer.unread());
        }
    }

    fn exchange_text(&mut self, user: Value, text: &mut Vec<u8>) {
        if let Some(buffer) = self.buffer(user) {
            std::mem::swap(&mut buffer.bytes, text);
        }
    }

    /// Takes a buffer's text out of its userdata, to append to it: without what was read, if that is most of it.
    fn open_text(&mut self, user: Value) -> Vec<u8> {
        let Some(buffer) = self.buffer(user) else {
            return Vec::new();
        };
        let mut text = std::mem::take(&mut buffer.bytes);
        if buffer.read * 2 > text.len() {
            text.drain(..std::mem::take(&mut buffer.read));
        }
        text
    }

    /// Puts it back; it had room for `before` bytes.
    fn close_text(&mut self, user: Value, text: Vec<u8>, before: usize) {
        // Garbage may hold it: it counts for the next collection as its userdata does.
        self.debt += text.capacity() as isize - before as isize;
        if let Some(buffer) = self.buffer(user) {
            buffer.bytes = text;
        }
    }

    /// Appends to a buffer's text.
    fn append_text(&mut self, user: Value, more: &[u8]) -> R<()> {
        let mut text = self.open_text(user);
        let before = text.capacity();
        let fits = self.check_text(text.len() + more.len());
        if fits.is_ok() {
            text.extend_from_slice(more);
        }
        self.close_text(user, text, before);
        fits
    }

    /// Appends a string's bytes or a number's text, if a text may get so long; false for any other value.
    fn append_within(&mut self, text: &mut Vec<u8>, value: Value) -> R<bool> {
        if value.is_str() {
            self.check_text(text.len() + self.str_len(value))?;
        }
        Ok(self.append(text, value))
    }

    fn check_buffer(&mut self, a: Args, i: usize) -> R<(Value, &mut Buffer)> {
        let v = self.arg(a, i);
        if self.buffer(v).is_none() {
            return Err(self.type_error(a, i, "buffer"));
        }
        match self.buffer(v) {
            Some(buffer) => Ok((v, buffer)),
            None => unreachable!("just checked"),
        }
    }

    fn check_size(&mut self, a: Args, i: usize) -> R<usize> {
        let v = self.arg(a, i);
        if !v.is_num() {
            return Err(self.type_error(a, i, "number"));
        }
        let n = num::to_int32_indefinite(v.f());
        if !(0..=LONGEST).contains(&n) {
            return Err(self.arg_error(i, "number out of range"));
        }
        Ok(n as usize)
    }
}

/// A dictionary's two directions in one table: `1..n` to the value, the value to its index less one.
fn dictionary(vm: &mut Vm, options: Value, name: &str, tables: bool) -> R<Value> {
    let source = vm.get_field(options, name);
    if !source.is_table() || vm.t(source).border() == 0 {
        return Ok(NIL);
    }
    let dict = vm.table_with(0, 0)?;
    for i in 1..=vm.t(source).border() {
        let value = vm.get(source, Value::int(i));
        let valid = if tables {
            value.is_table()
        } else {
            value.is_str()
        };
        if !valid && value != FALSE {
            return Err(vm.error("bad options table"));
        }
        vm.put(dict, Value::int(i), value)?;
        if valid && vm.get(dict, value) == NIL {
            vm.put(dict, value, Value::int(i - 1))?;
        }
    }
    Ok(dict)
}

fn new(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let mut buffer = Buffer::default();
    let sized = a.n > 0 && !vm.arg(a, 0).is_table();
    if sized && vm.arg(a, 0) != NIL {
        let size = vm.check_size(a, 0)?;
        buffer.bytes.reserve(size.min(1 << 20));
    }
    if usize::from(sized) < a.n {
        let options = vm.check_table(a, usize::from(sized))?;
        buffer.strings = dictionary(vm, options, "dict", false)?;
        buffer.metas = dictionary(vm, options, "metatable", true)?;
    }
    let held = buffer.size().unsigned_abs();
    let user = vm.new_user(
        BUFFER_META.at() as u32,
        UserData::Buffer(Box::new(buffer)),
        held,
    )?;
    vm.ret(a, &[user])
}

fn reset(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    buffer.bytes.clear();
    buffer.read = 0;
    vm.ret(a, &[user])
}

fn skip(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_buffer(a, 0)?;
    let n = vm.check_size(a, 1)?;
    let (user, buffer) = vm.check_buffer(a, 0)?;
    buffer.read += n.min(buffer.unread().len());
    vm.ret(a, &[user])
}

fn check_strict_str(vm: &mut Vm, a: Args, i: usize) -> R<Vec<u8>> {
    let v = vm.arg(a, i);
    if v.is_str() {
        Ok(vm.text(v))
    } else {
        Err(vm.type_error(a, i, "string"))
    }
}

fn set(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_buffer(a, 0)?;
    let text = check_strict_str(vm, a, 1)?;
    vm.check_text(text.len())?;
    let (user, buffer) = vm.check_buffer(a, 0)?;
    (buffer.bytes, buffer.read) = (Vec::new(), 0);
    vm.append_text(user, &text)?;
    vm.ret(a, &[user])
}

impl Vm {
    /// `buffer:put(value)`.
    #[inline]
    pub fn buffer_put(&mut self, user: Value, value: Value) -> R<Value> {
        if value.is_str() && self.put_string(user, value) {
            return Ok(user);
        }
        // A `__tostring` may run.
        self.holding(&[user, value], |vm, base| put(vm, NIL, Args { base, n: 2 }))?;
        Ok(user)
    }

    /// Appends a string to a buffer that has room for it.
    fn put_string(&mut self, user: Value, s: Value) -> bool {
        let (scratch, small) = (s.short_bytes().0, self.longest_unasked());
        let text = if s.is_short() {
            &scratch[..s.short_bytes().1]
        } else {
            self.strs[s.at()].bytes()
        };
        let user = self.x.users.get_mut(user.at()).filter(|_| user.is_user());
        let Some(UserData::Buffer(buffer)) = user.map(|user| &mut user.data) else {
            return false;
        };
        let (added, length) = (text.len(), buffer.bytes.len() + text.len());
        let fits = length <= buffer.bytes.capacity().min(small);
        if fits {
            buffer.bytes.extend_from_slice(text);
            self.spend(added / BYTES);
        }
        fits
    }
}

fn put(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    // The buffer leaves its userdata while text is appended from the string arena.
    let mut out = vm.open_text(user);
    let before = out.capacity();
    let done = (1..a.n).try_for_each(|i| put_one(vm, a, i, user, &mut out));
    vm.close_text(user, out, before);
    done?;
    vm.ret(a, &[user])
}

/// Appends argument `i` of `put` to the text of a buffer.
fn put_one(vm: &mut Vm, a: Args, i: usize, user: Value, out: &mut Vec<u8>) -> R<()> {
    let value = vm.arg(a, i);
    if value == user {
        return Err(vm.arg_error(i, "cannot put buffer into itself"));
    }
    if let Some(length) = vm.buffer(value).map(|other| other.unread().len()) {
        vm.check_text(out.len() + length)?;
        vm.spend(length / BYTES);
        vm.copy_unread(value, out);
        return Ok(());
    }
    if vm.append_within(out, value)? {
        return Ok(());
    }
    let handler = vm.metamethod(value, Tm::ToString);
    if handler == NIL {
        return Err(vm.type_error(a, i, "string/number/__tostring"));
    }
    // The function may look at the buffer: its text is back there while it runs.
    vm.exchange_text(user, out);
    let given = vm.invoke(handler, &[value]);
    vm.exchange_text(user, out);
    let given = given?;
    if !vm.append_within(out, given)? {
        let got = given.type_name();
        let message = format!("string/number/__tostring expected, got {got}");
        return Err(vm.arg_error(i, message));
    }
    Ok(())
}

fn putf(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_buffer(a, 0)?;
    let mut text = std::mem::take(&mut vm.x.scratch);
    text.clear();
    let user = vm.arg(a, 0);
    let done =
        super::string::format_into(vm, a, 1, &mut text).and_then(|()| vm.append_text(user, &text));
    vm.keep_scratch(text);
    done?;
    vm.ret(a, &[user])
}

fn get(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_buffer(a, 0)?;
    let count = a.n.max(2) - 1;
    if count >= MAX_RESULTS {
        return Err(vm.error("too many results"));
    }
    for i in 0..count {
        let wanted = match vm.arg(a, i + 1) {
            NIL => usize::MAX,
            _ => vm.check_size(a, i + 1)?,
        };
        // The buffer itself is argument 0, which the first result replaces: it is taken from there last.
        let taken = wanted.min(vm.check_buffer(a, 0)?.1.unread().len());
        vm.check_text(taken)?;
        let (_, buffer) = vm.check_buffer(a, 0)?;
        let text = buffer.unread()[..taken].to_vec();
        buffer.read += taken;
        if buffer.read == buffer.bytes.len() {
            buffer.bytes.clear();
            buffer.read = 0;
        }
        vm.stack[a.base + i + 1] = vm.str(&text);
    }
    vm.stack.copy_within(a.base + 1..a.base + 1 + count, a.base);
    Ok(count)
}

fn tostring(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    let text = vm.built(|vm, out| {
        vm.copy_unread(user, out);
        Ok(())
    })?;
    vm.ret(a, &[text])
}

fn len(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let len = vm.check_buffer(a, 0)?.1.unread().len();
    vm.ret(a, &[Value::int(len as i64)])
}

fn concat(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let operands = [vm.arg(a, 0), vm.arg(a, 1)];
    let mut out = Vec::new();
    for operand in operands {
        if let Some(length) = vm.buffer(operand).map(|buffer| buffer.unread().len()) {
            vm.check_text(out.len() + length)?;
            vm.spend(length / BYTES);
            vm.copy_unread(operand, &mut out);
        } else if !vm.append_within(&mut out, operand)? {
            let handler = vm.metamethod(operand, Tm::Concat);
            if handler == NIL {
                let kind = operand.type_name();
                return Err(vm.error(format!("attempt to concatenate a {kind} value")));
            }
            let joined = vm.invoke(handler, &operands)?;
            return vm.ret(a, &[joined]);
        }
    }
    vm.ret_str(a, &out)
}

// --- encoding ------------------------------------------------------------------------------------------------

struct Codec {
    strings: Value,
    metas: Value,
}

fn encode(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let value = vm.check_any(a, 0)?;
    let codec = Codec {
        strings: NIL,
        metas: NIL,
    };
    let text = vm.built(|vm, out| codec.write(vm, out, value, DEPTH))?;
    vm.ret(a, &[text])
}

fn encode_into(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (_, buffer) = vm.check_buffer(a, 0)?;
    let codec = Codec {
        strings: buffer.strings,
        metas: buffer.metas,
    };
    let value = vm.check_any(a, 1)?;
    let mut out = Vec::new();
    codec.write(vm, &mut out, value, DEPTH)?;
    let user = vm.arg(a, 0);
    vm.append_text(user, &out)?;
    vm.ret(a, &[user])
}

fn decode(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let text = check_strict_str(vm, a, 0)?;
    let mut input = &text[..];
    let codec = Codec {
        strings: NIL,
        metas: NIL,
    };
    let value = codec.read(vm, &mut input, DEPTH)?;
    if !input.is_empty() {
        return Err(vm.error("left-over data in buffer"));
    }
    vm.ret(a, &[value])
}

fn decode_from(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let codec = Codec {
        strings: buffer.strings,
        metas: buffer.metas,
    };
    let length = buffer.unread().len();
    vm.check_text(length)?;
    vm.spend(length / BYTES);
    let text = vm.check_buffer(a, 0)?.1.unread().to_vec();
    let mut input = &text[..];
    let value = codec.read(vm, &mut input, DEPTH)?;
    let taken = text.len() - input.len();
    if let Some(buffer) = vm.buffer(user) {
        buffer.read += taken;
        if buffer.read == buffer.bytes.len() {
            buffer.bytes.clear();
            buffer.read = 0;
        }
    }
    vm.ret(a, &[value])
}

/// LuaJIT's variable-length integers.
fn write_size(out: &mut Vec<u8>, n: u32) {
    match n {
        0..0xe0 => out.push(n as u8),
        0xe0..0x1fe0 => out.extend([0xe0 | ((n - 0xe0) >> 8) as u8, (n - 0xe0) as u8]),
        _ => {
            out.push(0xff);
            out.extend(n.to_le_bytes());
        }
    }
}

fn take<'a>(vm: &mut Vm, input: &mut &'a [u8], n: usize) -> R<&'a [u8]> {
    match input.split_at_checked(n) {
        Some((taken, rest)) => {
            *input = rest;
            Ok(taken)
        }
        None => Err(vm.error("unexpected end of buffer")),
    }
}

fn read_size(vm: &mut Vm, input: &mut &[u8]) -> R<u32> {
    let first = u32::from(take(vm, input, 1)?[0]);
    Ok(match first {
        0..0xe0 => first,
        0xff => take(vm, input, 4)?
            .iter()
            .rev()
            .fold(0, |n, b| n << 8 | u32::from(*b)),
        _ => ((first & 0x1f) << 8) + u32::from(take(vm, input, 1)?[0]) + 0xe0,
    })
}

impl Codec {
    fn write(&self, vm: &mut Vm, out: &mut Vec<u8>, value: Value, depth: u32) -> R<()> {
        match value {
            NIL => out.push(TAG_NIL),
            FALSE => out.push(TAG_FALSE),
            TRUE => out.push(TAG_TRUE),
            _ if value.is_num() => {
                let n = value.f();
                out.push(TAG_NUM);
                out.extend((if n.is_nan() { NAN } else { n }).to_le_bytes());
            }
            _ if value.is_str() => {
                write_size(out, TAG_STR + vm.str_len(value) as u32);
                vm.append_within(out, value)?;
            }
            _ if value.is_table() => return self.write_table(vm, out, value, depth),
            _ => {
                let kind = value.type_name();
                return Err(vm.error(format!("cannot serialize '{kind}'")));
            }
        }
        Ok(())
    }

    fn write_table(&self, vm: &mut Vm, out: &mut Vec<u8>, t: Value, depth: u32) -> R<()> {
        if depth == 0 {
            return Err(vm.error("too deep to serialize"));
        }
        let meta = vm.t(t).meta;
        if self.metas != NIL && meta != 0 {
            let index = vm.get(self.metas, Value::table(meta));
            if index != NIL {
                out.push(TAG_DICT_META);
                write_size(out, index.i() as u32);
            }
        }
        // A table met again is written again: the text may be far larger than what is in memory.
        vm.pay(vm.t(t).slots())?;
        let (end, keys) = vm.shape(t);
        out.push(TAG_TABLE + u8::from(keys > 0) + if end > 0 { 4 } else { 0 });
        if end > 0 {
            write_size(out, end as u32 + 1);
        }
        if keys > 0 {
            write_size(out, keys as u32);
        }
        for i in 0..end {
            self.write(vm, out, vm.t(t).arr[i], depth - 1)?;
        }
        for i in 0..vm.t(t).entries().len() {
            let entry = vm.t(t).entries()[i];
            if entry.value == NIL {
                continue;
            }
            let known = match self.strings != NIL && entry.key.is_str() {
                true => vm.get(self.strings, entry.key),
                false => NIL,
            };
            if known == NIL {
                self.write(vm, out, entry.key, depth - 1)?;
            } else {
                out.push(TAG_DICT_STR);
                write_size(out, known.i() as u32);
            }
            self.write(vm, out, entry.value, depth - 1)?;
        }
        Ok(())
    }

    fn known(&self, vm: &mut Vm, dict: Value, input: &mut &[u8]) -> R<Value> {
        let index = i64::from(read_size(vm, input)?) + 1;
        let value = if dict == NIL {
            NIL
        } else {
            vm.get(dict, Value::int(index))
        };
        if value.truthy() {
            return Ok(value);
        }
        Err(vm.error(format!("cannot deserialize dictionary index {index}")))
    }

    fn read(&self, vm: &mut Vm, input: &mut &[u8], depth: u32) -> R<Value> {
        vm.spend(1);
        let tag = read_size(vm, input)?;
        if tag >= TAG_STR {
            let text = take(vm, input, (tag - TAG_STR) as usize)?;
            vm.check_text(text.len())?;
            return Ok(vm.str(text));
        }
        match tag as u8 {
            TAG_NIL => Ok(NIL),
            TAG_FALSE => Ok(FALSE),
            TAG_TRUE => Ok(TRUE),
            TAG_INT => {
                let n = take(vm, input, 4)?
                    .iter()
                    .rev()
                    .fold(0, |n, b| n << 8 | u32::from(*b));
                Ok(Value::int(i64::from(n as i32)))
            }
            TAG_NUM => {
                let n = take(vm, input, 8)?
                    .iter()
                    .rev()
                    .fold(0, |n, b| n << 8 | u64::from(*b));
                let n = f64::from_bits(n);
                Ok(Value::num(if n.is_nan() { NAN } else { n }))
            }
            TAG_DICT_STR => self.known(vm, self.strings, input),
            tag @ TAG_TABLE..=TAG_DICT_META => self.read_table(vm, input, tag, depth),
            tag => Err(vm.error(format!("cannot deserialize tag 0x{tag:02x}"))),
        }
    }

    fn read_table(&self, vm: &mut Vm, input: &mut &[u8], mut tag: u8, depth: u32) -> R<Value> {
        if depth == 0 {
            return Err(vm.error("too deep to serialize"));
        }
        let mut meta = NIL;
        if tag == TAG_DICT_META {
            meta = self.known(vm, self.metas, input)?;
            let next = read_size(vm, input)?;
            if !(u32::from(TAG_TABLE)..u32::from(TAG_DICT_META)).contains(&next) {
                return Err(vm.error(format!("cannot deserialize tag 0x{next:02x}")));
            }
            tag = next as u8;
        }
        let items = if tag >= TAG_TABLE + 2 {
            read_size(vm, input)? as usize
        } else {
            0
        };
        let keys = if tag & 1 != 0 {
            read_size(vm, input)? as usize
        } else {
            0
        };
        let first = usize::from(tag >= TAG_TABLE + 4);
        // Every value takes a byte at least: a size the input cannot hold reserves nothing.
        if items
            .saturating_sub(first)
            .saturating_add(keys.saturating_mul(2))
            > input.len()
        {
            return Err(vm.error("unexpected end of buffer"));
        }
        let t = vm.table_with(
            items.saturating_sub(1),
            keys + usize::from(items > 0 && first == 0),
        )?;
        if meta.is_table() {
            vm.set_meta(t, meta);
        }
        for i in first..items {
            let value = self.read(vm, input, depth - 1)?;
            vm.put(t, Value::int(i as i64), value)?;
        }
        for _ in 0..keys {
            let key = self.read(vm, input, depth - 1)?;
            if key != NIL && !(key.is_num() && key.f().is_nan()) && vm.get(t, key) != NIL {
                return Err(vm.error("duplicate table key"));
            }
            let value = self.read(vm, input, depth - 1)?;
            vm.set(t, key, value)?;
        }
        Ok(t)
    }
}
