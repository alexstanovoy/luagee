//! LuaJIT's `string.buffer`: growing strings, and its binary form of Lua values.

use luagee_core::wire::{
    self, DEPTH, TAG_DICT_META, TAG_DICT_STR, TAG_FALSE, TAG_INT, TAG_NIL, TAG_NUM, TAG_STR,
    TAG_TABLE, TAG_TRUE,
};

use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::facts::DECODED_METAS;
use super::super::fuel::BYTES;
use super::super::num;
use super::super::string::INTERNED;
use super::super::value::{FALSE, NIL, SHORT_MAX, TRUE, Value};
use super::super::{Text, Tm, UserData, Vm};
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

    /// Whether some bytes fit in without anybody being asked. Then they are in.
    #[inline(always)]
    fn takes(&mut self, text: &[u8], small: usize) -> bool {
        let most = self.bytes.capacity().min(small);
        let fits = text.len() <= most.saturating_sub(self.bytes.len());
        if fits {
            self.bytes.extend_from_slice(text);
        }
        fits
    }

    /// Passes over bytes that were read.
    fn skip(&mut self, count: usize) {
        self.read += count;
        if self.read == self.bytes.len() {
            self.bytes.clear();
            self.read = 0;
        }
    }

    /// How values are written into it.
    fn codec(&self) -> Codec {
        Codec {
            strings: self.strings,
            metas: self.metas,
        }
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

    /// Appends what a buffer has left to read, if it is one.
    fn add_unread(&mut self, text: &mut Text, from: Value) -> R<bool> {
        let Some(length) = self.buffer(from).map(|buffer| buffer.unread().len()) else {
            return Ok(false);
        };
        self.spend(length / BYTES);
        self.make_room(text, length)?;
        if let Some(buffer) = self.buffer(from) {
            text.extend_from_slice(buffer.unread());
        }
        Ok(true)
    }

    /// Takes a buffer's text out of its userdata, to append to it.
    fn open_text(&mut self, user: Value) -> Text {
        let buffer = self.buffer(user);
        let bytes = buffer.map(|buffer| std::mem::take(&mut buffer.bytes));
        self.take_text(bytes.unwrap_or_default())
    }

    /// Puts it back.
    fn close_text(&mut self, user: Value, text: Text) {
        let bytes = self.give_text(text);
        if let Some(buffer) = self.buffer(user) {
            buffer.bytes = bytes;
        }
    }

    /// Has some code append to a buffer's text: all it is to get, or nothing. What was read goes first, if that is most
    /// of what is there.
    fn append_text(&mut self, user: Value, add: impl FnOnce(&mut Vm, &mut Text) -> R<()>) -> R<()> {
        if let Some(buffer) = self.buffer(user)
            && buffer.read * 2 > buffer.bytes.len()
        {
            buffer.bytes.drain(..std::mem::take(&mut buffer.read));
        }
        let mut text = self.open_text(user);
        let length = text.len();
        let added = add(self, &mut text);
        if added.is_err() {
            text.truncate(length);
        }
        self.close_text(user, text);
        added
    }

    /// The next bytes a buffer has to read, as a string.
    fn unread_text(&mut self, user: Value, length: usize) -> R<Value> {
        self.burn(0)?;
        self.check_length(length)?;
        let text = match self.buffer(user) {
            Some(buffer) => &buffer.unread()[..length],
            None => b"",
        };
        if length > INTERNED {
            let copy = text.into();
            return Ok(self.string(copy));
        }
        let mut copy = [0; INTERNED];
        copy[..length].copy_from_slice(text);
        Ok(self.str(&copy[..length]))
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
        if !(0..=wire::MAX_SIZE).contains(&n) {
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
        vm.pay(1_u64)?;
        let value = vm.get(source, Value::int(i));
        let valid = if tables {
            value.is_table()
        } else {
            value.is_str()
        };
        if !valid && value != FALSE {
            return Err(vm.error("bad options table"));
        }
        if tables && valid {
            // Whatever is decoded from here on may have it.
            vm.stray_special(DECODED_METAS, value)?;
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
        let size = vm.check_size(a, 0)?.min(1 << 20);
        vm.admit(size)?;
        buffer.bytes.reserve_exact(size);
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

fn check_strict_str(vm: &mut Vm, a: Args, i: usize) -> R<Value> {
    let v = vm.arg(a, i);
    if v.is_str() {
        Ok(v)
    } else {
        Err(vm.type_error(a, i, "string"))
    }
}

fn set(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    let given = check_strict_str(vm, a, 1)?;
    let mut text = vm.open_text(user);
    text.truncate(0);
    if let Some(buffer) = vm.buffer(user) {
        buffer.read = 0;
    }
    let added = vm.add_value(&mut text, given);
    vm.close_text(user, text);
    added?;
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
        let (added, fits) = (text.len(), buffer.takes(text, small));
        if fits {
            self.spend(added / BYTES);
        }
        fits
    }
}

fn put(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    for i in 1..a.n {
        let value = vm.arg(a, i);
        if value == user {
            return Err(vm.arg_error(i, "cannot put buffer into itself"));
        }
        if vm.put_plain(user, value)? {
            continue;
        }
        let handler = vm.metamethod(value, Tm::ToString);
        if handler == NIL {
            return Err(vm.type_error(a, i, "string/number/__tostring"));
        }
        // The function may look at the buffer, and change it.
        let given = vm.invoke(handler, &[value])?;
        if !(given.is_str() || given.is_num()) {
            let got = given.type_name();
            let message = format!("string/number/__tostring expected, got {got}");
            return Err(vm.arg_error(i, message));
        }
        vm.put_plain(user, given)?;
    }
    vm.ret(a, &[user])
}

impl Vm {
    /// Appends a string, a number's text, or what another buffer has left to read; false for any other value.
    fn put_plain(&mut self, user: Value, value: Value) -> R<bool> {
        let mut plain = false;
        self.append_text(user, |vm, text| {
            plain = vm.add_unread(text, value)? || vm.add_value(text, value)?;
            Ok(())
        })?;
        Ok(plain)
    }
}

fn putf(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    vm.with_text(|vm, text| {
        super::string::format_into(vm, a, 1, text)?;
        let small = vm.longest_unasked();
        if vm.buffer(user).is_some_and(|to| to.takes(text, small)) {
            return Ok(());
        }
        vm.append_text(user, |vm, to| vm.add(to, text))
    })?;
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
        let (user, buffer) = vm.check_buffer(a, 0)?;
        let taken = wanted.min(buffer.unread().len());
        let text = vm.unread_text(user, taken)?;
        let (_, buffer) = vm.check_buffer(a, 0)?;
        buffer.skip(taken);
        vm.stack[a.base + i + 1] = text;
    }
    vm.stack.copy_within(a.base + 1..a.base + 1 + count, a.base);
    Ok(count)
}

fn tostring(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let length = buffer.unread().len();
    let text = vm.unread_text(user, length)?;
    vm.ret(a, &[text])
}

fn len(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let len = vm.check_buffer(a, 0)?.1.unread().len();
    vm.ret(a, &[Value::int(len as i64)])
}

fn concat(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let operands = [vm.arg(a, 0), vm.arg(a, 1)];
    let mut others = operands.into_iter();
    let other = others.find(|v| !v.is_str() && !v.is_num() && vm.buffer(*v).is_none());
    if let Some(other) = other {
        let handler = vm.metamethod(other, Tm::Concat);
        if handler == NIL {
            let kind = other.type_name();
            return Err(vm.error(format!("attempt to concatenate a {kind} value")));
        }
        let joined = vm.invoke(handler, &operands)?;
        return vm.ret(a, &[joined]);
    }
    let joined = vm.built(|vm, text| {
        for operand in operands {
            if !vm.add_unread(text, operand)? {
                vm.add_value(text, operand)?;
            }
        }
        Ok(())
    })?;
    vm.ret(a, &[joined])
}

// --- encoding ------------------------------------------------------------------------------------------------

struct Codec {
    strings: Value,
    metas: Value,
}

/// What the module's own functions go by, which have no dictionaries.
const PLAIN: Codec = Codec {
    strings: NIL,
    metas: NIL,
};

fn encode(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let value = vm.check_any(a, 0)?;
    let text = vm.built(|vm, out| PLAIN.write(vm, out, value, DEPTH))?;
    vm.ret(a, &[text])
}

fn encode_into(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let codec = buffer.codec();
    let value = vm.check_any(a, 1)?;
    vm.append_text(user, |vm, out| codec.write(vm, out, value, DEPTH))?;
    vm.ret(a, &[user])
}

fn decode(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let given = check_strict_str(vm, a, 0)?;
    let value = vm.with_text(|vm, text| {
        vm.add_value(text, given)?;
        let mut input = &text[..];
        let value = vm.making(|vm| PLAIN.read(vm, &mut input, DEPTH))?;
        if !input.is_empty() {
            return Err(vm.error("left-over data in buffer"));
        }
        Ok(value)
    })?;
    vm.ret(a, &[value])
}

fn decode_from(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let codec = buffer.codec();
    let (value, taken) = vm.with_text(|vm, text| {
        vm.add_unread(text, user)?;
        let mut input = &text[..];
        let value = vm.making(|vm| codec.read(vm, &mut input, DEPTH))?;
        Ok((value, text.len() - input.len()))
    })?;
    let (_, buffer) = vm.check_buffer(a, 0)?;
    buffer.skip(taken);
    vm.ret(a, &[value])
}

fn write_size(vm: &mut Vm, out: &mut Text, n: u32) -> R<()> {
    let (bytes, count) = wire::encode_u124(n);
    vm.add(out, &bytes[..count])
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
    let mut end = 0;
    let size = wire::decode_u124(input, &mut end);
    // Where it ends too early there is nothing after it.
    *input = input.get(end..).unwrap_or_default();
    size.ok_or_else(|| vm.error("unexpected end of buffer"))
}

impl Codec {
    /// Appends a value's form. A table met again is written again, so a text may be far longer than what is in memory:
    /// whatever is added asks first.
    fn write(&self, vm: &mut Vm, out: &mut Text, value: Value, depth: u32) -> R<()> {
        match value {
            NIL => vm.add(out, &[TAG_NIL as u8]),
            FALSE => vm.add(out, &[TAG_FALSE as u8]),
            TRUE => vm.add(out, &[TAG_TRUE as u8]),
            _ if value.is_num() => {
                let n = value.f();
                let mut form = [TAG_NUM as u8; 9];
                form[1..].copy_from_slice(&num::canonical(n).to_le_bytes());
                vm.add(out, &form)
            }
            _ if value.is_str() => {
                write_size(vm, out, TAG_STR + vm.str_len(value) as u32)?;
                vm.add_value(out, value).map(|_| ())
            }
            _ if value.is_table() => self.write_table(vm, out, value, depth),
            _ => {
                let kind = value.type_name();
                Err(vm.error(format!("cannot serialize '{kind}'")))
            }
        }
    }

    fn write_table(&self, vm: &mut Vm, out: &mut Text, t: Value, depth: u32) -> R<()> {
        if depth == 0 {
            return Err(vm.error("too deep to serialize"));
        }
        let meta = vm.t(t).meta;
        if self.metas != NIL && meta != 0 {
            let index = vm.get(self.metas, Value::table(meta));
            if index != NIL {
                vm.add(out, &[TAG_DICT_META as u8])?;
                write_size(vm, out, index.i() as u32)?;
            }
        }
        vm.pay(vm.table_slots(t))?;
        let (end, keys) = vm.shape(t);
        let tag = TAG_TABLE as u8 + u8::from(keys > 0) + if end > 0 { 4 } else { 0 };
        vm.add(out, &[tag])?;
        if end > 0 {
            write_size(vm, out, end as u32 + 1)?;
        }
        if keys > 0 {
            write_size(vm, out, keys as u32)?;
        }
        for i in 0..end {
            self.write(vm, out, vm.t(t).arr[i], depth - 1)?;
        }
        if vm.t(t).has_slots() {
            for (key, value) in vm.ordered_entries(t) {
                self.write_entry(vm, out, (key, value), depth)?;
            }
        } else {
            for i in 0..vm.t(t).entries().len() {
                let entry = vm.t(t).entries()[i];
                self.write_entry(vm, out, (entry.key, entry.value), depth)?;
            }
        }
        Ok(())
    }

    fn write_entry(
        &self,
        vm: &mut Vm,
        out: &mut Text,
        (key, value): (Value, Value),
        depth: u32,
    ) -> R<()> {
        if value == NIL {
            return Ok(());
        }
        let known = match self.strings != NIL && key.is_str() {
            true => vm.get(self.strings, key),
            false => NIL,
        };
        if known == NIL {
            self.write(vm, out, key, depth - 1)?;
        } else {
            vm.add(out, &[TAG_DICT_STR as u8])?;
            write_size(vm, out, known.i() as u32)?;
        }
        self.write(vm, out, value, depth - 1)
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
        vm.pay(1_u64)?;
        let tag = read_size(vm, input)?;
        if tag >= TAG_STR {
            let text = take(vm, input, (tag - TAG_STR) as usize)?;
            vm.check_length(text.len())?;
            if text.len() > SHORT_MAX {
                // Nothing is collected before all is read, and a string of a few bytes takes many times that.
                vm.check_ceiling()?;
            }
            return Ok(vm.str(text));
        }
        match tag {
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
                Ok(Value::canonical_num(f64::from_bits(n)))
            }
            TAG_DICT_STR => self.known(vm, self.strings, input),
            tag @ TAG_TABLE..=TAG_DICT_META => self.read_table(vm, input, tag, depth),
            tag => Err(vm.error(format!("cannot deserialize tag 0x{tag:02x}"))),
        }
    }

    fn read_table(&self, vm: &mut Vm, input: &mut &[u8], mut tag: u32, depth: u32) -> R<Value> {
        if depth == 0 {
            return Err(vm.error("too deep to serialize"));
        }
        let mut meta = NIL;
        if tag == TAG_DICT_META {
            meta = self.known(vm, self.metas, input)?;
            let next = read_size(vm, input)?;
            if !(TAG_TABLE..TAG_DICT_META).contains(&next) {
                return Err(vm.error(format!("cannot deserialize tag 0x{next:02x}")));
            }
            tag = next;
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
        let t = vm.table_made(
            items.saturating_sub(1),
            keys + usize::from(items > 0 && first == 0),
        )?;
        if meta.is_table() {
            vm.set_any_meta(t, meta)?;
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
