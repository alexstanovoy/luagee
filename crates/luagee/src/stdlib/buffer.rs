//! LuaJIT 2.1 `string.buffer` library (`require("string.buffer")`), pure Rust, `#![forbid(unsafe_code)]`,
//! deterministic, and bounded by `Limits` (memory, `string_length`, fuel, and serialization depth).
//!
//! Implements the exact LuaJIT 2.1 `lj_serialize.c` binary wire format (tags `0x00..=0x20+len`, U124 prefix
//! encoding, 0-based and 1-based tables, `dict` string interning, and `metatable` whitelist) with deterministic
//! insertion-order table serialization independent of `Keys::hash`.
//!
//! FFI-only raw-pointer methods (`putcdata`, `reserve`, `commit`, `ref`) are intentionally omitted (matching LuaJIT
//! built with `LJ_HASFFI=0`), as `luagee` has no FFI and never exposes raw memory addresses.

use std::sync::Arc;

use crate::number;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{ALLOCATION_FUEL, Args, LuaError, VALUES_PER_FUEL, Vm, VmBuf};
use crate::{Limit, work};

/// Fixed platform-independent base byte count for a `StringBuffer` payload (so `Lua::memory()` is identical
/// across 64-bit native and 32-bit `wasm32` targets).
const BUFFER_BASE_BYTES: usize = 96;

/// LuaJIT's `LJ_MAX_BUF` upper bound for length/index range checks.
const LJ_MAX_BUF: i32 = 0x7fff_ff00;

/// Minimum backing capacity when growing an owned buffer (matches LuaJIT's `LJ_MIN_SBUF`).
const MIN_BUFFER_CAP: usize = 32;

/// Upper bound on the initial size hint accepted by `buffer.new(size)` so a script cannot pre-reserve huge unused
/// storage; actual writes still grow up to `min(limits.string_length, limits.memory)`.
const MAX_INITIAL_HINT: usize = 1 << 12;

/// Maximum table nesting depth for `encode` / `decode` (matches LuaJIT's `LJ_SERIALIZE_DEPTH`).
const SERIALIZE_DEPTH: u32 = 100;

// LuaJIT 2.1 `lj_serialize.c` wire tags.
const SER_TAG_NIL: u32 = 0x00;
const SER_TAG_FALSE: u32 = 0x01;
const SER_TAG_TRUE: u32 = 0x02;
const SER_TAG_INT: u32 = 0x06;
const SER_TAG_NUM: u32 = 0x07;
const SER_TAG_TAB: u32 = 0x08;
const SER_TAG_DICT_MT: u32 = 0x0e;
const SER_TAG_DICT_STR: u32 = 0x0f;
const SER_TAG_STR: u32 = 0x20;

enum Backing {
    Owned(Vec<u8>),
    Cow {
        handle: LocalHandle,
        bytes: Arc<[u8]>,
    },
}

/// Mutable byte buffer userdata backing `string.buffer`.
pub(crate) struct StringBuffer {
    backing: Backing,
    read: usize,
    write: usize,
    /// Platform-independent backing capacity currently charged in `Userdata::bytes` (always 0 in `Cow` mode).
    charged_cap: usize,
    /// Private two-way string dictionary table (`1..=n -> str`, `str -> idx-1`).
    dict_str: Option<LocalHandle>,
    /// Private two-way metatable dictionary table (`1..=n -> mt`, `mt -> idx-1`).
    dict_mt: Option<LocalHandle>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StringBuffer>() <= BUFFER_BASE_BYTES);

