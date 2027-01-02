//! LuaJIT's `string.buffer`: growing strings, and its binary form of Lua values.

use luagee_core::buffer::{
    BufVal, BufferBacking, BufferCore, BufferError, BufferHost, BufferMeta, EncodeShape,
    ValueClass, choose_grow_cap,
};
use luagee_core::fuel;
use luagee_core::wire::TableHeader;

use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::facts::DECODED_METAS;
use super::super::value::{FALSE, NIL, SHORT_MAX, TRUE, Value};
use super::super::{Text, Tm, UserData, Vm};
use super::{BUFFER, BUFFER_META};

/// Private marker keeping `impl BufferHost<BufTag> for Vm` crate-internal.
struct BufTag;

macro_rules! op {
    ($name:literal, $f:ident) => {
        ($name, |vm, _, a| vm.$f(a))
    };
}

pub const FUNCTIONS: &[(&str, Entry)] = &[
    op!("new", op_new),
    op!("encode", op_encode),
    op!("decode", op_decode),
    op!("free", op_free),
    op!("reset", op_reset),
    op!("skip", op_skip),
    op!("set", op_set),
    ("put", put),
    ("putf", putf),
    op!("get", op_get),
    op!("tostring", op_tostring),
    op!("encode ", op_encode_into),
    op!("decode ", op_decode_from),
    op!("__len", op_len),
    op!("__concat", op_concat),
];

/// The first functions belong to the module, the rest to buffers.
const MODULE: usize = 3;

#[derive(Default)]
pub struct Buffer {
    core: BufferCore<Value>,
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
        let cow = match self.core.backing {
            BufferBacking::Cow(s) => s,
            BufferBacking::Owned(_) => NIL,
        };
        [self.strings, self.metas, cow]
    }
    pub(in super::super) fn size(&self) -> isize {
        (size_of::<Buffer>() + self.core.owned_capacity()) as isize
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

fn put(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.op_put(a)
}

fn putf(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let user = vm.check_buffer(a, 0)?;
    vm.with_text(|vm, text| {
        super::string::format_into(vm, a, 1, text)?;
        vm.append_bytes(user, text)
    })?;
    vm.ret(a, &[user])
}

impl Vm {
    #[inline]
    fn buffer(&mut self, v: Value) -> Option<&mut Buffer> {
        if !v.is_user() {
            return None;
        }
        match &mut self.x.users[v.at()].data {
            UserData::Buffer(buffer) => Some(buffer),
            _ => None,
        }
    }

    #[inline]
    fn buffer_ref(&self, v: Value) -> Option<&Buffer> {
        if !v.is_user() {
            return None;
        }
        match &self.x.users[v.at()].data {
            UserData::Buffer(buffer) => Some(buffer),
            _ => None,
        }
    }

    fn open_text(&mut self, user: Value) -> Text {
        let bytes = self
            .buffer(user)
            .and_then(|buffer| match &mut buffer.core.backing {
                BufferBacking::Owned(vec) => Some(std::mem::take(vec)),
                BufferBacking::Cow(_) => None,
            });
        self.take_text(bytes.unwrap_or_default())
    }

    fn close_text(&mut self, user: Value, text: Text) {
        let bytes = self.give_text(text);
        if let Some(buffer) = self.buffer(user)
            && let BufferBacking::Owned(vec) = &mut buffer.core.backing
        {
            *vec = bytes;
        }
    }

    #[inline]
    pub fn buffer_put(&mut self, user: Value, value: Value) -> R<Value> {
        self.check_c_depth()?;
        if value.is_str() && self.put_string(user, value)? {
            return Ok(user);
        }
        self.with_c(|vm| vm.holding(&[user, value], |vm, base| put(vm, NIL, Args { base, n: 2 })))?;
        Ok(user)
    }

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
                UserData::Buffer(b) if !b.core.is_cow() => {
                    Some(added <= b.core.cap.min(small).saturating_sub(b.core.write))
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
            buffer.core.append_reserved(text);
        }
        Ok(true)
    }
}

