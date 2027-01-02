//! LuaJIT 2.1 `string.buffer` library (`require("string.buffer")`), pure Rust, `#![forbid(unsafe_code)]`,
//! deterministic, and bounded by `Limits` (memory, `string_length`, fuel, and serialization depth).
//! FFI-only raw-pointer methods (`putcdata`, `reserve`, `commit`, `ref`) are intentionally omitted.

use std::sync::Arc;

use super::wire::TableHeader;
use crate::value::{LocalHandle, SlotKind, SlotVal};
use crate::vm::{Args, LuaError, Vm, VmBuf};
use crate::{Limit, work};
use luagee_core::buffer::{
    BufVal, BufferBacking, BufferCore, BufferError, BufferHost, BufferMeta, EncodeShape,
    ValueClass, choose_grow_cap,
};
use luagee_core::fuel;

/// Fixed base byte count so `Lua::memory()` is equal on 64-bit native and 32-bit `wasm32`.
const BUFFER_BASE_BYTES: usize = 96;
type CowAnchor = (LocalHandle, Arc<[u8]>);

/// Private marker keeping `impl BufferHost<BufTag> for Vm` crate-internal.
struct BufTag;

/// Mutable byte buffer userdata backing `string.buffer`.
pub(crate) struct StringBuffer {
    pub(super) core: BufferCore<CowAnchor>,
    dict_str: Option<LocalHandle>,
    dict_mt: Option<LocalHandle>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StringBuffer>() <= BUFFER_BASE_BYTES);

impl StringBuffer {
    fn new(dict_str: Option<LocalHandle>, dict_mt: Option<LocalHandle>) -> Self {
        Self {
            core: BufferCore::new(),
            dict_str,
            dict_mt,
        }
    }

    #[inline]
    fn readable(&self) -> &[u8] {
        match &self.core.backing {
            BufferBacking::Owned(vec) => &vec[self.core.read..self.core.write],
            BufferBacking::Cow((_, bytes)) => &bytes[self.core.read..self.core.write],
        }
    }

    pub(crate) fn gc_roots(&self) -> [Option<SlotVal>; 3] {
        let cow = match &self.core.backing {
            BufferBacking::Cow((handle, _)) => Some(SlotVal::string(*handle)),
            BufferBacking::Owned(_) => None,
        };
        [
            self.dict_str.map(SlotVal::table),
            self.dict_mt.map(SlotVal::table),
            cow,
        ]
    }
}

pub(super) fn register_preload(vm: &mut Vm) -> Result<(), LuaError> {
    if let Some(package) = vm.get_field(vm.loaded, "package")?.as_table()
        && let Some(preload) = vm.get_field(package, "preload")?.as_table()
    {
        let loader = vm.native("string.buffer", load_module, Vec::new())?;
        vm.set_field(preload, "string.buffer", loader)?;
    }
    Ok(())
}

fn load_module(vm: &mut Vm, _args: Args) -> Result<usize, LuaError> {
    let mut vm = vm.root_guard();
    let mt = vm.allocate_table_priced(0, 16, 0)?;
    vm.push_root(SlotVal::table(mt))?;
    let tostring_fn = vm.native("tostring", Vm::op_tostring, Vec::new())?;
    vm.push_root(tostring_fn)?;
    for (name, f) in [
        ("free", Vm::op_free as super::Native),
        ("reset", Vm::op_reset),
        ("skip", Vm::op_skip),
        ("set", Vm::op_set),
        ("put", Vm::op_put),
        ("putf", method_putf),
        ("get", Vm::op_get),
        ("encode", Vm::op_encode_into),
        ("decode", Vm::op_decode_from),
        ("__len", Vm::op_len),
        ("__concat", Vm::op_concat),
    ] {
        vm.register(mt, name, f)?;
    }
    vm.set_field(mt, "tostring", tostring_fn)?;
    vm.set_field(mt, "__tostring", tostring_fn)?;
    let mt_name = vm.intern_string_value(b"buffer")?;
    vm.set_field(mt, "__metatable", mt_name)?;
    vm.set_field(mt, "__index", SlotVal::table(mt))?;

    let module = vm.allocate_table_priced(0, 3, 0)?;
    vm.push_root(SlotVal::table(module))?;
    let new_fn = vm.native("new", Vm::op_new, vec![SlotVal::table(mt)])?;
    vm.set_field(module, "new", new_fn)?;
    vm.register(module, "encode", Vm::op_encode)?;
    vm.register(module, "decode", Vm::op_decode)?;
    vm.results_slots(&[SlotVal::table(module)])
}