impl StringBuffer {
    fn new(dict_str: Option<LocalHandle>, dict_mt: Option<LocalHandle>) -> Self {
        Self {
            backing: Backing::Owned(Vec::new()),
            read: 0,
            write: 0,
            charged_cap: 0,
            dict_str,
            dict_mt,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.write - self.read
    }

    #[inline]
    fn is_cow(&self) -> bool {
        matches!(self.backing, Backing::Cow { .. })
    }

    #[inline]
    fn readable(&self) -> &[u8] {
        match &self.backing {
            Backing::Owned(vec) => &vec[self.read..self.write],
            Backing::Cow { bytes, .. } => &bytes[self.read..self.write],
        }
    }

    /// GC roots held inside this buffer (`dict_str`, `dict_mt`, and any COW string anchor).
    pub(crate) fn gc_roots(&self) -> [Option<SlotVal>; 3] {
        let cow = match self.backing {
            Backing::Cow { handle, .. } => Some(SlotVal::String(handle)),
            Backing::Owned(_) => None,
        };
        [
            self.dict_str.map(SlotVal::Table),
            self.dict_mt.map(SlotVal::Table),
            cow,
        ]
    }
}

/// Registers the lazy `package.preload["string.buffer"]` module loader if `package.preload` is available.
pub(super) fn register_preload(vm: &mut Vm) -> Result<(), LuaError> {
    if let SlotVal::Table(package) = vm.get_field(vm.loaded, "package")? {
        if let SlotVal::Table(preload) = vm.get_field(package, "preload")? {
            let loader = vm.native("string.buffer", load_module, Vec::new())?;
            vm.set_field(preload, "string.buffer", loader)?;
        }
    }
    Ok(())
}

/// Instantiates the `string.buffer` module table and buffer metatable on first `require("string.buffer")`.
fn load_module(vm: &mut Vm, _args: Args) -> Result<usize, LuaError> {
    let mut vm = vm.root_guard();
    let mt = vm.allocate_table(0, 16)?;
    vm.push_root(SlotVal::Table(mt))?;
    let tostring_fn = vm.native("tostring", method_tostring, Vec::new())?;
    for (name, f) in [
        ("free", method_free as super::Native),
        ("reset", method_reset),
        ("skip", method_skip),
        ("set", method_set),
        ("put", method_put),
        ("putf", method_putf),
        ("get", method_get),
        ("encode", method_encode),
        ("decode", method_decode),
        ("__len", method_len),
        ("__concat", method_concat),
    ] {
        vm.register(mt, name, f)?;
    }
    vm.set_field(mt, "tostring", tostring_fn)?;
    vm.set_field(mt, "__tostring", tostring_fn)?;
    let mt_name = vm.new_string_slot(b"buffer")?;
    vm.set_field(mt, "__metatable", mt_name)?;
    vm.set_field(mt, "__index", SlotVal::Table(mt))?;

    let module = vm.allocate_table(0, 3)?;
    vm.push_root(SlotVal::Table(module))?;
    let new_fn = vm.native("new", buffer_new, vec![SlotVal::Table(mt)])?;
    vm.set_field(module, "new", new_fn)?;
    vm.register(module, "encode", buffer_encode)?;
    vm.register(module, "decode", buffer_decode)?;
    vm.results_slots(&[SlotVal::Table(module)])
}

// --- argument helpers ----------------------------------------------------------------------------------------

fn is_buffer(vm: &Vm, value: SlotVal) -> Option<LocalHandle> {
    let SlotVal::Userdata(id) = value else {
        return None;
    };
    vm.heap
        .userdata
        .get(id)
        .data
        .is::<StringBuffer>()
        .then_some(id)
}

fn check_buffer(vm: &mut Vm, args: Args, i: usize) -> Result<LocalHandle, LuaError> {
    vm.check_args(args)?;
    if let Some(id) = is_buffer(vm, vm.arg_slot(args, i)) {
        return Ok(id);
    }
    Err(vm.arg_type_error(args, i, "buffer"))
}

fn buf_ref(vm: &Vm, id: LocalHandle) -> &StringBuffer {
    vm.heap
        .userdata
        .get(id)
        .data
        .downcast_ref::<StringBuffer>()
        .expect("verified StringBuffer userdata")
}

fn buf_mut(vm: &mut Vm, id: LocalHandle) -> &mut StringBuffer {
    vm.heap
        .userdata
        .get_mut(id)
        .data
        .downcast_mut::<StringBuffer>()
        .expect("verified StringBuffer userdata")
}

/// Strict LuaJIT `lj_lib_checkstrx`: requires an actual string without number coercion.
fn check_strict_string(vm: &mut Vm, args: Args, i: usize) -> Result<LocalHandle, LuaError> {
    vm.check_args(args)?;
    match vm.arg_slot(args, i) {
        SlotVal::String(s) => Ok(s),
        _ => Err(vm.arg_type_error(args, i, "string")),
    }
}

/// Strict LuaJIT `lj_lib_checkintrange`: requires an actual number in `[min, max]` without string coercion.
fn check_int_range(vm: &mut Vm, args: Args, i: usize, min: i32, max: i32) -> Result<i32, LuaError> {
    vm.check_args(args)?;
    let SlotVal::Number(n) = vm.arg_slot(args, i) else {
        return Err(vm.arg_type_error(args, i, "number"));
    };
    let v = number::to_int32_indefinite(n);
    if v >= min && v <= max {
        Ok(v)
    } else {
        Err(vm.arg_error(args, i, "number out of range"))
    }
}

// --- backing storage management (bounded & accounted) --------------------------------------------------------

/// Frees owned backing storage and refunds its capacity in `Userdata::bytes` and `Heap::memory`.
fn buf_free_backing(vm: &mut Vm, id: LocalHandle) -> Result<(), LuaError> {
    {
        let buf = buf_mut(vm, id);
        buf.backing = Backing::Owned(Vec::new());
        buf.read = 0;
        buf.write = 0;
        buf.charged_cap = 0;
    }
    vm.resize_userdata_bytes(id, BUFFER_BASE_BYTES)
}

/// Ensures `id` is in `Owned` mode with room to append `added` bytes at `write`, compacting or growing
/// deterministically while enforcing `limits.string_length`, `limits.memory`, and copy fuel BEFORE allocation.
fn buf_prepare_write(vm: &mut Vm, id: LocalHandle, added: usize) -> Result<(), LuaError> {
    let (live_len, read_pos, write_pos, cur_cap, is_cow) = {
        let buf = buf_ref(vm, id);
        (
            buf.len(),
            buf.read,
            buf.write,
            buf.charged_cap,
            buf.is_cow(),
        )
    };
    let required_live = live_len
        .checked_add(added)
        .ok_or_else(|| vm.string_overflow())?;
    if required_live > vm.limits.string_length {
        return Err(vm.string_overflow());
    }
    if required_live > isize::MAX as usize {
        return Err(LuaError::Limit(Limit::Memory));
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
            vm.charge_fuel(1 + (live_len / 16) as u64)?;
            work::visit(work::Work::Bytes, live_len);
            let buf = buf_mut(vm, id);
            if let Backing::Owned(vec) = &mut buf.backing {
                vec.copy_within(read_pos..write_pos, 0);
                vec.truncate(live_len);
            }
            buf.read = 0;
            buf.write = live_len;
            return Ok(());
        }
    }

    // Must allocate or grow into a fresh/larger owned Vec<u8> (also handles COW materialization).
    let target_min = if is_cow || required_live > cur_cap {
        required_live
    } else {
        // Slack was < 1/8 of cap; grow past `write_pos + added` to avoid O(n^2) repeated compaction.
        write_pos
            .checked_add(added)
            .unwrap_or(vm.limits.string_length)
            .min(vm.limits.string_length)
    };
    let mut new_cap = cur_cap.max(MIN_BUFFER_CAP);
    while new_cap < target_min {
        new_cap = new_cap.saturating_mul(2);
        if new_cap >= vm.limits.string_length {
            new_cap = vm.limits.string_length;
            break;
        }
    }
    new_cap = new_cap.min(vm.limits.string_length).max(required_live);

