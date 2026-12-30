//! Shared `string.buffer` storage (`BufferCore`), library operations (`BufferHost`), and LuaJIT 2.1 wire codec.

use std::borrow::Cow;

use crate::base::MAX_RESULTS;
use crate::wire::{
    self, DEPTH, MAX_INITIAL_HINT, MIN_BUFFER_CAP, TAG_DICT_META, TAG_DICT_STR, TAG_FALSE, TAG_NIL,
    TAG_TRUE, TableHeader, WireError, WireToken, decode_table_after_meta, decode_token,
    encode_dict_ref, encode_number, encode_string_header, encode_table_header, format_bad_concat,
    format_bad_put_value, format_cannot_serialize,
};
use crate::{fuel, number};

#[derive(Debug)]
pub enum BufferBacking<C> {
    Owned(Vec<u8>),
    Cow(C),
}

impl<C> Default for BufferBacking<C> {
    #[inline]
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritePlan {
    Fits,
    Compact {
        live_len: usize,
    },
    Grow {
        live_len: usize,
        required_live: usize,
        target_cap: usize,
    },
}

#[inline]
#[must_use]
pub fn initial_capacity(size: usize, max_len: usize) -> usize {
    let hint = size.min(MAX_INITIAL_HINT).min(max_len);
    if hint == 0 {
        0
    } else {
        hint.max(MIN_BUFFER_CAP).min(max_len)
    }
}

/// Picks `target_cap` when it fits within `room`, falling back to exact `required_live` near the memory limit.
#[inline]
#[must_use]
pub const fn choose_grow_cap(
    cur_cap: usize,
    required_live: usize,
    target_cap: usize,
    room: usize,
) -> Option<usize> {
    if target_cap.saturating_sub(cur_cap) > room {
        if required_live.saturating_sub(cur_cap) > room {
            None
        } else {
            Some(required_live)
        }
    } else {
        Some(target_cap)
    }
}

/// Core read/write/COW cursor state shared by `luagee` and `luagee_aot_rt`.
#[derive(Debug)]
pub struct BufferCore<C> {
    pub backing: BufferBacking<C>,
    pub read: usize,
    pub write: usize,
    /// Deterministic logical capacity (always `0` in `Cow` mode), not `Vec::capacity()`.
    pub cap: usize,
}

impl<C> Default for BufferCore<C> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<C> BufferCore<C> {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            backing: BufferBacking::Owned(Vec::new()),
            read: 0,
            write: 0,
            cap: 0,
        }
    }
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.write - self.read
    }
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.read == self.write
    }
    #[inline]
    #[must_use]
    pub const fn is_cow(&self) -> bool {
        matches!(self.backing, BufferBacking::Cow(_))
    }
    #[inline]
    #[must_use]
    pub fn owned_capacity(&self) -> usize {
        match &self.backing {
            BufferBacking::Owned(v) => v.capacity(),
            BufferBacking::Cow(_) => 0,
        }
    }
    #[inline]
    pub fn reset(&mut self) {
        match &mut self.backing {
            BufferBacking::Owned(vec) => vec.clear(),
            BufferBacking::Cow(_) => {
                self.backing = BufferBacking::Owned(Vec::new());
                self.cap = 0;
            }
        }
        (self.read, self.write) = (0, 0);
    }
    #[inline]
    pub fn free(&mut self) -> usize {
        let old_cap = self.owned_capacity();
        self.backing = BufferBacking::Owned(Vec::new());
        (self.read, self.write, self.cap) = (0, 0, 0);
        old_cap
    }
    #[inline]
    pub fn skip(&mut self, n: usize) {
        if n < self.len() {
            self.read += n;
        } else if self.is_cow() {
            self.read = self.write;
        } else {
            if let BufferBacking::Owned(vec) = &mut self.backing {
                vec.clear();
            }
            (self.read, self.write) = (0, 0);
        }
    }
    #[inline]
    pub fn clear_if_drained(&mut self) {
        if self.read == self.write
            && let BufferBacking::Owned(vec) = &mut self.backing
        {
            vec.clear();
            (self.read, self.write) = (0, 0);
        }
    }
    #[inline]
    pub fn advance_read(&mut self, taken: usize) {
        self.read += taken;
        self.clear_if_drained();
    }
    #[inline]
    pub fn set_cow(&mut self, cow: C, len: usize) {
        self.backing = BufferBacking::Cow(cow);
        (self.read, self.write, self.cap) = (0, len, 0);
    }
    #[inline]
    pub fn truncate_to_len(&mut self, saved_len: usize) {
        let target = self.read + saved_len;
        if let BufferBacking::Owned(vec) = &mut self.backing {
            vec.truncate(target);
        }
        self.write = target;
    }
    #[inline(always)]
    pub fn try_append_fast(&mut self, bytes: &[u8], max_len: usize) -> bool {
        if let BufferBacking::Owned(vec) = &mut self.backing
            && let Some(end) = self.write.checked_add(bytes.len())
            && end <= self.cap
            && end - self.read <= max_len
        {
            vec.extend_from_slice(bytes);
            self.write = vec.len();
            return true;
        }
        false
    }
    #[inline]
    pub fn append_reserved(&mut self, bytes: &[u8]) {
        let BufferBacking::Owned(vec) = &mut self.backing else {
            unreachable!("append_reserved requires Owned backing")
        };
        vec.extend_from_slice(bytes);
        self.write = vec.len();
    }
    #[inline]
    pub fn compact_in_place(&mut self) {
        let live_len = self.len();
        if let BufferBacking::Owned(vec) = &mut self.backing {
            vec.copy_within(self.read..self.write, 0);
            vec.truncate(live_len);
        }
        (self.read, self.write) = (0, live_len);
    }
    #[inline]
    pub fn install_grown(&mut self, next: Vec<u8>, chosen_cap: usize) {
        let live_len = next.len();
        self.backing = BufferBacking::Owned(next);
        (self.read, self.write, self.cap) = (0, live_len, chosen_cap);
    }
    #[inline]
    pub fn plan_write(&self, added: usize, max_len: usize) -> Result<WritePlan, BufferError> {
        let live_len = self.len();
        let required_live = live_len
            .checked_add(added)
            .ok_or(BufferError::StringOverflow(None))?;
        if required_live > max_len {
            return Err(BufferError::StringOverflow(Some(required_live)));
        }
        if required_live > isize::MAX as usize {
            return Err(BufferError::Memory);
        }
        let is_cow = self.is_cow();
        if !is_cow {
            if self
                .write
                .checked_add(added)
                .is_some_and(|end| end <= self.cap)
            {
                return Ok(WritePlan::Fits);
            }
            // Compact in-place when unread slack is at least 1/8 of capacity (matches `lj_buf_more2`).
            if required_live <= self.cap && self.read >= (self.cap >> 3) {
                return Ok(WritePlan::Compact { live_len });
            }
        }
        let target_min = if is_cow || required_live > self.cap {
            required_live
        } else {
            // Slack was < 1/8 of cap; grow past `write + added` to avoid repeated O(n^2) compaction.
            self.write
                .checked_add(added)
                .unwrap_or(max_len)
                .min(max_len)
        };
        let mut target_cap = self.cap.max(MIN_BUFFER_CAP);
        while target_cap < target_min {
            target_cap = target_cap.saturating_mul(2);
            if target_cap >= max_len {
                target_cap = max_len;
                break;
            }
        }
        target_cap = target_cap
            .min(max_len)
            .min(isize::MAX as usize)
            .max(required_live);
        Ok(WritePlan::Grow {
            live_len,
            required_live,
            target_cap,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ValueClass<S, T, B> {
    Nil,
    Bool(bool),
    Number(f64),
    String(S),
    Table(T),
    Buffer(B),
    Other,
}

#[derive(Clone, Copy, Debug)]
pub enum BufVal<B, T> {
    Nil,
    Bool(bool),
    Number(f64),
    Int(i64),
    Buf(B),
    Table(T),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferMeta {
    ToString,
    Concat,
}

pub type EncodeShape<T> = (usize, usize, Option<T>);

#[derive(Debug, PartialEq, Eq)]
pub enum BufferError {
    Msg(Cow<'static, str>),
    StringOverflow(Option<usize>),
    Memory,
}

pub trait WriteSink<Tag, H: BufferHost<Tag>> {
    fn write_bytes(&mut self, host: &mut H, bytes: &[u8]) -> Result<(), H::Error>;
    #[inline(always)]
    fn write_byte(&mut self, host: &mut H, byte: u8) -> Result<(), H::Error> {
        self.write_bytes(host, &[byte])
    }
}

struct ScratchSink<'a, Tag, H: BufferHost<Tag>>(&'a mut H::Scratch);
impl<Tag, H: BufferHost<Tag>> WriteSink<Tag, H> for ScratchSink<'_, Tag, H> {
    #[inline(always)]
    fn write_bytes(&mut self, host: &mut H, bytes: &[u8]) -> Result<(), H::Error> {
        host.scratch_write(self.0, bytes)
    }
    #[inline(always)]
    fn write_byte(&mut self, host: &mut H, byte: u8) -> Result<(), H::Error> {
        host.scratch_write_byte(self.0, byte)
    }
}

struct BufferSink<B>(B);
impl<Tag, H: BufferHost<Tag>> WriteSink<Tag, H> for BufferSink<H::Buf> {
    #[inline(always)]
    fn write_bytes(&mut self, host: &mut H, bytes: &[u8]) -> Result<(), H::Error> {
        host.append_bytes(self.0, bytes)
    }
}

/// Zero-overhead host adapter implemented directly on each engine's VM via a private marker `Tag`.
pub trait BufferHost<Tag = ()>: Sized {
    type Args: Copy;
    type Val: Copy;
    type Buf: Copy + Eq;
    type Str: Copy;
    type Table: Copy;
    type Cow;
    type Scratch;
    type Error;

    fn arg_count(&self, a: Self::Args) -> usize;
    fn arg(&mut self, a: Self::Args, i: usize) -> Result<Self::Val, Self::Error>;
    fn as_buffer(&self, v: Self::Val) -> Option<Self::Buf>;
    fn classify(&self, v: Self::Val) -> ValueClass<Self::Str, Self::Table, Self::Buf>;
    #[inline(always)]
    fn is_nil(&self, v: Self::Val) -> bool {
        matches!(self.classify(v), ValueClass::Nil)
    }
    fn type_name(&self, v: Self::Val) -> &'static str;
    fn fail(&mut self, err: BufferError) -> Self::Error;
    fn fail_arg(&mut self, a: Self::Args, index: usize, msg: &str) -> Self::Error;
    fn fail_arg_type(&mut self, a: Self::Args, index: usize, expected: &'static str)
    -> Self::Error;
    fn max_string_len(&self) -> usize;
    fn pay(&mut self, amount: u64) -> Result<(), Self::Error>;
    #[inline(always)]
    fn pay_bytes(&mut self, _bytes: usize, amount: u64) -> Result<(), Self::Error> {
        if amount > 0 {
            self.pay(amount)?;
        }
        Ok(())
    }
    #[inline(always)]
    fn pay_steps(&mut self, amount: u64) -> Result<(), Self::Error> {
        if amount > 0 {
            self.pay(amount)?;
        }
        Ok(())
    }
    /// Roots `val` on the barriered temporary GC root stack across `f` (safe across allocations and Lua calls).
    #[inline(always)]
    fn with_root<R>(
        &mut self,
        _val: Self::Val,
        f: impl FnOnce(&mut Self) -> Result<R, Self::Error>,
    ) -> Result<R, Self::Error> {
        f(self)
    }
    /// Updates the top root pushed by an enclosing `with_root` behind the GC write barrier.
    #[inline(always)]
    fn set_top_root(&mut self, _val: Self::Val) {}
    /// Infallibly roots an already-reachable handle across nested allocations/OOM retries (no write barrier).
    #[inline(always)]
    fn with_oom_root<R>(&mut self, _val: Self::Val, f: impl FnOnce(&mut Self) -> R) -> R {
        f(self)
    }
    fn core(&self, id: Self::Buf) -> &BufferCore<Self::Cow>;
    fn core_mut(&mut self, id: Self::Buf) -> &mut BufferCore<Self::Cow>;
    fn dicts(&self, id: Self::Buf) -> (Option<Self::Table>, Option<Self::Table>);
    fn new_buffer(
        &mut self,
        a: Self::Args,
        cap: usize,
        dict_str: Option<Self::Table>,
        dict_mt: Option<Self::Table>,
    ) -> Result<Self::Val, Self::Error>;
    fn free_backing(&mut self, id: Self::Buf) -> Result<(), Self::Error>;
    fn set_cow(&mut self, id: Self::Buf, s: Self::Str, len: usize) -> Result<(), Self::Error>;
    fn grow_backing(
        &mut self,
        id: Self::Buf,
        required_live: usize,
        target_cap: usize,
    ) -> Result<(), Self::Error>;
    fn with_readable<R>(
        &mut self,
        id: Self::Buf,
        offset: usize,
        len: usize,
        f: impl FnOnce(&mut Self, &[u8]) -> R,
    ) -> R;
    fn make_val(&self, v: BufVal<Self::Buf, Self::Table>) -> Self::Val;
    fn make_string(&mut self, bytes: &[u8], wire: bool) -> Result<Self::Val, Self::Error>;
    fn str_len(&self, s: Self::Str) -> usize;
    fn with_str_bytes<R>(&mut self, s: Self::Str, f: impl FnOnce(&mut Self, &[u8]) -> R) -> R;
    fn call_meta(
        &mut self,
        kind: BufferMeta,
        receiver: Self::Val,
        args: &[Self::Val],
    ) -> Result<Option<Self::Val>, Self::Error>;
    fn with_scratch_to_string(
        &mut self,
        f: impl FnOnce(&mut Self, &mut Self::Scratch) -> Result<(), Self::Error>,
    ) -> Result<Self::Val, Self::Error>;
    fn scratch_write(&mut self, out: &mut Self::Scratch, bytes: &[u8]) -> Result<(), Self::Error>;
    #[inline(always)]
    fn scratch_write_byte(&mut self, out: &mut Self::Scratch, byte: u8) -> Result<(), Self::Error> {
        self.scratch_write(out, &[byte])
    }
    fn scratch_write_value(
        &mut self,
        out: &mut Self::Scratch,
        val: Self::Val,
    ) -> Result<(), Self::Error>;
    fn get_field(&mut self, t: Self::Table, name: &str) -> Result<Self::Val, Self::Error>;
    fn table_border(&self, t: Self::Table) -> usize;
    fn table_get(&self, t: Self::Table, key: Self::Val) -> Self::Val;
    fn alloc_dict_table(&mut self, len: usize) -> Result<Self::Table, Self::Error>;
    #[inline(always)]
    fn on_dict_meta(&mut self, _val: Self::Val) -> Result<(), Self::Error> {
        Ok(())
    }
    fn table_set(
        &mut self,
        t: Self::Table,
        key: Self::Val,
        val: Self::Val,
    ) -> Result<(), Self::Error>;
    fn table_encode_shape(
        &mut self,
        t: Self::Table,
    ) -> Result<EncodeShape<Self::Table>, Self::Error>;
    fn table_array_elem(&self, t: Self::Table, index: usize) -> Self::Val;
    fn for_each_hash_entry(
        &mut self,
        t: Self::Table,
        f: impl FnMut(&mut Self, Self::Val, Self::Val) -> Result<(), Self::Error>,
    ) -> Result<(), Self::Error>;
    fn alloc_decoded_table(
        &mut self,
        header: TableHeader,
        mt: Option<Self::Table>,
    ) -> Result<Self::Table, Self::Error>;
    #[inline(always)]
    fn finish_decode(&mut self) {}
    fn ret_one(&mut self, a: Self::Args, val: Self::Val) -> Result<usize, Self::Error>;
    #[inline(always)]
    fn ret_buf(&mut self, a: Self::Args, id: Self::Buf) -> Result<usize, Self::Error> {
        let v = self.make_val(BufVal::Buf(id));
        self.ret_one(a, v)
    }
    fn push_get_result(
        &mut self,
        a: Self::Args,
        idx: usize,
        val: Self::Val,
    ) -> Result<(), Self::Error>;
    fn finish_get_results(&mut self, a: Self::Args, count: usize) -> Result<usize, Self::Error>;

    // --- shared argument, storage, library, and wire-codec operations ---

    #[inline]
    fn check_any(&mut self, a: Self::Args, i: usize) -> Result<Self::Val, Self::Error> {
        if i >= self.arg_count(a) {
            return Err(self.fail_arg(a, i, "value expected"));
        }
        self.arg(a, i)
    }
    #[inline(always)]
    fn check_buffer(&mut self, a: Self::Args, i: usize) -> Result<Self::Buf, Self::Error> {
        let v = self.arg(a, i)?;
        self.as_buffer(v)
            .ok_or_else(|| self.fail_arg_type(a, i, "buffer"))
    }
    #[inline]
    fn check_strict_string(&mut self, a: Self::Args, i: usize) -> Result<Self::Str, Self::Error> {
        let v = self.arg(a, i)?;
        match self.classify(v) {
            ValueClass::String(s) => Ok(s),
            _ => Err(self.fail_arg_type(a, i, "string")),
        }
    }
    #[inline]
    fn check_table(&mut self, a: Self::Args, i: usize) -> Result<Self::Table, Self::Error> {
        let v = self.arg(a, i)?;
        match self.classify(v) {
            ValueClass::Table(t) => Ok(t),
            _ => Err(self.fail_arg_type(a, i, "table")),
        }
    }
    #[inline]
    fn check_size(&mut self, a: Self::Args, i: usize) -> Result<usize, Self::Error> {
        let v = self.arg(a, i)?;
        let ValueClass::Number(n) = self.classify(v) else {
            return Err(self.fail_arg_type(a, i, "number"));
        };
        wire::check_size(n).map_err(|msg| self.fail_arg(a, i, msg))
    }
    #[inline(always)]
    fn table_get_int(&self, t: Self::Table, idx: i64) -> Self::Val {
        self.table_get(t, self.make_val(BufVal::Int(idx)))
    }
    #[inline(always)]
    fn table_has_key(&self, t: Self::Table, key: Self::Val) -> bool {
        !self.is_nil(self.table_get(t, key))
    }
    #[inline(always)]
    fn dict_index(&self, dict: Option<Self::Table>, key: Self::Val) -> Option<u32> {
        match self.classify(self.table_get(dict?, key)) {
            ValueClass::Number(idx) => Some(idx as u32),
            _ => None,
        }
    }
    #[inline(always)]
    fn fail_msg(&mut self, msg: &'static str) -> Self::Error {
        self.fail(BufferError::Msg(Cow::Borrowed(msg)))
    }
    #[inline(always)]
    fn fail_wire(&mut self, err: WireError) -> Self::Error {
        self.fail(BufferError::Msg(Cow::Owned(err.message())))
    }

    fn prepare_write(&mut self, id: Self::Buf, added: usize) -> Result<(), Self::Error> {
        let max_len = self.max_string_len();
        match self.core(id).plan_write(added, max_len) {
            Ok(WritePlan::Fits) => Ok(()),
            Ok(WritePlan::Compact { live_len }) => {
                self.pay_bytes(live_len, fuel::buffer_relocate(live_len))?;
                self.core_mut(id).compact_in_place();
                Ok(())
            }
            Ok(WritePlan::Grow {
                live_len,
                required_live,
                target_cap,
            }) => {
                self.pay_bytes(live_len, fuel::buffer_relocate(live_len))?;
                self.grow_backing(id, required_live, target_cap)
            }
            Err(err) => Err(self.fail(err)),
        }
    }

    #[inline(always)]
    fn append_bytes(&mut self, id: Self::Buf, bytes: &[u8]) -> Result<(), Self::Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.pay_bytes(bytes.len(), fuel::copy_bytes(bytes.len()))?;
        let max_len = self.max_string_len();
        if self.core_mut(id).try_append_fast(bytes, max_len) {
            return Ok(());
        }
        self.append_bytes_slow(id, bytes)
    }

    #[cold]
    #[inline(never)]
    fn append_bytes_slow(&mut self, id: Self::Buf, bytes: &[u8]) -> Result<(), Self::Error> {
        self.prepare_write(id, bytes.len())?;
        self.core_mut(id).append_reserved(bytes);
        Ok(())
    }

    #[inline]
    fn slice_to_string(
        &mut self,
        id: Self::Buf,
        offset: usize,
        len: usize,
    ) -> Result<Self::Val, Self::Error> {
        if len == 0 {
            return self.make_string(b"", false);
        }
        self.with_readable(id, offset, len, |vm, slice| vm.make_string(slice, false))
    }

    fn prepare_dict(
        &mut self,
        src: Self::Table,
        expect_tables: bool,
    ) -> Result<Option<Self::Table>, Self::Error> {
        let len = self.table_border(src);
        if len == 0 {
            return Ok(None);
        }
        self.pay(fuel::buffer_dict_header(len))?;
        let dst = self.alloc_dict_table(len)?;
        let dst_val = self.make_val(BufVal::Table(dst));
        self.with_root(dst_val, |vm| {
            for i in 1..=len {
                vm.pay(1)?;
                let val = vm.table_get_int(src, i as i64);
                let slot_key = vm.make_val(BufVal::Int(i as i64));
                let valid = match vm.classify(val) {
                    ValueClass::Table(_) => expect_tables,
                    ValueClass::String(_) => !expect_tables,
                    ValueClass::Bool(false) => {
                        vm.table_set(dst, slot_key, val)?;
                        continue;
                    }
                    _ => false,
                };
                if !valid {
                    return Err(vm.fail_msg(wire::ERR_BAD_OPTIONS));
                }
                if expect_tables {
                    vm.on_dict_meta(val)?;
                }
                vm.table_set(dst, slot_key, val)?;
                if !vm.table_has_key(dst, val) {
                    let idx_val = vm.make_val(BufVal::Int((i - 1) as i64));
                    vm.table_set(dst, val, idx_val)?;
                }
            }
            Ok(Some(dst))
        })
    }

    fn load_opt_dict(
        &mut self,
        options: Self::Table,
        field: &str,
        expect_tables: bool,
    ) -> Result<Option<Self::Table>, Self::Error> {
        let val = self.get_field(options, field)?;
        match self.classify(val) {
            ValueClass::Table(src) => self.prepare_dict(src, expect_tables),
            _ => Ok(None),
        }
    }

    fn finish_new(
        &mut self,
        a: Self::Args,
        size: usize,
        dict_str: Option<Self::Table>,
        dict_mt: Option<Self::Table>,
    ) -> Result<usize, Self::Error> {
        let cap = initial_capacity(size, self.max_string_len());
        self.pay(fuel::buffer_new(cap))?;
        let ud = self.new_buffer(a, cap, dict_str, dict_mt)?;
        self.ret_one(a, ud)
    }

    fn op_new(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let count = self.arg_count(a);
        let (mut size, mut opt_arg) = (0usize, 0usize);
        if count > 0 {
            let first = self.arg(a, 0)?;
            match self.classify(first) {
                ValueClass::Table(_) => {}
                ValueClass::Nil => opt_arg = 1,
                _ => {
                    opt_arg = 1;
                    size = self.check_size(a, 0)?;
                }
            }
        }
        if opt_arg >= count {
            return self.finish_new(a, size, None, None);
        }
        let options = self.check_table(a, opt_arg)?;
        let opt_val = self.make_val(BufVal::Table(options));
        self.with_root(opt_val, |vm| {
            let dict_str = vm.load_opt_dict(options, "dict", false)?;
            let with_mt = |vm: &mut Self| {
                let dict_mt = vm.load_opt_dict(options, "metatable", true)?;
                match dict_mt {
                    Some(d) => {
                        let v = vm.make_val(BufVal::Table(d));
                        vm.with_root(v, |vm| vm.finish_new(a, size, dict_str, dict_mt))
                    }
                    None => vm.finish_new(a, size, dict_str, None),
                }
            };
            match dict_str {
                Some(d) => {
                    let v = vm.make_val(BufVal::Table(d));
                    vm.with_root(v, with_mt)
                }
                None => with_mt(vm),
            }
        })
    }

    #[inline]
    fn op_encode(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let value = self.check_any(a, 0)?;
        let s = self.with_scratch_to_string(|vm, out| {
            vm.encode_value(&mut ScratchSink(out), value, None, None, DEPTH)
        })?;
        self.ret_one(a, s)
    }

    #[inline]
    fn op_decode(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let s = self.check_strict_string(a, 0)?;
        let value = self.with_str_bytes(s, |vm, bytes| {
            let mut pos = 0usize;
            let res = vm.decode_value(bytes, &mut pos, None, None, DEPTH);
            vm.finish_decode();
            let val = res?;
            if pos != bytes.len() {
                return Err(vm.fail_msg(wire::ERR_LEFT_OVER_DATA));
            }
            Ok(val)
        })?;
        self.ret_one(a, value)
    }

    #[inline]
    fn op_free(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        self.free_backing(id)?;
        self.ret_buf(a, id)
    }

    #[inline]
    fn op_reset(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        self.core_mut(id).reset();
        self.ret_buf(a, id)
    }

    #[inline]
    fn op_skip(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let n = self.check_size(a, 1)?;
        self.core_mut(id).skip(n);
        self.ret_buf(a, id)
    }

    #[inline]
    fn op_set(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let s = self.check_strict_string(a, 1)?;
        let len = self.str_len(s);
        self.pay(fuel::copy_bytes(len))?;
        self.free_backing(id)?;
        self.set_cow(id, s, len)?;
        self.ret_buf(a, id)
    }

    #[inline]
    fn op_put(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let count = self.arg_count(a);
        let self_val = self.make_val(BufVal::Buf(id));
        self.with_root(self_val, |vm| {
            for arg in 1..count {
                vm.pay(1)?;
                let mut value = vm.arg(a, arg)?;
                let mut tried_tostring = false;
                loop {
                    match vm.classify(value) {
                        ValueClass::String(s) => {
                            vm.with_str_bytes(s, |vm, bytes| vm.append_bytes(id, bytes))?;
                            break;
                        }
                        ValueClass::Number(n) => {
                            let mut tmp = [0u8; 24];
                            if let Some(bytes) = number::format_int_bytes(n, &mut tmp) {
                                vm.append_bytes(id, bytes)?;
                            } else {
                                vm.pay_steps(number::default_format_fuel(n))?;
                                vm.append_bytes(id, number::format(n).as_bytes())?;
                            }
                            break;
                        }
                        ValueClass::Buffer(other) => {
                            if other == id {
                                return Err(vm.fail_arg(a, arg, wire::ERR_PUT_SELF));
                            }
                            let other_len = vm.core(other).len();
                            if other_len > 0 {
                                let other_val = vm.make_val(BufVal::Buf(other));
                                vm.with_oom_root(other_val, |vm| {
                                    vm.with_readable(other, 0, other_len, |vm, slice| {
                                        vm.append_bytes(id, slice)
                                    })
                                })?;
                            }
                            break;
                        }
                        _ if !tried_tostring => {
                            let Some(res) = vm.call_meta(BufferMeta::ToString, value, &[value])?
                            else {
                                return Err(vm.fail_arg_type(a, arg, "string/number/__tostring"));
                            };
                            (tried_tostring, value) = (true, res);
                        }
                        _ => {
                            let msg = format_bad_put_value(vm.type_name(value));
                            return Err(vm.fail_arg(a, arg, &msg));
                        }
                    }
                }
            }
            vm.ret_one(a, self_val)
        })
    }

    #[inline]
    fn op_get(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let arg_count = self.arg_count(a);
        let count = arg_count.max(2) - 1;
        if count >= MAX_RESULTS {
            return Err(self.fail_msg(wire::ERR_TOO_MANY_RESULTS));
        }
        let self_val = self.make_val(BufVal::Buf(id));
        self.with_root(self_val, |vm| {
            if arg_count <= 1 {
                let len = vm.core(id).len();
                let s = vm.slice_to_string(id, 0, len)?;
                vm.core_mut(id).advance_read(len);
                return vm.ret_one(a, s);
            }
            for i in 0..count {
                let arg = i + 1;
                vm.pay(1)?;
                let arg_val = vm.arg(a, arg)?;
                let want = if vm.is_nil(arg_val) {
                    usize::MAX
                } else {
                    vm.check_size(a, arg)?
                };
                let take = want.min(vm.core(id).len());
                let s = vm.slice_to_string(id, 0, take)?;
                vm.core_mut(id).read += take;
                vm.push_get_result(a, i, s)?;
            }
            vm.core_mut(id).clear_if_drained();
            vm.finish_get_results(a, count)
        })
    }

    #[inline]
    fn op_tostring(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let len = self.core(id).len();
        let s = self.slice_to_string(id, 0, len)?;
        self.ret_one(a, s)
    }

    #[inline]
    fn op_len(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let v = self.make_val(BufVal::Int(self.core(id).len() as i64));
        self.ret_one(a, v)
    }

    #[inline]
    fn op_concat(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let operands = [self.arg(a, 0)?, self.arg(a, 1)?];
        for operand in operands {
            if !matches!(
                self.classify(operand),
                ValueClass::String(_) | ValueClass::Number(_) | ValueClass::Buffer(_)
            ) {
                if let Some(res) = self.call_meta(BufferMeta::Concat, operand, &operands)? {
                    return self.ret_one(a, res);
                }
                let msg = format_bad_concat(self.type_name(operand));
                return Err(self.fail(BufferError::Msg(Cow::Owned(msg))));
            }
        }
        let result = self.with_scratch_to_string(|vm, out| {
            for operand in operands {
                if let ValueClass::Buffer(id) = vm.classify(operand) {
                    let len = vm.core(id).len();
                    if len > 0 {
                        vm.with_readable(id, 0, len, |vm, slice| vm.scratch_write(out, slice))?;
                    }
                } else {
                    vm.scratch_write_value(out, operand)?;
                }
            }
            Ok(())
        })?;
        self.ret_one(a, result)
    }

    #[inline]
    fn op_encode_into(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let value = self.check_any(a, 1)?;
        let (dict_str, dict_mt) = self.dicts(id);
        let saved_len = self.core(id).len();
        if let Err(err) = self.encode_value(&mut BufferSink(id), value, dict_str, dict_mt, DEPTH) {
            self.core_mut(id).truncate_to_len(saved_len);
            return Err(err);
        }
        self.ret_buf(a, id)
    }

    #[inline]
    fn op_decode_from(&mut self, a: Self::Args) -> Result<usize, Self::Error> {
        let id = self.check_buffer(a, 0)?;
        let (dict_str, dict_mt) = self.dicts(id);
        let self_val = self.make_val(BufVal::Buf(id));
        self.with_root(self_val, |vm| {
            let len = vm.core(id).len();
            let (value, taken) = vm.with_readable(id, 0, len, |vm, slice| {
                let mut pos = 0usize;
                let res = vm.decode_value(slice, &mut pos, dict_str, dict_mt, DEPTH);
                vm.finish_decode();
                res.map(|v| (v, pos))
            })?;
            vm.core_mut(id).advance_read(taken);
            vm.ret_one(a, value)
        })
    }

    fn encode_value(
        &mut self,
        sink: &mut impl WriteSink<Tag, Self>,
        value: Self::Val,
        dict_str: Option<Self::Table>,
        dict_mt: Option<Self::Table>,
        depth: u32,
    ) -> Result<(), Self::Error> {
        self.pay(1)?;
        match self.classify(value) {
            ValueClass::Nil => sink.write_byte(self, TAG_NIL as u8),
            ValueClass::Bool(false) => sink.write_byte(self, TAG_FALSE as u8),
            ValueClass::Bool(true) => sink.write_byte(self, TAG_TRUE as u8),
            ValueClass::Number(n) => sink.write_bytes(self, &encode_number(n)),
            ValueClass::String(s) => self.with_str_bytes(s, |vm, bytes| {
                let (hdr, count) = encode_string_header(bytes.len())
                    .ok_or_else(|| vm.fail(BufferError::StringOverflow(None)))?;
                sink.write_bytes(vm, &hdr[..count])?;
                sink.write_bytes(vm, bytes)
            }),
            ValueClass::Table(t) => self.encode_table(sink, value, t, dict_str, dict_mt, depth),
            ValueClass::Buffer(_) | ValueClass::Other => {
                let msg = format_cannot_serialize(self.type_name(value));
                Err(self.fail(BufferError::Msg(Cow::Owned(msg))))
            }
        }
    }

    #[inline]
    fn encode_table(
        &mut self,
        sink: &mut impl WriteSink<Tag, Self>,
        value: Self::Val,
        t: Self::Table,
        dict_str: Option<Self::Table>,
        dict_mt: Option<Self::Table>,
        depth: u32,
    ) -> Result<(), Self::Error> {
        if depth == 0 {
            return Err(self.fail_msg(wire::ERR_TOO_DEEP));
        }
        let next_depth = depth - 1;
        self.with_oom_root(value, |vm| {
            let (array_end, live_hash, mt) = vm.table_encode_shape(t)?;
            if let Some(mt) = mt
                && let Some(idx) = vm.dict_index(dict_mt, vm.make_val(BufVal::Table(mt)))
            {
                let (ref_bytes, count) = encode_dict_ref(TAG_DICT_META, idx);
                sink.write_bytes(vm, &ref_bytes[..count])?;
            }
            let (hdr, hdr_len) = encode_table_header(array_end, live_hash)
                .ok_or_else(|| vm.fail(BufferError::StringOverflow(None)))?;
            sink.write_bytes(vm, &hdr[..hdr_len])?;
            for i in 0..array_end {
                let elem = vm.table_array_elem(t, i);
                vm.encode_value(sink, elem, dict_str, dict_mt, next_depth)?;
            }
            if live_hash > 0 {
                vm.for_each_hash_entry(t, |vm, k, v| {
                    vm.with_oom_root(v, |vm| {
                        if matches!(vm.classify(k), ValueClass::String(_))
                            && let Some(idx) = vm.dict_index(dict_str, k)
                        {
                            let (ref_bytes, count) = encode_dict_ref(TAG_DICT_STR, idx);
                            sink.write_bytes(vm, &ref_bytes[..count])
                        } else {
                            vm.encode_value(sink, k, dict_str, dict_mt, next_depth)
                        }
                    })?;
                    vm.encode_value(sink, v, dict_str, dict_mt, next_depth)
                })?;
            }
            Ok(())
        })
    }

    fn decode_value(
        &mut self,
        input: &[u8],
        pos: &mut usize,
        dict_str: Option<Self::Table>,
        dict_mt: Option<Self::Table>,
        depth: u32,
    ) -> Result<Self::Val, Self::Error> {
        self.pay(1)?;
        match decode_token(input, pos, depth).map_err(|e| self.fail_wire(e))? {
            WireToken::Nil => Ok(self.make_val(BufVal::Nil)),
            WireToken::False => Ok(self.make_val(BufVal::Bool(false))),
            WireToken::True => Ok(self.make_val(BufVal::Bool(true))),
            WireToken::Number(n) => Ok(self.make_val(BufVal::Number(n))),
            WireToken::String(slice) => self.make_string(slice, true),
            WireToken::DictStr(one_based) => {
                if let Some(dstr) = dict_str {
                    let val = self.table_get_int(dstr, one_based);
                    if matches!(self.classify(val), ValueClass::String(_)) {
                        return Ok(val);
                    }
                }
                Err(self.fail_wire(WireError::BadDictIndex(one_based)))
            }
            WireToken::DictMeta(one_based) => {
                let mt = dict_mt
                    .and_then(
                        |dmt| match self.classify(self.table_get_int(dmt, one_based)) {
                            ValueClass::Table(t) => Some(t),
                            _ => None,
                        },
                    )
                    .ok_or_else(|| self.fail_wire(WireError::BadDictIndex(one_based)))?;
                let header = decode_table_after_meta(input, pos).map_err(|e| self.fail_wire(e))?;
                self.decode_table(input, pos, dict_str, dict_mt, Some(mt), header, depth - 1)
            }
            WireToken::Table(header) => {
                self.decode_table(input, pos, dict_str, dict_mt, None, header, depth - 1)
            }
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn decode_table(
        &mut self,
        input: &[u8],
        pos: &mut usize,
        dict_str: Option<Self::Table>,
        dict_mt: Option<Self::Table>,
        mt: Option<Self::Table>,
        header: TableHeader,
        next_depth: u32,
    ) -> Result<Self::Val, Self::Error> {
        let table = self.alloc_decoded_table(header, mt)?;
        let table_val = self.make_val(BufVal::Table(table));
        self.with_root(table_val, |vm| {
            if header.items > 0 {
                for i in header.first..header.items {
                    let elem = vm.decode_value(input, pos, dict_str, dict_mt, next_depth)?;
                    if !vm.is_nil(elem) {
                        let key = vm.make_val(BufVal::Int(i as i64));
                        vm.table_set(table, key, elem)?;
                    }
                }
            }
            if header.keys > 0 {
                let nil = vm.make_val(BufVal::Nil);
                vm.with_root(nil, |vm| {
                    for _ in 0..header.keys {
                        let key = vm.decode_value(input, pos, dict_str, dict_mt, next_depth)?;
                        vm.set_top_root(key);
                        match vm.classify(key) {
                            ValueClass::Nil => return Err(vm.fail_msg(wire::ERR_NIL_KEY)),
                            ValueClass::Number(n) if n.is_nan() => {
                                return Err(vm.fail_msg(wire::ERR_NAN_KEY));
                            }
                            _ => {}
                        }
                        if vm.table_has_key(table, key) {
                            return Err(vm.fail_msg(wire::ERR_DUPLICATE_KEY));
                        }
                        let val = vm.decode_value(input, pos, dict_str, dict_mt, next_depth)?;
                        vm.table_set(table, key, val)?;
                    }
                    Ok(())
                })?;
            }
            Ok(table_val)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{BufferCore, BufferError, WritePlan, choose_grow_cap, initial_capacity};

    #[test]
    fn buffer_core_plan_write_compaction_growth_and_cursors() {
        assert_eq!(initial_capacity(0, 1024), 0);
        assert_eq!(initial_capacity(10, 1024), 32);
        assert_eq!(initial_capacity(10, 16), 16);
        assert_eq!(initial_capacity(999_999, 10_000), 4096);

        assert_eq!(choose_grow_cap(32, 33, 64, 1), Some(33));
        assert_eq!(choose_grow_cap(32, 34, 64, 1), None);
        assert_eq!(choose_grow_cap(32, 33, 64, 40), Some(64));

        let mut buf: BufferCore<&'static [u8]> = BufferCore::new();
        assert_eq!(
            buf.plan_write(isize::MAX as usize + 1, usize::MAX),
            Err(BufferError::Memory)
        );
        assert_eq!(
            buf.plan_write(10, 5),
            Err(BufferError::StringOverflow(Some(10)))
        );
        assert_eq!(
            buf.plan_write(32, 1024),
            Ok(WritePlan::Grow {
                live_len: 0,
                required_live: 32,
                target_cap: 32
            })
        );
        buf.install_grown(Vec::with_capacity(32), 32);
        buf.append_reserved(b"0123456789abcdefghijklmnopqrstuv");
        assert_eq!(buf.len(), 32);
        buf.skip(4);
        assert_eq!(buf.read, 4);
        assert_eq!(
            buf.plan_write(4, 1024),
            Ok(WritePlan::Compact { live_len: 28 })
        );
        buf.compact_in_place();
        assert_eq!((buf.read, buf.write), (0, 28));
        assert_eq!(buf.plan_write(4, 1024), Ok(WritePlan::Fits));
        buf.truncate_to_len(10);
        assert_eq!(buf.len(), 10);
        buf.skip(100);
        assert_eq!((buf.read, buf.write), (0, 0));

        buf.set_cow(b"hello", 5);
        assert!(buf.is_cow());
        buf.skip(2);
        assert_eq!(buf.len(), 3);
        buf.skip(10);
        assert_eq!((buf.read, buf.write), (5, 5));
        assert!(buf.is_cow());
        buf.reset();
        assert!(!buf.is_cow());
        assert_eq!((buf.read, buf.write, buf.cap), (0, 0, 0));
    }
}
