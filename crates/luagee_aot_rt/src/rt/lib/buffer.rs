//! LuaJIT's `string.buffer`: growing strings, and its binary form of Lua values.

use luagee_core::fuel;
use luagee_core::wire::{
    self, DEPTH, TAG_DICT_META, TAG_DICT_STR, TAG_FALSE, TAG_NIL, TAG_TRUE, TableHeader, WireError,
    WireToken, decode_table_after_meta, decode_token, encode_dict_ref, encode_number,
    encode_string_header, encode_table_header, format_bad_concat, format_bad_put_value,
    format_cannot_serialize,
};

use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::facts::DECODED_METAS;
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
        self.charge_text(text, length)?;
        self.make_room(text, length)?;
        if let Some(buffer) = self.buffer(from) {
            text.extend_from_slice(buffer.unread());
        }
        Ok(true)
    }

    /// Copies what a buffer has left to read into internal scratch without charging byte fuel.
    fn add_unread_unpaid(&mut self, text: &mut Text, from: Value) -> R<bool> {
        let Some(length) = self.buffer(from).map(|buffer| buffer.unread().len()) else {
            return Ok(false);
        };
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
        let copy_fuel = fuel::copy_bytes(length);
        if copy_fuel > 0 {
            self.pay(copy_fuel)?;
        }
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
        wire::check_size(v.f()).map_err(|msg| self.arg_error(i, msg))
    }
}

/// A dictionary's two directions in one table: `1..n` to the value, the value to its index less one.
fn dictionary(vm: &mut Vm, options: Value, name: &str, tables: bool) -> R<Value> {
    let source = vm.get_field(options, name);
    if !source.is_table() {
        return Ok(NIL);
    }
    let border = vm.t(source).border();
    if border == 0 {
        return Ok(NIL);
    }
    vm.pay(fuel::buffer_dict_header(border as usize))?;
    let dict = vm.table_with(0, 0)?;
    for i in 1..=border {
        vm.pay(1_u64)?;
        let value = vm.get(source, Value::int(i));
        let valid = if tables {
            value.is_table()
        } else {
            value.is_str()
        };
        if !valid && value != FALSE {
            return Err(vm.error(wire::ERR_BAD_OPTIONS));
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
    let mut hint = 0usize;
    if sized && vm.arg(a, 0) != NIL {
        hint = vm
            .check_size(a, 0)?
            .min(1 << 20)
            .min(vm.x.limits.string_length);
        vm.admit(hint)?;
        buffer.bytes.reserve_exact(hint);
    }
    if usize::from(sized) < a.n {
        let options = vm.check_table(a, usize::from(sized))?;
        buffer.strings = dictionary(vm, options, "dict", false)?;
        buffer.metas = dictionary(vm, options, "metatable", true)?;
    }
    let cap = if hint > 0 {
        hint.max(32).min(vm.x.limits.string_length)
    } else {
        0
    };
    vm.pay(fuel::buffer_new(cap))?;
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
        if value.is_str() && self.put_string(user, value)? {
            return Ok(user);
        }
        // A `__tostring` may run.
        self.holding(&[user, value], |vm, base| put(vm, NIL, Args { base, n: 2 }))?;
        Ok(user)
    }

    /// Appends a string to a buffer that has room for it.
    fn put_string(&mut self, user: Value, s: Value) -> R<bool> {
        let (scratch, small) = (s.short_bytes().0, self.longest_unasked());
        let text = if s.is_short() {
            &scratch[..s.short_bytes().1]
        } else {
            self.strs[s.at()].bytes()
        };
        let added = text.len();
        let can_take = self
            .x
            .users
            .get(user.at())
            .filter(|_| user.is_user())
            .and_then(|u| match &u.data {
                UserData::Buffer(b) => {
                    Some(added <= b.bytes.capacity().min(small).saturating_sub(b.bytes.len()))
                }
                _ => None,
            })
            .unwrap_or(false);
        if !can_take {
            return Ok(false);
        }
        self.pay(1 + fuel::copy_bytes(added))?;
        let text = if s.is_short() {
            &scratch[..s.short_bytes().1]
        } else {
            self.strs[s.at()].bytes()
        };
        if let Some(UserData::Buffer(buffer)) = self.x.users.get_mut(user.at()).map(|u| &mut u.data)
        {
            buffer.bytes.extend_from_slice(text);
        }
        Ok(true)
    }
}

fn put(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    for i in 1..a.n {
        vm.pay(1_u64)?;
        let value = vm.arg(a, i);
        if value == user {
            return Err(vm.arg_error(i, wire::ERR_PUT_SELF));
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
            return Err(vm.arg_error(i, format_bad_put_value(given.type_name())));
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
        let copy_fuel = fuel::copy_bytes(text.len());
        if copy_fuel > 0 {
            vm.pay(copy_fuel)?;
        }
        let small = vm.longest_unasked();
        if vm.buffer(user).is_some_and(|to| to.takes(text, small)) {
            return Ok(());
        }
        vm.append_text(user, |vm, to| vm.add_raw_unpaid(to, text))
    })?;
    vm.ret(a, &[user])
}

fn get(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_buffer(a, 0)?;
    let count = a.n.max(2) - 1;
    if count >= MAX_RESULTS {
        return Err(vm.error(wire::ERR_TOO_MANY_RESULTS));
    }
    for i in 0..count {
        if a.n > 1 {
            vm.pay(1_u64)?;
        }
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
            return Err(vm.error(format_bad_concat(other.type_name())));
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
        let len = vm.str_len(given);
        vm.add_unpaid(text, given, 0, len)?;
        let mut pos = 0;
        let value = vm.making(|vm| PLAIN.read(vm, text, &mut pos, DEPTH))?;
        if pos != text.len() {
            return Err(vm.error(wire::ERR_LEFT_OVER_DATA));
        }
        Ok(value)
    })?;
    vm.ret(a, &[value])
}