    // If doubling crosses the remaining memory ceiling, fall back to exact `required_live` so writes near the
    // memory cap still succeed when the exact size fits.
    let room = vm.heap.ceiling().saturating_sub(vm.heap.memory);
    let want_delta = new_cap.saturating_sub(cur_cap);
    if want_delta > room {
        let min_delta = required_live.saturating_sub(cur_cap);
        if min_delta > room {
            return Err(LuaError::Limit(Limit::Memory));
        }
        new_cap = required_live;
    }

    // Pay fuel for relocating live bytes before allocating.
    vm.charge_fuel(1 + (live_len / 16) as u64)?;
    work::visit(work::Work::Bytes, live_len);

    // Account new capacity in heap memory BEFORE host allocation.
    let new_total = BUFFER_BASE_BYTES
        .checked_add(new_cap)
        .ok_or(LuaError::Limit(Limit::Memory))?;
    vm.resize_userdata_bytes(id, new_total)?;

    let buf = buf_mut(vm, id);
    let mut next = Vec::with_capacity(new_cap);
    match &buf.backing {
        Backing::Owned(old) => next.extend_from_slice(&old[read_pos..write_pos]),
        Backing::Cow { bytes, .. } => next.extend_from_slice(&bytes[read_pos..write_pos]),
    }
    buf.backing = Backing::Owned(next);
    buf.read = 0;
    buf.write = live_len;
    buf.charged_cap = new_cap;
    Ok(())
}

/// Appends `bytes` to `id`, charging copy fuel, enforcing `string_length` and `memory`, and growing as needed.
fn buf_append_bytes(vm: &mut Vm, id: LocalHandle, bytes: &[u8]) -> Result<(), LuaError> {
    if bytes.is_empty() {
        return Ok(());
    }
    vm.charge_fuel((bytes.len() / 16) as u64)?;
    work::visit(work::Work::Bytes, bytes.len());
    buf_prepare_write(vm, id, bytes.len())?;
    let buf = buf_mut(vm, id);
    let Backing::Owned(vec) = &mut buf.backing else {
        unreachable!("buf_prepare_write leaves Owned backing")
    };
    vec.extend_from_slice(bytes);
    buf.write = vec.len();
    Ok(())
}

/// Appends `bytes` assuming `buf_prepare_write` has already made room for them.
fn buf_append_reserved(vm: &mut Vm, id: LocalHandle, bytes: &[u8]) {
    let buf = buf_mut(vm, id);
    let Backing::Owned(vec) = &mut buf.backing else {
        unreachable!("buf_prepare_write leaves Owned backing")
    };
    vec.extend_from_slice(bytes);
    buf.write = vec.len();
}

/// Creates a Lua string from `buf.readable()[offset..offset + len]` without copying the backing `Vec<u8>`.
fn buf_slice_to_string(
    vm: &mut Vm,
    id: LocalHandle,
    offset: usize,
    len: usize,
) -> Result<SlotVal, LuaError> {
    if len == 0 {
        return vm.new_string_slot(b"");
    }
    let cow = match &buf_ref(vm, id).backing {
        Backing::Cow { bytes, .. } => Some((bytes.clone(), buf_ref(vm, id).read)),
        Backing::Owned(_) => None,
    };
    if let Some((arc, read)) = cow {
        return vm.new_string_slot(&arc[read + offset..read + offset + len]);
    }
    // Temporarily move the Vec out of the userdata so `new_string_slot` can borrow `&mut Vm` without copying;
    // unconditionally restore it before returning (even on error).
    let (vec, read) = {
        let buf = buf_mut(vm, id);
        let read = buf.read;
        let Backing::Owned(v) = &mut buf.backing else {
            unreachable!("checked Owned above")
        };
        (std::mem::take(v), read)
    };
    let result = vm.new_string_slot(&vec[read + offset..read + offset + len]);
    {
        let buf = buf_mut(vm, id);
        let Backing::Owned(v) = &mut buf.backing else {
            unreachable!("backing remains Owned across new_string_slot")
        };
        *v = vec;
    }
    result
}

// --- module functions ----------------------------------------------------------------------------------------

/// Prepares a private two-way dictionary table from `options.dict` (strings) or `options.metatable` (tables).
fn prepare_dict(
    vm: &mut Vm,
    src: LocalHandle,
    expect_tables: bool,
) -> Result<Option<LocalHandle>, LuaError> {
    let len = vm.heap.table(src).border();
    if len == 0 {
        return Ok(None);
    }
    vm.charge_fuel(1 + (len / VALUES_PER_FUEL) as u64)?;
    let mut vm = vm.root_guard();
    let dst = vm.allocate_table(len, len)?;
    vm.push_root(SlotVal::Table(dst))?;
    for i in 1..=len {
        vm.charge_fuel(1)?;
        let val = vm.heap.tables.get(src).get_int(i as i64, &vm.heap.hasher);
        let valid = if expect_tables {
            matches!(val, SlotVal::Table(_))
        } else {
            matches!(val, SlotVal::String(_))
        };
        if valid {
            vm.raw_set_checked(dst, SlotVal::Number(i as f64), val)?;
            if vm.heap.raw_get(dst, val) == SlotVal::Nil {
                vm.raw_set_checked(dst, val, SlotVal::Number((i - 1) as f64))?;
            }
        } else if val == SlotVal::Boolean(false) {
            vm.raw_set_checked(dst, SlotVal::Number(i as f64), SlotVal::Boolean(false))?;
        } else {
            return Err(vm.error("bad options table"));
        }
    }
    Ok(Some(dst))
}

