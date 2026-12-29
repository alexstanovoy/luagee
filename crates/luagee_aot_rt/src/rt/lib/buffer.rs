//! LuaJIT's `string.buffer`: growing strings, and its binary form of Lua values.

use luagee_core::fuel;
use luagee_core::wire::{
    self, DEPTH, MAX_INITIAL_HINT, MIN_BUFFER_CAP, TAG_DICT_META, TAG_DICT_STR, TAG_FALSE, TAG_NIL,
    TAG_TRUE, TableHeader, WireError, WireToken, decode_table_after_meta, decode_token,
    encode_dict_ref, encode_number, encode_string_header, encode_table_header, format_bad_concat,
    format_bad_put_value, format_cannot_serialize,
};

use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::facts::DECODED_METAS;
use super::super::num::number;
use super::super::value::{FALSE, NIL, SHORT_MAX, TRUE, Value};
use super::super::{Text, Tm, UserData, Vm};
use super::base::MAX_RESULTS;
use super::{BUFFER, BUFFER_META};

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("new", new),
    ("encode", encode),
    ("decode", decode),
    ("free", free),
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
    /// Borrowed Lua string for zero-copy `buf:set(s)`; `NIL` when in owned mode.
    cow: Value,
    read: usize,
    write: usize,
    /// Deterministic logical owned capacity (always `0` in COW mode; matches interpreter `charged_cap`).
    cap: usize,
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
    pub fn children(&self) -> [Value; 3] {
        [self.strings, self.metas, self.cow]
    }

    /// The bytes it holds besides itself.
    pub(in super::super) fn size(&self) -> isize {
        (size_of::<Buffer>() + self.bytes.capacity()) as isize
    }

    #[inline]
    fn len(&self) -> usize {
        self.write - self.read
    }

    #[inline]
    fn is_cow(&self) -> bool {
        self.cow != NIL
    }

    /// Passes over bytes that were read.
    fn skip(&mut self, count: usize) {
        self.read += count;
        if self.read == self.write && !self.is_cow() {
            self.bytes.clear();
            self.read = 0;
            self.write = 0;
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

    fn buffer_ref(&self, v: Value) -> Option<&Buffer> {
        if !v.is_user() {
            return None;
        }
        match &self.x.users[v.at()].data {
            UserData::Buffer(buffer) => Some(buffer),
            _ => None,
        }
    }

    /// Frees owned backing storage and refunds its capacity in `self.debt`.
    fn buf_free_backing(&mut self, user: Value) {
        if let Some(buffer) = self.buffer(user) {
            let old_cap = buffer.bytes.capacity();
            buffer.bytes = Vec::new();
            buffer.cow = NIL;
            buffer.read = 0;
            buffer.write = 0;
            buffer.cap = 0;
            self.debt -= old_cap as isize;
        }
    }

    /// Ensures `user` is in owned mode with room to append `added` bytes at `write`, matching the interpreter's
    /// deterministic compaction, geometric growth, near-cap fallback, and `buffer_relocate` fuel accounting.
    fn buf_prepare_write(&mut self, user: Value, added: usize) -> R<()> {
        let (live_len, read_pos, write_pos, cur_cap, cow) = {
            let Some(buf) = self.buffer_ref(user) else {
                return Ok(());
            };
            (buf.len(), buf.read, buf.write, buf.cap, buf.cow)
        };
        let is_cow = cow != NIL;
        let max_len = self.longest();
        let required_live = live_len
            .checked_add(added)
            .ok_or_else(|| self.error("string length overflow"))?;
        if required_live > max_len {
            return Err(self.error("string length overflow"));
        }
        if required_live > isize::MAX as usize {
            return Err(self.out_of_memory());
        }

        if !is_cow {
            // Fast path: fits directly at current write cursor.
            if write_pos
                .checked_add(added)
                .is_some_and(|end| end <= cur_cap)
            {
                return Ok(());
            }
            // Compact in-place when unread slack is at least 1/8 of capacity (matches `lj_buf_more2`).
            if required_live <= cur_cap && read_pos >= (cur_cap >> 3) {
                self.pay(fuel::buffer_relocate(live_len))?;
                if let Some(buf) = self.buffer(user) {
                    buf.bytes.copy_within(read_pos..write_pos, 0);
                    buf.bytes.truncate(live_len);
                    buf.read = 0;
                    buf.write = live_len;
                }
                return Ok(());
            }
        }

        // Must allocate or grow into a fresh/larger owned Vec<u8> (also handles COW materialization).
        let target_min = if is_cow || required_live > cur_cap {
            required_live
        } else {
            write_pos.checked_add(added).unwrap_or(max_len).min(max_len)
        };
        let mut new_cap = cur_cap.max(MIN_BUFFER_CAP);
        while new_cap < target_min {
            new_cap = new_cap.saturating_mul(2);
            if new_cap >= max_len {
                new_cap = max_len;
                break;
            }
        }
        new_cap = new_cap
            .min(max_len)
            .min(isize::MAX as usize)
            .max(required_live);

        // Pay fuel for relocating live bytes before allocating.
        self.pay(fuel::buffer_relocate(live_len))?;

        let old_vec_cap = self.buffer_ref(user).map_or(0, |b| b.bytes.capacity());
        let room = self.memory_left();
        let want_delta = new_cap.saturating_sub(old_vec_cap);
        let chosen = if want_delta > room {
            let min_delta = required_live.saturating_sub(old_vec_cap);
            if min_delta > 0 {
                self.admit(min_delta)?;
            }
            required_live
        } else {
            if want_delta > 0 {
                self.admit(want_delta)?;
            }
            new_cap
        };

        let mut next = Vec::new();
        next.reserve_exact(chosen);
        if is_cow {
            let src = self.str_bytes(cow);
            next.extend_from_slice(&src[read_pos..write_pos]);
        } else if let Some(buf) = self.buffer_ref(user) {
            next.extend_from_slice(&buf.bytes[read_pos..write_pos]);
        }
        let new_vec_cap = next.capacity();
        if let Some(buf) = self.buffer(user) {
            buf.bytes = next;
            buf.cow = NIL;
            buf.read = 0;
            buf.write = live_len;
            buf.cap = chosen;
        }
        self.debt += new_vec_cap as isize - old_vec_cap as isize;
        Ok(())
    }

    /// Appends `bytes` to `user`, charging copy fuel and growing/compacting deterministically.
    fn buf_append_bytes(&mut self, user: Value, bytes: &[u8]) -> R<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let copy_fuel = fuel::copy_bytes(bytes.len());
        if copy_fuel > 0 {
            self.pay(copy_fuel)?;
        }
        self.buf_prepare_write(user, bytes.len())?;
        if let Some(buf) = self.buffer(user) {
            buf.bytes.extend_from_slice(bytes);
            buf.write = buf.bytes.len();
        }
        Ok(())
    }

    /// Appends what a buffer has left to read into a scratch `Text`, if `from` is a buffer.
    fn add_unread(&mut self, text: &mut Text, from: Value) -> R<bool> {
        let Some((len, read, write, cow)) = self
            .buffer_ref(from)
            .map(|b| (b.len(), b.read, b.write, b.cow))
        else {
            return Ok(false);
        };
        if len == 0 {
            return Ok(true);
        }
        if cow != NIL {
            let src = self.str_bytes(cow);
            self.add(text, &src[read..write])?;
            return Ok(true);
        }
        let src_text = self.open_text(from);
        let res = self.add(text, &src_text[read..write]);
        self.close_text(from, src_text);
        res?;
        Ok(true)
    }

    /// Takes a buffer's owned backing out of its userdata with zero copy, preserving memory accounting.
    fn open_text(&mut self, user: Value) -> Text {
        let buffer = self.buffer(user);
        let bytes = buffer.map(|buffer| std::mem::take(&mut buffer.bytes));
        self.take_text(bytes.unwrap_or_default())
    }

    /// Puts a buffer's owned backing back.
    fn close_text(&mut self, user: Value, text: Text) {
        let bytes = self.give_text(text);
        if let Some(buffer) = self.buffer(user) {
            buffer.bytes = bytes;
        }
    }

    /// The next `length` unread bytes of a buffer, as a Lua string.
    fn unread_text(&mut self, user: Value, length: usize) -> R<Value> {
        if length == 0 {
            return Ok(Value::short(b""));
        }
        self.check_length(length)?;
        let copy_fuel = fuel::copy_bytes(length);
        if copy_fuel > 0 {
            self.pay(copy_fuel)?;
        }
        let Some((read, cow)) = self.buffer_ref(user).map(|b| (b.read, b.cow)) else {
            return Ok(Value::short(b""));
        };
        if cow != NIL {
            let src = self.str_bytes(cow);
            return Ok(self.str(&src[read..read + length]));
        }
        let text = self.open_text(user);
        let s = self.str(&text[read..read + length]);
        self.close_text(user, text);
        Ok(s)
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
    let mut size = 0usize;
    if sized && vm.arg(a, 0) != NIL {
        size = vm.check_size(a, 0)?;
    }
    if usize::from(sized) < a.n {
        let options = vm.check_table(a, usize::from(sized))?;
        buffer.strings = dictionary(vm, options, "dict", false)?;
        buffer.metas = dictionary(vm, options, "metatable", true)?;
    }
    let hint = size.min(MAX_INITIAL_HINT).min(vm.x.limits.string_length);
    let cap = if hint > 0 {
        hint.max(MIN_BUFFER_CAP).min(vm.x.limits.string_length)
    } else {
        0
    };
    vm.pay(fuel::buffer_new(cap))?;
    if cap > 0 {
        vm.admit(cap)?;
        buffer.bytes.reserve_exact(cap);
        buffer.cap = cap;
    }
    let held = buffer.size().unsigned_abs();
    let user = vm.new_user(
        BUFFER_META.at() as u32,
        UserData::Buffer(Box::new(buffer)),
        held,
    )?;
    vm.ret(a, &[user])
}

fn free(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    vm.buf_free_backing(user);
    vm.ret(a, &[user])
}

fn reset(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    if buffer.is_cow() {
        buffer.cow = NIL;
        buffer.cap = 0;
    } else {
        buffer.bytes.clear();
    }
    buffer.read = 0;
    buffer.write = 0;
    vm.ret(a, &[user])
}

fn skip(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_buffer(a, 0)?;
    let n = vm.check_size(a, 1)?;
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let len = buffer.len();
    if n < len {
        buffer.read += n;
    } else if buffer.is_cow() {
        buffer.read = buffer.write;
    } else {
        buffer.bytes.clear();
        buffer.read = 0;
        buffer.write = 0;
    }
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
    let len = vm.str_len(given);
    let copy_fuel = fuel::copy_bytes(len);
    if copy_fuel > 0 {
        vm.pay(copy_fuel)?;
    }
    vm.buf_free_backing(user);
    let (_, buffer) = vm.check_buffer(a, 0)?;
    buffer.cow = given;
    buffer.read = 0;
    buffer.write = len;
    buffer.cap = 0;
    vm.ret(a, &[user])
}

impl Vm {
    /// `buffer:put(value)`.
    #[inline]
    pub fn buffer_put(&mut self, user: Value, value: Value) -> R<Value> {
        self.check_c_depth()?;
        if value.is_str() && self.put_string(user, value)? {
            return Ok(user);
        }
        // A `__tostring` may run.
        self.with_c(|vm| vm.holding(&[user, value], |vm, base| put(vm, NIL, Args { base, n: 2 })))?;
        Ok(user)
    }

    /// Appends a string to a buffer that already has owned room for it.
    fn put_string(&mut self, user: Value, s: Value) -> R<bool> {
        let added = self.str_len(s);
        if added == 0 {
            if self.buffer_ref(user).is_some() {
                self.pay(1_u64)?;
                return Ok(true);
            }
            return Ok(false);
        }
        let small = self.longest_unasked();
        let can_take = self
            .x
            .users
            .get(user.at())
            .filter(|_| user.is_user())
            .and_then(|u| match &u.data {
                UserData::Buffer(b) if !b.is_cow() => {
                    Some(added <= b.cap.min(small).saturating_sub(b.write))
                }
                _ => None,
            })
            .unwrap_or(false);
        if !can_take {
            return Ok(false);
        }
        self.pay(1 + fuel::copy_bytes(added))?;
        let scratch = s.short_bytes().0;
        let text = if s.is_short() {
            &scratch[..s.short_bytes().1]
        } else {
            self.strs[s.at()].bytes()
        };
        if let Some(UserData::Buffer(buffer)) = self.x.users.get_mut(user.at()).map(|u| &mut u.data)
        {
            buffer.bytes.extend_from_slice(text);
            buffer.write = buffer.bytes.len();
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
        let given = vm.native_invoke(handler, &[value])?;
        if given == user {
            return Err(vm.arg_error(i, wire::ERR_PUT_SELF));
        }
        if !vm.put_plain(user, given)? {
            return Err(vm.arg_error(i, format_bad_put_value(given.type_name())));
        }
    }
    vm.ret(a, &[user])
}

impl Vm {
    /// Appends a string, a number's text, or what another buffer has left to read; false for any other value.
    fn put_plain(&mut self, user: Value, value: Value) -> R<bool> {
        if value.is_str() {
            let src = self.str_bytes(value);
            self.buf_append_bytes(user, &src)?;
            return Ok(true);
        }
        if value.is_num() {
            let n = value.f();
            let mut tmp = [0u8; 24];
            if let Some(digits) = number::format_int_bytes(n, &mut tmp) {
                self.buf_append_bytes(user, digits)?;
            } else {
                let fmt_cost = number::default_format_fuel(n);
                if fmt_cost > 0 {
                    self.pay(fmt_cost)?;
                }
                let formatted = number::format(n);
                self.buf_append_bytes(user, formatted.as_bytes())?;
            }
            return Ok(true);
        }
        let Some((other_len, other_read, other_write, other_cow)) = self
            .buffer_ref(value)
            .map(|b| (b.len(), b.read, b.write, b.cow))
        else {
            return Ok(false);
        };
        if other_len == 0 {
            return Ok(true);
        }
        if other_cow != NIL {
            let src = self.str_bytes(other_cow);
            self.buf_append_bytes(user, &src[other_read..other_write])?;
            return Ok(true);
        }
        let copy_fuel = fuel::copy_bytes(other_len);
        if copy_fuel > 0 {
            self.pay(copy_fuel)?;
        }
        self.buf_prepare_write(user, other_len)?;
        let mut chunk = [0u8; 4096];
        let mut copied = 0;
        while copied < other_len {
            let take = (other_len - copied).min(chunk.len());
            if let Some(src) = self.buffer_ref(value) {
                chunk[..take]
                    .copy_from_slice(&src.bytes[other_read + copied..other_read + copied + take]);
            }
            if let Some(dst) = self.buffer(user) {
                dst.bytes.extend_from_slice(&chunk[..take]);
                dst.write = dst.bytes.len();
            }
            copied += take;
        }
        Ok(true)
    }
}

fn putf(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, _) = vm.check_buffer(a, 0)?;
    vm.with_text(|vm, text| {
        super::string::format_into(vm, a, 1, text)?;
        vm.buf_append_bytes(user, text)
    })?;
    vm.ret(a, &[user])
}

fn get(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.check_buffer(a, 0)?;
    let count = a.n.max(2) - 1;
    if count >= MAX_RESULTS {
        return Err(vm.error(wire::ERR_TOO_MANY_RESULTS));
    }
    if a.n <= 1 {
        let (user, buffer) = vm.check_buffer(a, 0)?;
        let len = buffer.len();
        let text = vm.unread_text(user, len)?;
        let (_, buffer) = vm.check_buffer(a, 0)?;
        buffer.skip(len);
        return vm.ret(a, &[text]);
    }
    for i in 0..count {
        vm.pay(1_u64)?;
        let wanted = match vm.arg(a, i + 1) {
            NIL => usize::MAX,
            _ => vm.check_size(a, i + 1)?,
        };
        // The buffer itself is argument 0, which the first result replaces: it is taken from there last.
        let (user, buffer) = vm.check_buffer(a, 0)?;
        let taken = wanted.min(buffer.len());
        let text = vm.unread_text(user, taken)?;
        let (_, buffer) = vm.check_buffer(a, 0)?;
        buffer.read += taken;
        vm.stack[a.base + i + 1] = text;
    }
    let (_, buffer) = vm.check_buffer(a, 0)?;
    if buffer.read == buffer.write && !buffer.is_cow() {
        buffer.bytes.clear();
        buffer.read = 0;
        buffer.write = 0;
    }
    vm.stack.copy_within(a.base + 1..a.base + 1 + count, a.base);
    Ok(count)
}

fn tostring(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let length = buffer.len();
    let text = vm.unread_text(user, length)?;
    vm.ret(a, &[text])
}

fn len(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let len = vm.check_buffer(a, 0)?.1.len();
    vm.ret(a, &[Value::int(len as i64)])
}

fn concat(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let operands = [vm.arg(a, 0), vm.arg(a, 1)];
    let mut others = operands.into_iter();
    let other = others.find(|v| !v.is_str() && !v.is_num() && vm.buffer_ref(*v).is_none());
    if let Some(other) = other {
        let handler = vm.metamethod(other, Tm::Concat);
        if handler == NIL {
            return Err(vm.error(format_bad_concat(other.type_name())));
        }
        let joined = vm.native_invoke(handler, &operands)?;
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

trait EncodeSink {
    fn write_bytes(&mut self, vm: &mut Vm, bytes: &[u8]) -> R<()>;
}

struct TextSink<'a>(&'a mut Text);

impl EncodeSink for TextSink<'_> {
    fn write_bytes(&mut self, vm: &mut Vm, bytes: &[u8]) -> R<()> {
        vm.add(self.0, bytes)
    }
}

struct BufferSink {
    user: Value,
}

impl EncodeSink for BufferSink {
    fn write_bytes(&mut self, vm: &mut Vm, bytes: &[u8]) -> R<()> {
        vm.buf_append_bytes(self.user, bytes)
    }
}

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
    let text = vm.built(|vm, out| {
        let mut sink = TextSink(out);
        PLAIN.write(vm, &mut sink, value, DEPTH)
    })?;
    vm.ret(a, &[text])
}