impl BufferHost<BufTag> for Vm {
    type Args = Args;
    type Val = Value;
    type Buf = Value;
    type Str = Value;
    type Table = Value;
    type Cow = Value;
    type Scratch = Text;
    type Error = Thrown;

    #[inline(always)]
    fn arg_count(&self, a: Args) -> usize {
        a.n
    }
    #[inline(always)]
    fn arg(&mut self, a: Args, i: usize) -> R<Value> {
        Ok(Vm::arg(self, a, i))
    }
    #[inline(always)]
    fn as_buffer(&self, v: Value) -> Option<Value> {
        self.buffer_ref(v).map(|_| v)
    }
    #[inline(always)]
    fn classify(&self, v: Value) -> ValueClass<Value, Value, Value> {
        match v {
            NIL => ValueClass::Nil,
            FALSE => ValueClass::Bool(false),
            TRUE => ValueClass::Bool(true),
            _ if v.is_num() => ValueClass::Number(v.f()),
            _ if v.is_str() => ValueClass::String(v),
            _ if v.is_table() => ValueClass::Table(v),
            _ if self.buffer_ref(v).is_some() => ValueClass::Buffer(v),
            _ => ValueClass::Other,
        }
    }
    #[inline(always)]
    fn is_nil(&self, v: Value) -> bool {
        v == NIL
    }
    #[cold]
    fn type_name(&self, v: Value) -> &'static str {
        v.type_name()
    }
    #[cold]
    #[inline(never)]
    fn fail(&mut self, err: BufferError) -> Thrown {
        match err {
            BufferError::Msg(msg) => self.error(msg.as_bytes()),
            BufferError::StringOverflow(_) => self.error("string length overflow"),
            BufferError::Memory => self.out_of_memory(),
        }
    }
    #[cold]
    fn fail_arg(&mut self, _a: Args, index: usize, msg: &str) -> Thrown {
        self.arg_error(index, msg)
    }
    #[cold]
    fn fail_arg_type(&mut self, a: Args, index: usize, expected: &'static str) -> Thrown {
        self.type_error(a, index, expected)
    }
    #[inline(always)]
    fn max_string_len(&self) -> usize {
        self.longest()
    }
    #[inline(always)]
    fn pay(&mut self, amount: u64) -> R<()> {
        Vm::pay(self, amount)
    }
    #[inline(always)]
    fn core(&self, id: Value) -> &BufferCore<Value> {
        &self.buffer_ref(id).expect("verified buffer").core
    }
    #[inline(always)]
    fn core_mut(&mut self, id: Value) -> &mut BufferCore<Value> {
        &mut self.buffer(id).expect("verified buffer").core
    }
    #[inline(always)]
    fn dicts(&self, id: Value) -> (Option<Value>, Option<Value>) {
        let buf = self.buffer_ref(id).expect("verified buffer");
        (
            (buf.strings != NIL).then_some(buf.strings),
            (buf.metas != NIL).then_some(buf.metas),
        )
    }

    fn new_buffer(
        &mut self,
        _a: Args,
        cap: usize,
        dict_str: Option<Value>,
        dict_mt: Option<Value>,
    ) -> R<Value> {
        let mut buffer = Buffer {
            core: BufferCore::new(),
            strings: dict_str.unwrap_or(NIL),
            metas: dict_mt.unwrap_or(NIL),
        };
        if cap > 0 {
            self.admit(cap)?;
            let mut bytes = Vec::new();
            bytes.reserve_exact(cap);
            buffer.core.install_grown(bytes, cap);
        }
        let held = buffer.size().unsigned_abs();
        self.new_user(
            BUFFER_META.at() as u32,
            UserData::Buffer(Box::new(buffer)),
            held,
        )
    }

    fn free_backing(&mut self, id: Value) -> R<()> {
        if let Some(buffer) = self.buffer(id) {
            let old_cap = buffer.core.free();
            self.debt -= old_cap as isize;
            self.x.opaque_userdata_bytes -= old_cap as isize;
        }
        Ok(())
    }

    fn set_cow(&mut self, id: Value, s: Value, len: usize) -> R<()> {
        if let Some(buffer) = self.buffer(id) {
            buffer.core.set_cow(s, len);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn grow_backing(&mut self, id: Value, required_live: usize, target_cap: usize) -> R<()> {
        let core = &self.buffer_ref(id).expect("verified buffer").core;
        let (read_pos, write_pos, old_vec_cap) = (core.read, core.write, core.owned_capacity());
        let cow = match core.backing {
            BufferBacking::Cow(s) => Some(s),
            BufferBacking::Owned(_) => None,
        };
        let chosen = choose_grow_cap(old_vec_cap, required_live, target_cap, self.memory_left())
            .unwrap_or(required_live);
        let delta = chosen.saturating_sub(old_vec_cap);
        if delta > 0 {
            self.admit(delta)?;
        }
        let mut next = Vec::new();
        next.reserve_exact(chosen);
        if let Some(cow_val) = cow {
            let src = self.str_bytes(cow_val);
            next.extend_from_slice(&src[read_pos..write_pos]);
        } else if let Some(buf) = self.buffer_ref(id)
            && let BufferBacking::Owned(old) = &buf.core.backing
        {
            next.extend_from_slice(&old[read_pos..write_pos]);
        }
        let new_vec_cap = next.capacity();
        if let Some(buf) = self.buffer(id) {
            buf.core.install_grown(next, chosen);
        }
        let delta_cap = new_vec_cap as isize - old_vec_cap as isize;
        self.debt += delta_cap;
        self.x.opaque_userdata_bytes += delta_cap;
        Ok(())
    }

    #[inline(always)]
    fn with_readable<Res>(
        &mut self,
        id: Value,
        offset: usize,
        len: usize,
        f: impl FnOnce(&mut Self, &[u8]) -> Res,
    ) -> Res {
        let core = &self.buffer_ref(id).expect("verified buffer").core;
        let read = core.read;
        if let BufferBacking::Cow(cow_val) = core.backing {
            let src = self.str_bytes(cow_val);
            return f(self, &src[read + offset..read + offset + len]);
        }
        let text = self.open_text(id);
        let res = f(self, &text[read + offset..read + offset + len]);
        self.close_text(id, text);
        res
    }

    #[inline(always)]
    fn make_val(&self, v: BufVal<Value, Value>) -> Value {
        match v {
            BufVal::Nil => NIL,
            BufVal::Bool(b) => Value::bool(b),
            BufVal::Number(n) => Value::canonical_num(n),
            BufVal::Int(i) => Value::int(i),
            BufVal::Buf(id) | BufVal::Table(id) => id,
        }
    }
    #[inline(always)]
    fn make_string(&mut self, bytes: &[u8], wire: bool) -> R<Value> {
        if bytes.is_empty() && !wire {
            return Ok(Value::short(b""));
        }
        self.check_length(bytes.len())?;
        let copy_fuel = fuel::copy_bytes(bytes.len());
        if copy_fuel > 0 {
            Vm::pay(self, copy_fuel)?;
        }
        if wire && bytes.len() > SHORT_MAX {
            // Nothing is collected until decoding finishes, so enforce the memory ceiling per heap string.
            self.check_ceiling()?;
        }
        Ok(self.str(bytes))
    }
    #[inline(always)]
    fn str_len(&self, s: Value) -> usize {
        Vm::str_len(self, s)
    }
    #[inline(always)]
    fn with_str_bytes<Res>(&mut self, s: Value, f: impl FnOnce(&mut Self, &[u8]) -> Res) -> Res {
        let data = self.str_bytes(s);
        f(self, &data)
    }
    fn call_meta(&mut self, kind: BufferMeta, receiver: Value, args: &[Value]) -> R<Option<Value>> {
        let tm = match kind {
            BufferMeta::ToString => Tm::ToString,
            BufferMeta::Concat => Tm::Concat,
        };
        let handler = self.metamethod(receiver, tm);
        if handler == NIL {
            return Ok(None);
        }
        self.native_invoke(handler, args).map(Some)
    }
    #[inline(always)]
    fn with_scratch_to_string(
        &mut self,
        f: impl FnOnce(&mut Self, &mut Text) -> R<()>,
    ) -> R<Value> {
        self.built(f)
    }
    #[inline(always)]
    fn scratch_write(&mut self, out: &mut Text, bytes: &[u8]) -> R<()> {
        self.add(out, bytes)
    }
    #[inline(always)]
    fn scratch_write_value(&mut self, out: &mut Text, val: Value) -> R<()> {
        let _ = self.add_value(out, val)?;
        Ok(())
    }
    #[inline]
    fn get_field(&mut self, t: Value, name: &str) -> R<Value> {
        Ok(Vm::get_field(self, t, name))
    }
    #[inline(always)]
    fn table_border(&self, t: Value) -> usize {
        self.t(t).border() as usize
    }
    #[inline(always)]
    fn table_get(&self, t: Value, key: Value) -> Value {
        self.get(t, key)
    }
    fn alloc_dict_table(&mut self, _len: usize) -> R<Value> {
        self.table_with(0, 0)
    }
    #[inline]
    fn on_dict_meta(&mut self, val: Value) -> R<()> {
        // Decoded tables may receive this metatable from here on.
        self.stray_special(DECODED_METAS, val)
    }
    #[inline(always)]
    fn table_set(&mut self, t: Value, key: Value, val: Value) -> R<()> {
        self.put(t, key, val)
    }
    #[inline(always)]
    fn table_encode_shape(&mut self, t: Value) -> R<EncodeShape<Value>> {
        let (end, keys) = self.shape(t)?;
        let meta = self.t(t).meta;
        Ok((end, keys, (meta != 0).then(|| Value::table(meta))))
    }
    #[inline(always)]
    fn table_array_elem(&self, t: Value, index: usize) -> Value {
        self.t(t).arr[index]
    }
    #[inline(always)]
    fn for_each_hash_entry(
        &mut self,
        t: Value,
        mut f: impl FnMut(&mut Self, Value, Value) -> R<()>,
    ) -> R<()> {
        if self.t(t).has_slots() {
            for (key, value) in self.ordered_entries(t) {
                if value != NIL {
                    f(self, key, value)?;
                }
            }
        } else {
            for i in 0..self.t(t).entries().len() {
                let entry = self.t(t).entries()[i];
                if entry.value != NIL {
                    f(self, entry.key, entry.value)?;
                }
            }
        }
        Ok(())
    }
    #[inline(always)]
    fn alloc_decoded_table(&mut self, header: TableHeader, mt: Option<Value>) -> R<Value> {
        Vm::pay(self, fuel::table_new(header.alloc_array, header.alloc_hash))?;
        let t = self.table_made(header.alloc_array, header.alloc_hash)?;
        if let Some(meta) = mt
            && meta.is_table()
        {
            self.set_any_meta(t, meta)?;
        }
        Ok(t)
    }
    #[inline(always)]
    fn finish_decode(&mut self) {
        self.x.maker = 0;
    }
    #[inline(always)]
    fn ret_one(&mut self, a: Args, val: Value) -> R<usize> {
        self.ret(a, &[val])
    }
    #[inline(always)]
    fn push_get_result(&mut self, a: Args, idx: usize, val: Value) -> R<()> {
        // Write results one slot up so the first result does not overwrite the buffer in slot 0.
        self.stack[a.base + idx + 1] = val;
        Ok(())
    }
    #[inline(always)]
    fn finish_get_results(&mut self, a: Args, count: usize) -> R<usize> {
        self.stack
            .copy_within(a.base + 1..a.base + 1 + count, a.base);
        Ok(count)
    }
}