fn buffer_new(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let SlotVal::Table(mt) = vm.native_upvalue(args, 0) else {
        unreachable!("buffer.new holds buffer metatable")
    };
    let mut size: usize = 0;
    let mut opt_arg: usize = 0;
    if args.count > 0 && !matches!(vm.arg_slot(args, 0), SlotVal::Table(_)) {
        opt_arg = 1;
        if vm.arg_slot(args, 0) != SlotVal::Nil {
            size = check_int_range(vm, args, 0, 0, LJ_MAX_BUF)? as usize;
        }
    }
    let mut vm = vm.root_guard();
    let mut dict_str = None;
    let mut dict_mt = None;
    if opt_arg < args.count {
        let options = vm.check_table_local(args, opt_arg)?;
        vm.push_root(SlotVal::Table(options))?;
        if let SlotVal::Table(dict) = vm.get_field(options, "dict")? {
            dict_str = prepare_dict(&mut vm, dict, false)?;
            if let Some(d) = dict_str {
                vm.push_root(SlotVal::Table(d))?;
            }
        }
        if let SlotVal::Table(mt_dict) = vm.get_field(options, "metatable")? {
            dict_mt = prepare_dict(&mut vm, mt_dict, true)?;
            if let Some(d) = dict_mt {
                vm.push_root(SlotVal::Table(d))?;
            }
        }
    }

    vm.charge_fuel(ALLOCATION_FUEL)?;
    let ud = vm.heap.new_userdata_charged(
        Box::new(StringBuffer::new(dict_str, dict_mt)),
        Some(mt),
        BUFFER_BASE_BYTES,
    )?;
    if let Some(d) = dict_str {
        vm.heap.barrier(SlotVal::Table(d));
    }
    if let Some(d) = dict_mt {
        vm.heap.barrier(SlotVal::Table(d));
    }
    vm.push_root(SlotVal::Userdata(ud))?;

    let hint = size.min(MAX_INITIAL_HINT).min(vm.limits.string_length);
    if hint > 0 {
        let cap = hint.max(MIN_BUFFER_CAP).min(vm.limits.string_length);
        let new_total = BUFFER_BASE_BYTES
            .checked_add(cap)
            .ok_or(LuaError::Limit(Limit::Memory))?;
        vm.resize_userdata_bytes(ud, new_total)?;
        let buf = buf_mut(&mut vm, ud);
        buf.backing = Backing::Owned(Vec::with_capacity(cap));
        buf.charged_cap = cap;
    }

    vm.results_slots(&[SlotVal::Userdata(ud)])
}

fn buffer_encode(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let value = vm.check_any_slot(args, 0)?;
    vm.with_buf(|vm, out| {
        let mut sink = VmBufSink(out);
        serialize_put(vm, &mut sink, value, None, None, SERIALIZE_DEPTH)?;
        vm.push_string(out.as_slice())
    })
}

fn buffer_decode(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let str_id = check_strict_string(vm, args, 0)?;
    let bytes = vm.heap.string_arc(str_id);
    let mut pos = 0usize;
    let value = serialize_get(vm, &bytes, &mut pos, None, None, SERIALIZE_DEPTH)?;
    if pos != bytes.len() {
        return Err(vm.error("left-over data in buffer"));
    }
    vm.results_slots(&[value])
}

// --- buffer methods ------------------------------------------------------------------------------------------

fn method_free(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    buf_free_backing(vm, id)?;
    vm.results_slots(&[SlotVal::Userdata(id)])
}

fn method_reset(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let buf = buf_mut(vm, id);
    if buf.is_cow() {
        buf.backing = Backing::Owned(Vec::new());
        buf.charged_cap = 0;
    } else if let Backing::Owned(vec) = &mut buf.backing {
        vec.clear();
    }
    buf.read = 0;
    buf.write = 0;
    vm.results_slots(&[SlotVal::Userdata(id)])
}

fn method_skip(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let n = check_int_range(vm, args, 1, 0, LJ_MAX_BUF)? as usize;
    let buf = buf_mut(vm, id);
    let len = buf.len();
    if n < len {
        buf.read += n;
    } else if buf.is_cow() {
        buf.read = buf.write;
    } else {
        if let Backing::Owned(vec) = &mut buf.backing {
            vec.clear();
        }
        buf.read = 0;
        buf.write = 0;
    }
    vm.results_slots(&[SlotVal::Userdata(id)])
}

fn method_set(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let str_id = check_strict_string(vm, args, 1)?;
    buf_free_backing(vm, id)?;
    let bytes = vm.heap.string_arc(str_id);
    let len = bytes.len();
    {
        let buf = buf_mut(vm, id);
        buf.backing = Backing::Cow {
            handle: str_id,
            bytes,
        };
        buf.read = 0;
        buf.write = len;
        buf.charged_cap = 0;
    }
    vm.heap.barrier(SlotVal::String(str_id));
    vm.results_slots(&[SlotVal::Userdata(id)])
}