fn encode_into(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let codec = buffer.codec();
    let saved_len = buffer.len();
    let value = vm.check_any(a, 1)?;
    let mut sink = BufferSink { user };
    if let Err(err) = codec.write(vm, &mut sink, value, DEPTH) {
        if let Some(buf) = vm.buffer(user) {
            let target_write = buf.read + saved_len;
            if !buf.is_cow() {
                buf.bytes.truncate(target_write);
            }
            buf.write = target_write;
        }
        return Err(err);
    }
    vm.ret(a, &[user])
}

fn decode(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let given = check_strict_str(vm, a, 0)?;
    let input = vm.str_bytes(given);
    let mut pos = 0;
    let value = vm.making(|vm| PLAIN.read(vm, &input, &mut pos, DEPTH))?;
    if pos != input.len() {
        return Err(vm.error(wire::ERR_LEFT_OVER_DATA));
    }
    vm.ret(a, &[value])
}

fn decode_from(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (user, buffer) = vm.check_buffer(a, 0)?;
    let codec = buffer.codec();
    let (read, write, cow) = (buffer.read, buffer.write, buffer.cow);
    let (value, taken) = if cow != NIL {
        let input = vm.str_bytes(cow);
        let mut pos = 0;
        let value = vm.making(|vm| codec.read(vm, &input[read..write], &mut pos, DEPTH))?;
        (value, pos)
    } else {
        let text = vm.open_text(user);
        let mut pos = 0;
        let decoded = vm.making(|vm| codec.read(vm, &text[read..write], &mut pos, DEPTH));
        vm.close_text(user, text);
        (decoded?, pos)
    };
    let (_, buffer) = vm.check_buffer(a, 0)?;
    buffer.skip(taken);
    vm.ret(a, &[value])
}