fn decode_from(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let codec = buffer.codec();
    let (value, taken) = vm.with_text(|vm, text| {
        vm.add_unread_unpaid(text, user)?;
        let mut pos = 0;
        let value = vm.making(|vm| codec.read(vm, text, &mut pos, DEPTH))?;
        Ok((value, pos))
    })?;
    let (_, buffer) = vm.check_buffer(a, 0)?;
    buffer.skip(taken);
    vm.ret(a, &[value])
}

impl Codec {
    /// Appends a value's form. A table met again is written again, so a text may be far longer than what is in memory:
    /// whatever is added asks first.
    fn write(&self, vm: &mut Vm, out: &mut Text, value: Value, depth: u32) -> R<()> {
        vm.pay(1_u64)?;
        match value {
            NIL => vm.add(out, &[TAG_NIL as u8]),
            FALSE => vm.add(out, &[TAG_FALSE as u8]),
            TRUE => vm.add(out, &[TAG_TRUE as u8]),
            _ if value.is_num() => vm.add(out, &encode_number(value.f())),
            _ if value.is_str() => {
                let (hdr, count) = encode_string_header(vm.str_len(value))
                    .ok_or_else(|| vm.error("string length overflow"))?;
                vm.add(out, &hdr[..count])?;
                vm.add_value(out, value).map(|_| ())
            }
            _ if value.is_table() => self.write_table(vm, out, value, depth),
            _ => Err(vm.error(format_cannot_serialize(value.type_name()))),
        }
    }

    fn write_table(&self, vm: &mut Vm, out: &mut Text, t: Value, depth: u32) -> R<()> {
        if depth == 0 {
            return Err(vm.error(wire::ERR_TOO_DEEP));
        }
        let meta = vm.t(t).meta;
        if self.metas != NIL && meta != 0 {
            let index = vm.get(self.metas, Value::table(meta));
            if index != NIL {
                let (bytes, count) = encode_dict_ref(TAG_DICT_META, index.i() as u32);
                vm.add(out, &bytes[..count])?;
            }
        }
        vm.afford(fuel::table_slots_scan(vm.table_slots(t)))?;
        let (end, keys) = vm.shape(t)?;
        let (hdr, hdr_len) =
            encode_table_header(end, keys).ok_or_else(|| vm.error("string length overflow"))?;
        vm.add(out, &hdr[..hdr_len])?;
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
            let (bytes, count) = encode_dict_ref(TAG_DICT_STR, known.i() as u32);
            vm.add(out, &bytes[..count])?;
        }
        self.write(vm, out, value, depth - 1)
    }

    fn lookup_dict(&self, vm: &mut Vm, dict: Value, index: i64) -> R<Value> {
        let value = if dict == NIL {
            NIL
        } else {
            vm.get(dict, Value::int(index))
        };
        if value.truthy() {
            return Ok(value);
        }
        Err(vm.error(WireError::BadDictIndex(index).message()))
    }

    fn read(&self, vm: &mut Vm, input: &[u8], pos: &mut usize, depth: u32) -> R<Value> {
        vm.pay(1_u64)?;
        match decode_token(input, pos, depth).map_err(|e| vm.error(e.message()))? {
            WireToken::Nil => Ok(NIL),
            WireToken::False => Ok(FALSE),
            WireToken::True => Ok(TRUE),
            WireToken::Number(n) => Ok(Value::canonical_num(n)),
            WireToken::String(text) => {
                vm.check_length(text.len())?;
                let copy_fuel = fuel::copy_bytes(text.len());
                if copy_fuel > 0 {
                    vm.pay(copy_fuel)?;
                }
                if text.len() > SHORT_MAX {
                    // Nothing is collected before all is read, and a string of a few bytes takes many times that.
                    vm.check_ceiling()?;
                }
                Ok(vm.str(text))
            }
            WireToken::DictStr(index) => self.lookup_dict(vm, self.strings, index),
            WireToken::DictMeta(index) => {
                let meta = self.lookup_dict(vm, self.metas, index)?;
                let header =
                    decode_table_after_meta(input, pos).map_err(|e| vm.error(e.message()))?;
                self.read_table(vm, input, pos, meta, header, depth - 1)
            }
            WireToken::Table(header) => self.read_table(vm, input, pos, NIL, header, depth - 1),
        }
    }

    fn read_table(
        &self,
        vm: &mut Vm,
        input: &[u8],
        pos: &mut usize,
        meta: Value,
        header: TableHeader,
        next_depth: u32,
    ) -> R<Value> {
        vm.pay(fuel::table_new(header.alloc_array, header.alloc_hash))?;
        let t = vm.table_made(header.alloc_array, header.alloc_hash)?;
        if meta.is_table() {
            vm.set_any_meta(t, meta)?;
        }
        for i in header.first..header.items {
            let value = self.read(vm, input, pos, next_depth)?;
            vm.put(t, Value::int(i as i64), value)?;
        }
        for _ in 0..header.keys {
            let key = self.read(vm, input, pos, next_depth)?;
            if key != NIL && !(key.is_num() && key.f().is_nan()) && vm.get(t, key) != NIL {
                return Err(vm.error(wire::ERR_DUPLICATE_KEY));
            }
            let value = self.read(vm, input, pos, next_depth)?;
            vm.set(t, key, value)?;
        }
        Ok(t)
    }
}