fn method_put(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::Userdata(id))?;
    for arg in 1..args.count {
        vm.charge_fuel(1)?;
        let mut value = vm.arg_slot(args, arg);
        let mut tried_tostring = false;
        loop {
            match value {
                SlotVal::String(s) => {
                    let bytes = vm.heap.string_arc(s);
                    buf_append_bytes(&mut vm, id, &bytes)?;
                    break;
                }
                SlotVal::Number(n) => {
                    let mut tmp = [0u8; 24];
                    if let Some(bytes) = number::format_int_bytes(n, &mut tmp) {
                        buf_append_bytes(&mut vm, id, bytes)?;
                    } else {
                        let text = vm.format_number(n)?;
                        buf_append_bytes(&mut vm, id, text.as_bytes())?;
                    }
                    break;
                }
                SlotVal::Userdata(_) if is_buffer(&vm, value).is_some() => {
                    let other_id = is_buffer(&vm, value).expect("checked buffer");
                    if other_id == id {
                        return Err(vm.arg_error(args, arg, "cannot put buffer into itself"));
                    }
                    let other_len = buf_ref(&vm, other_id).len();
                    if other_len > 0 {
                        let cow = match &buf_ref(&vm, other_id).backing {
                            Backing::Cow { bytes, .. } => {
                                Some((bytes.clone(), buf_ref(&vm, other_id).read))
                            }
                            Backing::Owned(_) => None,
                        };
                        if let Some((arc, read)) = cow {
                            buf_append_bytes(&mut vm, id, &arc[read..read + other_len])?;
                        } else {
                            vm.charge_fuel((other_len / 16) as u64)?;
                            work::visit(work::Work::Bytes, other_len);
                            buf_prepare_write(&mut vm, id, other_len)?;
                            let mut chunk = [0u8; 4096];
                            let mut copied = 0;
                            while copied < other_len {
                                let take = (other_len - copied).min(chunk.len());
                                {
                                    let src = buf_ref(&vm, other_id);
                                    chunk[..take]
                                        .copy_from_slice(&src.readable()[copied..copied + take]);
                                }
                                buf_append_reserved(&mut vm, id, &chunk[..take]);
                                copied += take;
                            }
                        }
                    }
                    break;
                }
                _ if !tried_tostring => {
                    let handler = vm.metamethod(value, vm.names.tostring);
                    if handler.is_nil() {
                        return Err(vm.arg_type_error(args, arg, "string/number/__tostring"));
                    }
                    tried_tostring = true;
                    value = vm.call_meta(handler, &[value])?;
                }
                _ => {
                    // Preserve type name of the returned value on failed retry (matches LuaJIT `lib_buffer.c:143`).
                    let got = value.type_name();
                    return Err(vm.arg_error(
                        args,
                        arg,
                        &format!("string/number/__tostring expected, got {got}"),
                    ));
                }
            }
        }
    }
    vm.results_slots(&[SlotVal::Userdata(id)])
}

fn method_putf(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::Userdata(id))?;
    vm.with_buf(|vm, out| {
        super::string::format_into(vm, args, 1, out)?;
        buf_append_bytes(vm, id, out.as_slice())
    })?;
    vm.results_slots(&[SlotVal::Userdata(id)])
}

fn method_get(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let count = if args.count <= 1 { 1 } else { args.count - 1 };
    if count >= super::base::MAX_RESULTS {
        return Err(vm.error("too many results"));
    }
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::Userdata(id))?;
    if args.count <= 1 {
        let len = buf_ref(&vm, id).len();
        let s = buf_slice_to_string(&mut vm, id, 0, len)?;
        let buf = buf_mut(&mut vm, id);
        if buf.is_cow() {
            buf.read = buf.write;
        } else {
            if let Backing::Owned(vec) = &mut buf.backing {
                vec.clear();
            }
            buf.read = 0;
            buf.write = 0;
        }
        return vm.results_slots(&[s]);
    }
    for arg in 1..args.count {
        vm.charge_fuel(1)?;
        let want = match vm.arg_slot(args, arg) {
            SlotVal::Nil => usize::MAX,
            _ => check_int_range(&mut vm, args, arg, 0, LJ_MAX_BUF)? as usize,
        };
        let avail = buf_ref(&vm, id).len();
        let take = want.min(avail);
        let s = buf_slice_to_string(&mut vm, id, 0, take)?;
        buf_mut(&mut vm, id).read += take;
        vm.push(s)?;
    }
    let buf = buf_mut(&mut vm, id);
    if buf.read == buf.write && !buf.is_cow() {
        if let Backing::Owned(vec) = &mut buf.backing {
            vec.clear();
        }
        buf.read = 0;
        buf.write = 0;
    }
    vm.return_top(count)
}

fn method_tostring(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let len = buf_ref(vm, id).len();
    let s = buf_slice_to_string(vm, id, 0, len)?;
    vm.results_slots(&[s])
}

fn method_len(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let len = buf_ref(vm, id).len();
    vm.results_slots(&[SlotVal::Number(len as f64)])
}

fn method_concat(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let left = vm.arg_slot(args, 0);
    let right = vm.arg_slot(args, 1);
    let is_concat_operand = |vm: &Vm, v: SlotVal| {
        matches!(v, SlotVal::String(_) | SlotVal::Number(_)) || is_buffer(vm, v).is_some()
    };
    if !is_concat_operand(vm, left) {
        let handler = vm.metamethod(left, vm.names.concat);
        if !handler.is_nil() {
            let res = vm.call_meta(handler, &[left, right])?;
            return vm.results_slots(&[res]);
        }
        return Err(vm.error(format!(
            "attempt to concatenate a {} value",
            left.type_name()
        )));
    }
    if !is_concat_operand(vm, right) {
        let handler = vm.metamethod(right, vm.names.concat);
        if !handler.is_nil() {
            let res = vm.call_meta(handler, &[left, right])?;
            return vm.results_slots(&[res]);
        }
        return Err(vm.error(format!(
            "attempt to concatenate a {} value",
            right.type_name()
        )));
    }
    let result = vm.with_buf(|vm, out| {
        for operand in [left, right] {
            if let Some(id) = is_buffer(vm, operand) {
                let len = buf_ref(vm, id).len();
                if len > 0 {
                    let cow = match &buf_ref(vm, id).backing {
                        Backing::Cow { bytes, .. } => Some((bytes.clone(), buf_ref(vm, id).read)),
                        Backing::Owned(_) => None,
                    };
                    if let Some((arc, read)) = cow {
                        out.extend(vm, &arc[read..read + len])?;
                    } else {
                        let (vec, read) = {
                            let buf = buf_mut(vm, id);
                            let read = buf.read;
                            let Backing::Owned(v) = &mut buf.backing else {
                                unreachable!("checked Owned")
                            };
                            (std::mem::take(v), read)
                        };
                        let res = out.extend(vm, &vec[read..read + len]);
                        {
                            let buf = buf_mut(vm, id);
                            let Backing::Owned(v) = &mut buf.backing else {
                                unreachable!("backing remains Owned")
                            };
                            *v = vec;
                        }
                        res?;
                    }
                }
            } else {
                let _ = out.extend_value(vm, operand)?;
            }
        }
        vm.new_string_slot(out.as_slice())
    })?;
    vm.results_slots(&[result])
}