impl Codec {
    /// Appends a value's form. A table met again is written again, so a text may be far longer than what is in memory:
    /// whatever is added asks first.
    fn write(&self, vm: &mut Vm, out: &mut impl EncodeSink, value: Value, depth: u32) -> R<()> {
        vm.pay(1_u64)?;
        match value {
            NIL => out.write_bytes(vm, &[TAG_NIL as u8]),
            FALSE => out.write_bytes(vm, &[TAG_FALSE as u8]),
            TRUE => out.write_bytes(vm, &[TAG_TRUE as u8]),
            _ if value.is_num() => out.write_bytes(vm, &encode_number(value.f())),
            _ if value.is_str() => {
                let data = vm.str_bytes(value);
                let (hdr, count) = encode_string_header(data.len())
                    .ok_or_else(|| vm.error("string length overflow"))?;
                out.write_bytes(vm, &hdr[..count])?;
                out.write_bytes(vm, &data)
            }
            _ if value.is_table() => self.write_table(vm, out, value, depth),
            _ => Err(vm.error(format_cannot_serialize(value.type_name()))),
        }
    }

    fn write_table(&self, vm: &mut Vm, out: &mut impl EncodeSink, t: Value, depth: u32) -> R<()> {
        if depth == 0 {
            return Err(vm.error(wire::ERR_TOO_DEEP));
        }
        let (end, keys) = vm.shape(t)?;
        let meta = vm.t(t).meta;
        if self.metas != NIL && meta != 0 {
            let index = vm.get(self.metas, Value::table(meta));
            if index != NIL {
                let (bytes, count) = encode_dict_ref(TAG_DICT_META, index.i() as u32);
                out.write_bytes(vm, &bytes[..count])?;
            }
        }
        let (hdr, hdr_len) =
            encode_table_header(end, keys).ok_or_else(|| vm.error("string length overflow"))?;
        out.write_bytes(vm, &hdr[..hdr_len])?;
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
        out: &mut impl EncodeSink,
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
            out.write_bytes(vm, &bytes[..count])?;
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
            if key == NIL {
                return Err(vm.error(wire::ERR_NIL_KEY));
            }
            if key.is_num() && key.f().is_nan() {
                return Err(vm.error(wire::ERR_NAN_KEY));
            }
            if vm.get(t, key) != NIL {
                return Err(vm.error(wire::ERR_DUPLICATE_KEY));
            }
            let value = self.read(vm, input, pos, next_depth)?;
            vm.set(t, key, value)?;
        }
        Ok(t)
    }
}