fn method_putf(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = vm.check_buffer(args, 0)?;
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::userdata(id))?;
    vm.with_buf(|vm, out| {
        super::string::format_into(vm, args, 1, out)?;
        vm.append_bytes(id, out.as_slice())
    })?;
    vm.results_slots(&[SlotVal::userdata(id)])
}

#[inline]
fn buf_ref(vm: &Vm, id: LocalHandle) -> &StringBuffer {
    vm.heap
        .userdata
        .get(id)
        .data
        .downcast_ref::<StringBuffer>()
        .expect("verified StringBuffer userdata")
}

#[inline]
fn buf_mut(vm: &mut Vm, id: LocalHandle) -> &mut StringBuffer {
    vm.heap
        .userdata
        .get_mut(id)
        .data
        .downcast_mut::<StringBuffer>()
        .expect("verified StringBuffer userdata")
}

impl BufferHost<BufTag> for Vm {
    type Args = Args;
    type Val = SlotVal;
    type Buf = LocalHandle;
    type Str = LocalHandle;
    type Table = LocalHandle;
    type Cow = CowAnchor;
    type Scratch = VmBuf;
    type Error = LuaError;

    #[inline(always)]
    fn arg_count(&self, a: Args) -> usize {
        a.count
    }
    #[inline(always)]
    fn arg(&mut self, a: Args, i: usize) -> Result<SlotVal, LuaError> {
        self.check_args(a)?;
        Ok(self.arg_slot(a, i))
    }
    #[inline(always)]
    fn as_buffer(&self, v: SlotVal) -> Option<LocalHandle> {
        let id = v.as_userdata()?;
        self.heap
            .userdata
            .get(id)
            .data
            .is::<StringBuffer>()
            .then_some(id)
    }
    #[inline(always)]
    fn classify(&self, v: SlotVal) -> ValueClass<LocalHandle, LocalHandle, LocalHandle> {
        match v.decode() {
            SlotKind::Nil => ValueClass::Nil,
            SlotKind::Boolean(b) => ValueClass::Bool(b),
            SlotKind::Number(n) => ValueClass::Number(n),
            SlotKind::String(s) => ValueClass::String(s),
            SlotKind::Table(t) => ValueClass::Table(t),
            SlotKind::Userdata(id) if self.heap.userdata.get(id).data.is::<StringBuffer>() => {
                ValueClass::Buffer(id)
            }
            _ => ValueClass::Other,
        }
    }
    #[inline(always)]
    fn is_nil(&self, v: SlotVal) -> bool {
        v.is_nil()
    }
    #[cold]
    fn type_name(&self, v: SlotVal) -> &'static str {
        v.type_name()
    }
    #[cold]
    #[inline(never)]
    fn fail(&mut self, err: BufferError) -> LuaError {
        match err {
            BufferError::Msg(msg) => self.error(msg.as_ref()),
            BufferError::StringOverflow(req) => {
                if req.is_some_and(|r| r > self.heap.cap) && self.heap.memory > self.heap.cap {
                    LuaError::Limit(Limit::Memory)
                } else {
                    self.string_overflow()
                }
            }
            BufferError::Memory => LuaError::Limit(Limit::Memory),
        }
    }
    #[cold]
    fn fail_arg(&mut self, a: Args, index: usize, msg: &str) -> LuaError {
        self.arg_error(a, index, msg)
    }
    #[cold]
    fn fail_arg_type(&mut self, a: Args, index: usize, expected: &'static str) -> LuaError {
        self.arg_type_error(a, index, expected)
    }
    #[inline(always)]
    fn max_string_len(&self) -> usize {
        self.limits.string_length
    }
    #[inline(always)]
    fn pay(&mut self, amount: u64) -> Result<(), LuaError> {
        self.charge_fuel(amount)
    }
    #[inline(always)]
    fn pay_bytes(&mut self, bytes: usize, amount: u64) -> Result<(), LuaError> {
        self.charge_fuel(amount)?;
        work::visit(work::Work::Bytes, bytes);
        Ok(())
    }
    #[inline(always)]
    fn pay_steps(&mut self, amount: u64) -> Result<(), LuaError> {
        self.charge_fuel(amount)?;
        work::visit(work::Work::Steps, amount as usize);
        Ok(())
    }
    #[inline(always)]
    fn with_root<R>(
        &mut self,
        val: SlotVal,
        f: impl FnOnce(&mut Self) -> Result<R, LuaError>,
    ) -> Result<R, LuaError> {
        let mut guard = self.root_guard();
        guard.push_root(val)?;
        f(&mut guard)
    }
    #[inline(always)]
    fn set_top_root(&mut self, val: SlotVal) {
        self.heap.barrier(val);
        *self.temp_roots.last_mut().expect("active root") = val;
    }
    #[inline(always)]
    fn with_oom_root<R>(&mut self, val: SlotVal, f: impl FnOnce(&mut Self) -> R) -> R {
        let mut guard = self.oom_root_guard(&[val]);
        f(&mut guard)
    }
    #[inline(always)]
    fn core(&self, id: LocalHandle) -> &BufferCore<CowAnchor> {
        &buf_ref(self, id).core
    }
    #[inline(always)]
    fn core_mut(&mut self, id: LocalHandle) -> &mut BufferCore<CowAnchor> {
        &mut buf_mut(self, id).core
    }
    #[inline(always)]
    fn dicts(&self, id: LocalHandle) -> (Option<LocalHandle>, Option<LocalHandle>) {
        let buf = buf_ref(self, id);
        (buf.dict_str, buf.dict_mt)
    }

    fn new_buffer(
        &mut self,
        a: Args,
        cap: usize,
        dict_str: Option<LocalHandle>,
        dict_mt: Option<LocalHandle>,
    ) -> Result<SlotVal, LuaError> {
        let Some(mt) = self.native_upvalue(a, 0).as_table() else {
            unreachable!("buffer.new holds buffer metatable")
        };
        let ud = self.retry_oom(|vm| {
            vm.heap.new_userdata_charged(
                Box::new(StringBuffer::new(dict_str, dict_mt)),
                Some(mt),
                BUFFER_BASE_BYTES,
            )
        })?;
        for d in dict_str.into_iter().chain(dict_mt) {
            self.heap.barrier(SlotVal::table(d));
        }
        if cap > 0 {
            let mut vm = self.root_guard();
            vm.push_root(SlotVal::userdata(ud))?;
            let new_total = BUFFER_BASE_BYTES
                .checked_add(cap)
                .ok_or(LuaError::Limit(Limit::Memory))?;
            vm.resize_userdata_bytes(ud, new_total)?;
            buf_mut(&mut vm, ud)
                .core
                .install_grown(Vec::with_capacity(cap), cap);
        }
        Ok(SlotVal::userdata(ud))
    }

    fn free_backing(&mut self, id: LocalHandle) -> Result<(), LuaError> {
        buf_mut(self, id).core.free();
        self.resize_userdata_bytes(id, BUFFER_BASE_BYTES)
    }

    fn set_cow(&mut self, id: LocalHandle, s: LocalHandle, len: usize) -> Result<(), LuaError> {
        let bytes = self.heap.string_arc(s);
        buf_mut(self, id).core.set_cow((s, bytes), len);
        self.heap.barrier(SlotVal::string(s));
        Ok(())
    }

    fn grow_backing(
        &mut self,
        id: LocalHandle,
        required_live: usize,
        target_cap: usize,
    ) -> Result<(), LuaError> {
        let cur_cap = buf_ref(self, id).core.cap;
        let new_cap = self.retry_oom_rooted(SlotVal::userdata(id), |vm| {
            let chosen = choose_grow_cap(
                cur_cap,
                required_live,
                target_cap,
                vm.heap.room_to_ceiling(),
            )
            .ok_or(LuaError::Limit(Limit::Memory))?;
            let new_total = BUFFER_BASE_BYTES
                .checked_add(chosen)
                .ok_or(LuaError::Limit(Limit::Memory))?;
            let delta = new_total.saturating_sub(vm.heap.userdata.get(id).bytes);
            if delta > 0 {
                vm.heap.charge(delta)?;
                let already_swept = vm.heap.phase == crate::heap::Phase::Sweeping
                    && (vm.heap.userdata.is_sweep_done()
                        || (id.index() as usize) < vm.heap.userdata.swept_cursor());
                if already_swept {
                    vm.heap.swept_delta = vm.heap.swept_delta.saturating_add(delta);
                }
                vm.heap.userdata_extra_bytes = vm.heap.userdata_extra_bytes.saturating_add(delta);
                vm.heap.userdata.get_mut(id).bytes = new_total;
            }
            Ok(chosen)
        })?;
        let buf = buf_mut(self, id);
        let mut next = Vec::with_capacity(new_cap);
        next.extend_from_slice(buf.readable());
        buf.core.install_grown(next, new_cap);
        Ok(())
    }

    #[inline(always)]
    fn with_readable<R>(
        &mut self,
        id: LocalHandle,
        offset: usize,
        len: usize,
        f: impl FnOnce(&mut Self, &[u8]) -> R,
    ) -> R {
        let core = &buf_ref(self, id).core;
        if let BufferBacking::Cow((_, bytes)) = &core.backing {
            let (arc, read) = (bytes.clone(), core.read);
            return f(self, &arc[read + offset..read + offset + len]);
        }
        let core = &mut buf_mut(self, id).core;
        let read = core.read;
        let BufferBacking::Owned(v) = &mut core.backing else {
            unreachable!("checked Owned above")
        };
        let vec = std::mem::take(v);
        let result = f(self, &vec[read + offset..read + offset + len]);
        let BufferBacking::Owned(v) = &mut buf_mut(self, id).core.backing else {
            unreachable!("backing remains Owned across with_readable")
        };
        *v = vec;
        result
    }

    #[inline(always)]
    fn make_val(&self, v: BufVal<LocalHandle, LocalHandle>) -> SlotVal {
        match v {
            BufVal::Nil => SlotVal::NIL,
            BufVal::Bool(b) => SlotVal::boolean(b),
            BufVal::Number(n) => SlotVal::canonical_number(n),
            BufVal::Int(i) => SlotVal::number(i as f64),
            BufVal::Buf(id) => SlotVal::userdata(id),
            BufVal::Table(t) => SlotVal::table(t),
        }
    }
    #[inline]
    fn make_string(&mut self, bytes: &[u8], _wire: bool) -> Result<SlotVal, LuaError> {
        if !bytes.is_empty() {
            self.charge_fuel(fuel::copy_bytes(bytes.len()))?;
            work::visit(work::Work::Bytes, bytes.len());
        }
        self.intern_string_value(bytes)
    }
    #[inline(always)]
    fn str_len(&self, s: LocalHandle) -> usize {
        self.heap.string(s).len()
    }
    #[inline(always)]
    fn with_str_bytes<R>(&mut self, s: LocalHandle, f: impl FnOnce(&mut Self, &[u8]) -> R) -> R {
        let bytes = self.heap.string_arc(s);
        f(self, &bytes)
    }
    fn call_meta(
        &mut self,
        kind: BufferMeta,
        receiver: SlotVal,
        args: &[SlotVal],
    ) -> Result<Option<SlotVal>, LuaError> {
        let name = match kind {
            BufferMeta::ToString => self.names.tostring,
            BufferMeta::Concat => self.names.concat,
        };
        let handler = self.metamethod(receiver, name);
        if handler.is_nil() {
            return Ok(None);
        }
        self.call_meta(handler, args).map(Some)
    }
    #[inline(always)]
    fn with_scratch_to_string(
        &mut self,
        f: impl FnOnce(&mut Self, &mut VmBuf) -> Result<(), LuaError>,
    ) -> Result<SlotVal, LuaError> {
        self.with_buf(|vm, out| {
            f(vm, out)?;
            vm.intern_string_value(out.as_slice())
        })
    }
    #[inline(always)]
    fn scratch_write(&mut self, out: &mut VmBuf, bytes: &[u8]) -> Result<(), LuaError> {
        out.extend(self, bytes)
    }
    #[inline(always)]
    fn scratch_write_byte(&mut self, out: &mut VmBuf, byte: u8) -> Result<(), LuaError> {
        out.push(self, byte)
    }
    #[inline(always)]
    fn scratch_write_value(&mut self, out: &mut VmBuf, val: SlotVal) -> Result<(), LuaError> {
        let _ = out.extend_value(self, val)?;
        Ok(())
    }
    #[inline]
    fn get_field(&mut self, t: LocalHandle, name: &str) -> Result<SlotVal, LuaError> {
        Vm::get_field(self, t, name)
    }
    #[inline(always)]
    fn table_border(&self, t: LocalHandle) -> usize {
        self.heap.table(t).border()
    }
    #[inline(always)]
    fn table_get(&self, t: LocalHandle, key: SlotVal) -> SlotVal {
        self.heap.raw_get(t, key)
    }
    fn alloc_dict_table(&mut self, len: usize) -> Result<LocalHandle, LuaError> {
        self.allocate_table_priced(len, len, 0)
    }
    #[inline(always)]
    fn table_set(&mut self, t: LocalHandle, key: SlotVal, val: SlotVal) -> Result<(), LuaError> {
        self.raw_set_checked(t, key, val)?;
        Ok(())
    }
    #[inline(always)]
    fn table_encode_shape(&mut self, t: LocalHandle) -> Result<EncodeShape<LocalHandle>, LuaError> {
        let affordable = self.heap.fuel.affordable(fuel::VALUES_PER_FUEL);
        let Some((array_end, live_hash, visited)) = self.heap.table(t).live_shape(affordable)
        else {
            return Err(LuaError::Limit(self.heap.fuel.exhaust()));
        };
        self.charge_fuel(fuel::table_slots_scan(visited))?;
        Ok((array_end, live_hash, self.heap.table(t).metatable))
    }
    #[inline(always)]
    fn table_array_elem(&self, t: LocalHandle, index: usize) -> SlotVal {
        self.heap.table(t).array()[index]
    }
    #[inline(always)]
    fn for_each_hash_entry(
        &mut self,
        t: LocalHandle,
        mut f: impl FnMut(&mut Self, SlotVal, SlotVal) -> Result<(), LuaError>,
    ) -> Result<(), LuaError> {
        for i in 0..self.heap.table(t).entry_count() {
            let (k, v) = self.heap.table(t).entry(i);
            if !v.is_nil() {
                f(self, k, v)?;
            }
        }
        Ok(())
    }
    #[inline(always)]
    fn alloc_decoded_table(
        &mut self,
        header: TableHeader,
        mt: Option<LocalHandle>,
    ) -> Result<LocalHandle, LuaError> {
        let table = {
            let mut vm = self.oom_root_guard(&[mt.map_or(SlotVal::NIL, SlotVal::table)]);
            vm.allocate_table(header.alloc_array, header.alloc_hash)?
        };
        if let Some(mt_table) = mt {
            self.heap.set_metatable(table, Some(mt_table));
        }
        Ok(table)
    }
    #[inline(always)]
    fn ret_one(&mut self, _a: Args, val: SlotVal) -> Result<usize, LuaError> {
        self.results_slots(&[val])
    }
    #[inline(always)]
    fn push_get_result(&mut self, _a: Args, _idx: usize, val: SlotVal) -> Result<(), LuaError> {
        self.push(val)
    }
    #[inline(always)]
    fn finish_get_results(&mut self, _a: Args, count: usize) -> Result<usize, LuaError> {
        self.return_top(count)
    }
}

#[cfg(test)]
fn buf_prepare_write(vm: &mut Vm, id: LocalHandle, added: usize) -> Result<(), LuaError> {
    vm.prepare_write(id, added)
}
#[cfg(test)]
fn buf_append_bytes(vm: &mut Vm, id: LocalHandle, bytes: &[u8]) -> Result<(), LuaError> {
    vm.append_bytes(id, bytes)
}
#[cfg(test)]
fn prepare_dict(
    vm: &mut Vm,
    src: LocalHandle,
    expect_tables: bool,
) -> Result<Option<LocalHandle>, LuaError> {
    vm.prepare_dict(src, expect_tables)
}
#[cfg(test)]
fn serialize_get(
    vm: &mut Vm,
    input: &[u8],
    pos: &mut usize,
    dict_str: Option<LocalHandle>,
    dict_mt: Option<LocalHandle>,
    depth: u32,
) -> Result<SlotVal, LuaError> {
    vm.decode_value(input, pos, dict_str, dict_mt, depth)
}

#[cfg(test)]
mod tests;