fn method_encode(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let value = vm.check_any_slot(args, 1)?;
    let (saved_len, dict_str, dict_mt) = {
        let buf = buf_ref(vm, id);
        (buf.len(), buf.dict_str, buf.dict_mt)
    };
    let mut sink = BufferSink { id };
    if let Err(err) = serialize_put(vm, &mut sink, value, dict_str, dict_mt, SERIALIZE_DEPTH) {
        // Roll back any bytes written during the failed encode so the buffer stays intact.
        let buf = buf_mut(vm, id);
        let target_write = buf.read + saved_len;
        if let Backing::Owned(vec) = &mut buf.backing {
            vec.truncate(target_write);
        }
        buf.write = target_write;
        return Err(err);
    }
    vm.results_slots(&[SlotVal::Userdata(id)])
}

fn method_decode(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let id = check_buffer(vm, args, 0)?;
    let (dict_str, dict_mt, read_pos, write_pos, is_cow) = {
        let buf = buf_ref(vm, id);
        (buf.dict_str, buf.dict_mt, buf.read, buf.write, buf.is_cow())
    };
    let mut vm = vm.root_guard();
    vm.push_root(SlotVal::Userdata(id))?;
    let (value, new_pos) = if is_cow {
        let arc = match &buf_ref(&vm, id).backing {
            Backing::Cow { bytes, .. } => bytes.clone(),
            Backing::Owned(_) => unreachable!("checked Cow"),
        };
        let mut pos = read_pos;
        let val = serialize_get(
            &mut vm,
            &arc[..write_pos],
            &mut pos,
            dict_str,
            dict_mt,
            SERIALIZE_DEPTH,
        )?;
        (val, pos)
    } else {
        // Temporarily take the Vec out so decoding can read `&[u8]` directly with zero copy,
        // and unconditionally restore it even on decode error (leaving `buf.read` unchanged on error).
        let vec = {
            let buf = buf_mut(&mut vm, id);
            let Backing::Owned(v) = &mut buf.backing else {
                unreachable!("checked Owned")
            };
            std::mem::take(v)
        };
        let mut pos = read_pos;
        let res = serialize_get(
            &mut vm,
            &vec[..write_pos],
            &mut pos,
            dict_str,
            dict_mt,
            SERIALIZE_DEPTH,
        );
        {
            let buf = buf_mut(&mut vm, id);
            let Backing::Owned(v) = &mut buf.backing else {
                unreachable!("backing remains Owned")
            };
            *v = vec;
        }
        (res?, pos)
    };

    let buf = buf_mut(&mut vm, id);
    buf.read = new_pos;
    if buf.read == buf.write && !buf.is_cow() {
        if let Backing::Owned(vec) = &mut buf.backing {
            vec.clear();
        }
        buf.read = 0;
        buf.write = 0;
    }
    vm.results_slots(&[value])
}

// --- LuaJIT 2.1 wire serializer (`lj_serialize.c`) -----------------------------------------------------------

trait EncodeSink {
    fn write_bytes(&mut self, vm: &mut Vm, bytes: &[u8]) -> Result<(), LuaError>;
    fn write_byte(&mut self, vm: &mut Vm, byte: u8) -> Result<(), LuaError> {
        self.write_bytes(vm, &[byte])
    }
}

struct VmBufSink<'a>(&'a mut VmBuf);

impl EncodeSink for VmBufSink<'_> {
    fn write_bytes(&mut self, vm: &mut Vm, bytes: &[u8]) -> Result<(), LuaError> {
        self.0.extend(vm, bytes)
    }

    fn write_byte(&mut self, vm: &mut Vm, byte: u8) -> Result<(), LuaError> {
        self.0.push(vm, byte)
    }
}

struct BufferSink {
    id: LocalHandle,
}

impl EncodeSink for BufferSink {
    fn write_bytes(&mut self, vm: &mut Vm, bytes: &[u8]) -> Result<(), LuaError> {
        buf_append_bytes(vm, self.id, bytes)
    }
}

fn write_u124(vm: &mut Vm, sink: &mut impl EncodeSink, v: u32) -> Result<(), LuaError> {
    if v < 0xe0 {
        sink.write_byte(vm, v as u8)
    } else if v < 0x1fe0 {
        let d = v - 0xe0;
        sink.write_bytes(vm, &[0xe0 | ((d >> 8) as u8), (d & 0xff) as u8])
    } else {
        let b = v.to_le_bytes();
        sink.write_bytes(vm, &[0xff, b[0], b[1], b[2], b[3]])
    }
}

fn read_u124(input: &[u8], pos: &mut usize) -> Option<u32> {
    let &first = input.get(*pos)?;
    *pos += 1;
    let v = u32::from(first);
    if v < 0xe0 {
        Some(v)
    } else if v != 0xff {
        let &second = input.get(*pos)?;
        *pos += 1;
        Some(((v & 0x1f) << 8) + u32::from(second) + 0xe0)
    } else {
        let slice = input.get(*pos..*pos + 4)?;
        *pos += 4;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }
}

fn write_string(vm: &mut Vm, sink: &mut impl EncodeSink, s: LocalHandle) -> Result<(), LuaError> {
    let bytes = vm.heap.string_arc(s);
    let len = u32::try_from(bytes.len()).map_err(|_| vm.string_overflow())?;
    let tag = SER_TAG_STR
        .checked_add(len)
        .ok_or_else(|| vm.string_overflow())?;
    write_u124(vm, sink, tag)?;
    sink.write_bytes(vm, &bytes)
}

fn serialize_put(
    vm: &mut Vm,
    sink: &mut impl EncodeSink,
    value: SlotVal,
    dict_str: Option<LocalHandle>,
    dict_mt: Option<LocalHandle>,
    depth: u32,
) -> Result<(), LuaError> {
    vm.charge_fuel(1)?;
    match value {
        SlotVal::Nil => sink.write_byte(vm, SER_TAG_NIL as u8),
        SlotVal::Boolean(false) => sink.write_byte(vm, SER_TAG_FALSE as u8),
        SlotVal::Boolean(true) => sink.write_byte(vm, SER_TAG_TRUE as u8),
        SlotVal::Number(n) => {
            let bits = if n.is_nan() {
                number::det::CANON_NAN.to_bits()
            } else {
                n.to_bits()
            };
            let b = bits.to_le_bytes();
            sink.write_bytes(
                vm,
                &[
                    SER_TAG_NUM as u8,
                    b[0],
                    b[1],
                    b[2],
                    b[3],
                    b[4],
                    b[5],
                    b[6],
                    b[7],
                ],
            )
        }
        SlotVal::String(s) => write_string(vm, sink, s),
        SlotVal::Table(t) => {
            if depth == 0 {
                return Err(vm.error("too deep to serialize"));
            }
            let next_depth = depth - 1;
            let per_fuel = VALUES_PER_FUEL;
            let affordable = vm.heap.fuel.affordable(per_fuel);
            let Some((array_end, live_hash, visited)) = vm.heap.table(t).live_shape(affordable)
            else {
                return Err(vm.heap.fuel.exhaust());
            };
            vm.charge_fuel((visited / per_fuel) as u64)?;

            // Metatable dictionary tag (if the table's metatable is whitelisted in `dict_mt`).
            if let (Some(dmt), Some(mt)) = (dict_mt, vm.heap.table(t).metatable) {
                if let SlotVal::Number(idx) = vm.heap.raw_get(dmt, SlotVal::Table(mt)) {
                    sink.write_byte(vm, SER_TAG_DICT_MT as u8)?;
                    write_u124(vm, sink, idx as u32)?;
                }
            }

            // LuaJIT 1-based array count is `array_end + 1` (slot 0 omitted -> tag +4).
            let has_array = array_end > 0;
            let has_hash = live_hash > 0;
            let tag = SER_TAG_TAB + u32::from(has_hash) + if has_array { 4 } else { 0 };
            sink.write_byte(vm, tag as u8)?;
            if has_array {
                let narray = u32::try_from(array_end + 1).map_err(|_| vm.string_overflow())?;
                write_u124(vm, sink, narray)?;
            }
            if has_hash {
                let nhash = u32::try_from(live_hash).map_err(|_| vm.string_overflow())?;
                write_u124(vm, sink, nhash)?;
            }

            // Array part in deterministic index order `1..=array_end`.
            for i in 0..array_end {
                let elem = vm.heap.table(t).array()[i];
                serialize_put(vm, sink, elem, dict_str, dict_mt, next_depth)?;
            }

            // Hash part in deterministic insertion order (independent of `Keys::hash`).
            if has_hash {
                let entry_count = vm.heap.table(t).entry_count();
                for i in 0..entry_count {
                    let (k, v) = vm.heap.table(t).entry(i);
                    if v.is_nil() {
                        continue;
                    }
                    if let (Some(dstr), SlotVal::String(ks)) = (dict_str, k) {
                        if let SlotVal::Number(idx) = vm.heap.raw_get(dstr, SlotVal::String(ks)) {
                            sink.write_byte(vm, SER_TAG_DICT_STR as u8)?;
                            write_u124(vm, sink, idx as u32)?;
                        } else {
                            write_string(vm, sink, ks)?;
                        }
                    } else {
                        serialize_put(vm, sink, k, dict_str, dict_mt, next_depth)?;
                    }
                    serialize_put(vm, sink, v, dict_str, dict_mt, next_depth)?;
                }
            }
            Ok(())
        }
        other => Err(vm.error(format!("cannot serialize '{}'", other.type_name()))),
    }
}

fn serialize_get(
    vm: &mut Vm,
    input: &[u8],
    pos: &mut usize,
    dict_str: Option<LocalHandle>,
    dict_mt: Option<LocalHandle>,
    depth: u32,
) -> Result<SlotVal, LuaError> {
    vm.charge_fuel(1)?;
    let Some(mut tp) = read_u124(input, pos) else {
        return Err(vm.error("unexpected end of buffer"));
    };
    if tp >= SER_TAG_STR {
        let len = (tp - SER_TAG_STR) as usize;
        let Some(slice) = input.get(*pos..(*pos).saturating_add(len)) else {
            return Err(vm.error("unexpected end of buffer"));
        };
        *pos += len;
        return vm.new_string_slot(slice);
    }
    match tp {
        SER_TAG_NIL => Ok(SlotVal::Nil),
        SER_TAG_FALSE => Ok(SlotVal::Boolean(false)),
        SER_TAG_TRUE => Ok(SlotVal::Boolean(true)),
        SER_TAG_INT => {
            let Some(slice) = input.get(*pos..(*pos).saturating_add(4)) else {
                return Err(vm.error("unexpected end of buffer"));
            };
            *pos += 4;
            let n = i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
            Ok(SlotVal::Number(f64::from(n)))
        }
        SER_TAG_NUM => {
            let Some(slice) = input.get(*pos..(*pos).saturating_add(8)) else {
                return Err(vm.error("unexpected end of buffer"));
            };
            *pos += 8;
            let bits = u64::from_le_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ]);
            let n = f64::from_bits(bits);
            Ok(SlotVal::Number(if n.is_nan() {
                number::det::CANON_NAN
            } else {
                n
            }))
        }
        SER_TAG_DICT_STR => {
            let Some(idx) = read_u124(input, pos) else {
                return Err(vm.error("unexpected end of buffer"));
            };
            let one_based = i64::from(idx) + 1;
            if let Some(dstr) = dict_str {
                let val = vm.heap.tables.get(dstr).get_int(one_based, &vm.heap.hasher);
                if matches!(val, SlotVal::String(_)) {
                    return Ok(val);
                }
            }
            Err(vm.error(format!("cannot deserialize dictionary index {one_based}")))
        }
        SER_TAG_TAB..=SER_TAG_DICT_MT => {
            if depth == 0 {
                return Err(vm.error("too deep to serialize"));
            }
            let next_depth = depth - 1;
            let mut mt = None;
            if tp == SER_TAG_DICT_MT {
                let Some(idx) = read_u124(input, pos) else {
                    return Err(vm.error("unexpected end of buffer"));
                };
                let one_based = i64::from(idx) + 1;
                let found = dict_mt.and_then(|dmt| {
                    match vm.heap.tables.get(dmt).get_int(one_based, &vm.heap.hasher) {
                        SlotVal::Table(t) => Some(t),
                        _ => None,
                    }
                });
                let Some(mt_table) = found else {
                    return Err(
                        vm.error(format!("cannot deserialize dictionary index {one_based}"))
                    );
                };
                mt = Some(mt_table);
                let Some(next_tp) = read_u124(input, pos) else {
                    return Err(vm.error("unexpected end of buffer"));
                };
                if !(SER_TAG_TAB..SER_TAG_DICT_MT).contains(&next_tp) {
                    return Err(vm.error(format!("cannot deserialize tag 0x{next_tp:02x}")));
                }
                tp = next_tp;
            }
            let narray = if tp >= SER_TAG_TAB + 2 {
                let Some(n) = read_u124(input, pos) else {
                    return Err(vm.error("unexpected end of buffer"));
                };
                n as usize
            } else {
                0
            };
            let nhash = if (tp & 1) != 0 {
                let Some(n) = read_u124(input, pos) else {
                    return Err(vm.error("unexpected end of buffer"));
                };
                n as usize
            } else {
                0
            };
            let one_based_array = tp >= SER_TAG_TAB + 4;
            let array_items = if one_based_array {
                narray.saturating_sub(1)
            } else {
                narray
            };

            // Bound table allocation against remaining bytes BEFORE allocating (each value >= 1 byte,
            // each hash pair >= 2 bytes) so crafted headers cannot OOM host RAM.
            let remaining = input.len() - *pos;
            let min_bytes = (array_items as u64).saturating_add((nhash as u64).saturating_mul(2));
            if min_bytes > remaining as u64 {
                return Err(vm.error("unexpected end of buffer"));
            }

            let alloc_array = if narray > 0 {
                narray.saturating_sub(1)
            } else {
                0
            };
            let alloc_hash = nhash.saturating_add(usize::from(narray > 0 && !one_based_array));
            vm.charge_fuel(ALLOCATION_FUEL)?;
            let table = vm.allocate_table(alloc_array, alloc_hash)?;
            if let Some(mt_table) = mt {
                vm.heap.set_metatable(table, Some(mt_table));
            }
            let mut vm = vm.root_guard();
            vm.push_root(SlotVal::Table(table))?;

            if narray > 0 {
                let start = usize::from(one_based_array);
                for i in start..narray {
                    let elem = serialize_get(&mut vm, input, pos, dict_str, dict_mt, next_depth)?;
                    if !elem.is_nil() {
                        vm.raw_set_checked(table, SlotVal::Number(i as f64), elem)?;
                    }
                }
            }
            if nhash > 0 {
                let key_slot = vm.push_root(SlotVal::Nil)?;
                for _ in 0..nhash {
                    let key = serialize_get(&mut vm, input, pos, dict_str, dict_mt, next_depth)?;
                    vm.set_root(key_slot, key);
                    if key.is_nil() {
                        return Err(vm.error("table index is nil"));
                    }
                    if matches!(key, SlotVal::Number(n) if n.is_nan()) {
                        return Err(vm.error("table index is NaN"));
                    }
                    if vm.heap.raw_get(table, key) != SlotVal::Nil {
                        return Err(vm.error("duplicate table key"));
                    }
                    let val = serialize_get(&mut vm, input, pos, dict_str, dict_mt, next_depth)?;
                    vm.raw_set_checked(table, key, val)?;
                }
            }
            Ok(SlotVal::Table(table))
        }
        other => Err(vm.error(format!("cannot deserialize tag 0x{other:02x}"))),
    }
}

#[cfg(test)]
mod tests;
