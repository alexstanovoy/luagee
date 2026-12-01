//! Compact pure-Rust `cmsgpack` Lua library matching Valkey's `lua_cmsgpack` behavior.

use std::sync::Arc;

use luagee::{Error, Lua, LuaError, TableId, Value, Vm};

const MAX_NESTING: usize = 16;

/// Builds the `cmsgpack` table (not yet wrapped in readonly protection).
pub fn build_table(lua: &mut Lua) -> Result<TableId, Error> {
    let table = lua.vm().new_table().map_err(map_setup_err)?;
    lua.pin(Value::Table(table))?;

    let pack = lua.function(
        "cmsgpack.pack",
        Arc::new(|vm, args| {
            let n = args.len();
            if n == 0 {
                return Err(vm.error("cmsgpack.pack requires at least one argument"));
            }
            let mut out = Vec::new();
            for i in 0..n {
                let val = vm.arg(args, i);
                pack_value(vm, val, 0, &mut out)?;
            }
            let s = vm.new_string(&out)?;
            vm.results(&[s])
        }),
    )?;

    let unpack = lua.function(
        "cmsgpack.unpack",
        Arc::new(|vm, args| {
            let s = vm.check_string(args, 0)?;
            let bytes = vm.bytes(Value::String(s)).unwrap_or_default().to_vec();
            vm.charge_fuel(1 + (bytes.len() / 16) as u64)?;
            let mut dec = Decoder {
                bytes: &bytes,
                pos: 0,
            };
            let mut results = Vec::new();
            while dec.pos < dec.bytes.len() {
                let val = dec.decode_value(vm, 0)?;
                results.push(val);
            }
            vm.results(&results)
        }),
    )?;

    let unpack_one = lua.function(
        "cmsgpack.unpack_one",
        Arc::new(|vm, args| {
            let s = vm.check_string(args, 0)?;
            let offset = vm.opt_integer(args, 1, 0)?;
            unpack_limit_impl(vm, s, 1, offset)
        }),
    )?;

    let unpack_limit = lua.function(
        "cmsgpack.unpack_limit",
        Arc::new(|vm, args| {
            let s = vm.check_string(args, 0)?;
            let limit = vm.check_integer(args, 1)?;
            let offset = vm.opt_integer(args, 2, 0)?;
            unpack_limit_impl(vm, s, limit, offset)
        }),
    )?;

    for &(name, val) in &[
        (&b"pack"[..], pack),
        (&b"unpack"[..], unpack),
        (&b"unpack_one"[..], unpack_one),
        (&b"unpack_limit"[..], unpack_limit),
    ] {
        lua.vm()
            .raw_set_field(table, name, val)
            .map_err(map_setup_err)?;
    }
    lua.unpin(Value::Table(table))?;
    Ok(table)
}

fn map_setup_err(err: LuaError) -> Error {
    match err {
        LuaError::Limit(limit) => Error::Limit(limit),
        LuaError::Runtime(_) => Error::Runtime {
            message: "cmsgpack setup failed".to_owned(),
            traceback: Vec::new(),
        },
    }
}

fn unpack_limit_impl(
    vm: &mut Vm,
    s: luagee::StrId,
    limit: i64,
    offset: i64,
) -> Result<usize, LuaError> {
    let bytes = vm.bytes(Value::String(s)).unwrap_or_default().to_vec();
    if offset < 0 || (offset as usize) > bytes.len() {
        return Err(vm.error("Start offset is out of range"));
    }
    if limit < 0 {
        return Err(vm.error("Limit cannot be negative"));
    }
    let mut dec = Decoder {
        bytes: &bytes,
        pos: offset as usize,
    };
    let mut results = vec![Value::Number(-1.0)];
    let mut count = 0i64;
    while count < limit && dec.pos < dec.bytes.len() {
        let val = dec.decode_value(vm, 0)?;
        results.push(val);
        count += 1;
    }
    results[0] = if dec.pos >= dec.bytes.len() {
        Value::Number(-1.0)
    } else {
        Value::Number(dec.pos as f64)
    };
    vm.results(&results)
}

fn pack_value(vm: &mut Vm, val: Value, depth: usize, out: &mut Vec<u8>) -> Result<(), LuaError> {
    vm.charge_fuel(1)?;
    match val {
        Value::Nil => out.push(0xc0),
        Value::Boolean(false) => out.push(0xc2),
        Value::Boolean(true) => out.push(0xc3),
        Value::Number(n) => pack_number(n, out),
        Value::String(_) => {
            let len = vm.bytes(val).map_or(0, <[u8]>::len);
            vm.charge_fuel((len / 32) as u64)?;
            let bytes = vm.bytes(val).unwrap_or_default();
            pack_bytes(bytes, out);
        }
        Value::Table(t) => {
            if depth >= MAX_NESTING {
                out.push(0xc0);
            } else {
                pack_table(vm, t, depth + 1, out)?;
            }
        }
        _ => out.push(0xc0),
    }
    Ok(())
}

fn pack_number(n: f64, out: &mut Vec<u8>) {
    if n.is_finite() && n.trunc() == n && !(n == 0.0 && n.is_sign_negative()) {
        if (0.0..18_446_744_073_709_551_616.0).contains(&n) {
            let u = n as u64;
            if (u as f64) == n {
                if u <= 0x7f {
                    out.push(u as u8);
                } else if u <= 0xff {
                    out.push(0xcc);
                    out.push(u as u8);
                } else if u <= 0xffff {
                    out.push(0xcd);
                    out.extend_from_slice(&(u as u16).to_be_bytes());
                } else if u <= 0xffff_ffff {
                    out.push(0xce);
                    out.extend_from_slice(&(u as u32).to_be_bytes());
                } else {
                    out.push(0xcf);
                    out.extend_from_slice(&u.to_be_bytes());
                }
                return;
            }
        } else if (-9_223_372_036_854_775_808.0..0.0).contains(&n) {
            let i = n as i64;
            if (i as f64) == n {
                if i >= -32 {
                    out.push(i as i8 as u8);
                } else if i >= -128 {
                    out.push(0xd0);
                    out.push(i as i8 as u8);
                } else if i >= -32768 {
                    out.push(0xd1);
                    out.extend_from_slice(&(i as i16).to_be_bytes());
                } else if i >= -2_147_483_648 {
                    out.push(0xd2);
                    out.extend_from_slice(&(i as i32).to_be_bytes());
                } else {
                    out.push(0xd3);
                    out.extend_from_slice(&i.to_be_bytes());
                }
                return;
            }
        }
    }
    out.push(0xcb);
    out.extend_from_slice(&n.to_be_bytes());
}

fn pack_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    let len = bytes.len();
    if len < 32 {
        out.push(0xa0 | (len as u8));
    } else if len <= 0xff {
        out.push(0xd9);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0xda);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0xdb);
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
    out.extend_from_slice(bytes);
}

fn pack_table(
    vm: &mut Vm,
    table: TableId,
    depth: usize,
    out: &mut Vec<u8>,
) -> Result<(), LuaError> {
    let mut entries = Vec::new();
    let mut key = Value::Nil;
    let mut is_array = true;
    let mut max_idx: usize = 0;

    while let Some((k, v)) = vm.raw_next(table, key)? {
        if is_array {
            match k {
                Value::Number(n) => {
                    if let Some(i) = luagee::number::to_integer(n) {
                        if i >= 1 {
                            let idx = i as usize;
                            if idx > max_idx {
                                max_idx = idx;
                            }
                        } else {
                            is_array = false;
                        }
                    } else {
                        is_array = false;
                    }
                }
                _ => is_array = false,
            }
        }
        entries.push((k, v));
        key = k;
    }

    if is_array && max_idx == entries.len() {
        let len = max_idx;
        if len < 16 {
            out.push(0x90 | (len as u8));
        } else if len <= 0xffff {
            out.push(0xdc);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(0xdd);
            out.extend_from_slice(&(len as u32).to_be_bytes());
        }
        for i in 1..=len {
            let v = vm.raw_get(table, Value::Number(i as f64))?;
            pack_value(vm, v, depth, out)?;
        }
    } else {
        let len = entries.len();
        if len < 16 {
            out.push(0x80 | (len as u8));
        } else if len <= 0xffff {
            out.push(0xde);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(0xdf);
            out.extend_from_slice(&(len as u32).to_be_bytes());
        }
        for (k, v) in entries {
            pack_value(vm, k, depth, out)?;
            pack_value(vm, v, depth, out)?;
        }
    }
    Ok(())
}

struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Decoder<'_> {
    fn read_u8(&mut self, vm: &mut Vm) -> Result<u8, LuaError> {
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err(vm.error("Missing bytes in input"));
        };
        self.pos += 1;
        Ok(b)
    }

    fn read_exact<const N: usize>(&mut self, vm: &mut Vm) -> Result<[u8; N], LuaError> {
        if self.pos + N > self.bytes.len() {
            return Err(vm.error("Missing bytes in input"));
        }
        let mut arr = [0u8; N];
        arr.copy_from_slice(&self.bytes[self.pos..self.pos + N]);
        self.pos += N;
        Ok(arr)
    }

    fn read_slice(&mut self, vm: &mut Vm, len: usize) -> Result<&[u8], LuaError> {
        if self.pos + len > self.bytes.len() {
            return Err(vm.error("Missing bytes in input"));
        }
        let s = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(s)
    }

    fn decode_value(&mut self, vm: &mut Vm, depth: usize) -> Result<Value, LuaError> {
        if depth > 64 {
            return Err(vm.error("MessagePack nesting too deep"));
        }
        vm.charge_fuel(1)?;
        let tag = self.read_u8(vm)?;
        match tag {
            0x00..=0x7f => Ok(Value::Number(f64::from(tag))),
            0xe0..=0xff => Ok(Value::Number(f64::from(tag as i8))),
            0x80..=0x8f => self.decode_map(vm, usize::from(tag & 0x0f), depth + 1),
            0x90..=0x9f => self.decode_array(vm, usize::from(tag & 0x0f), depth + 1),
            0xa0..=0xbf => {
                let s = self.read_slice(vm, usize::from(tag & 0x1f))?.to_vec();
                vm.new_string(&s)
            }
            0xc0 => Ok(Value::Nil),
            0xc2 => Ok(Value::Boolean(false)),
            0xc3 => Ok(Value::Boolean(true)),
            0xc4 | 0xd9 => {
                let len = usize::from(self.read_u8(vm)?);
                let s = self.read_slice(vm, len)?.to_vec();
                vm.new_string(&s)
            }
            0xc5 | 0xda => {
                let len = usize::from(u16::from_be_bytes(self.read_exact::<2>(vm)?));
                let s = self.read_slice(vm, len)?.to_vec();
                vm.new_string(&s)
            }
            0xc6 | 0xdb => {
                let len = u32::from_be_bytes(self.read_exact::<4>(vm)?) as usize;
                let s = self.read_slice(vm, len)?.to_vec();
                vm.new_string(&s)
            }
            0xca => Ok(Value::Number(f64::from(f32::from_be_bytes(
                self.read_exact::<4>(vm)?,
            )))),
            0xcb => Ok(Value::Number(f64::from_be_bytes(self.read_exact::<8>(vm)?))),
            0xcc => Ok(Value::Number(f64::from(self.read_u8(vm)?))),
            0xcd => Ok(Value::Number(f64::from(u16::from_be_bytes(
                self.read_exact::<2>(vm)?,
            )))),
            0xce => Ok(Value::Number(f64::from(u32::from_be_bytes(
                self.read_exact::<4>(vm)?,
            )))),
            0xcf => Ok(Value::Number(
                u64::from_be_bytes(self.read_exact::<8>(vm)?) as f64
            )),
            0xd0 => Ok(Value::Number(f64::from(self.read_u8(vm)? as i8))),
            0xd1 => Ok(Value::Number(f64::from(i16::from_be_bytes(
                self.read_exact::<2>(vm)?,
            )))),
            0xd2 => Ok(Value::Number(f64::from(i32::from_be_bytes(
                self.read_exact::<4>(vm)?,
            )))),
            0xd3 => Ok(Value::Number(
                i64::from_be_bytes(self.read_exact::<8>(vm)?) as f64
            )),
            0xdc => {
                let len = usize::from(u16::from_be_bytes(self.read_exact::<2>(vm)?));
                self.decode_array(vm, len, depth + 1)
            }
            0xdd => {
                let len = u32::from_be_bytes(self.read_exact::<4>(vm)?) as usize;
                self.decode_array(vm, len, depth + 1)
            }
            0xde => {
                let len = usize::from(u16::from_be_bytes(self.read_exact::<2>(vm)?));
                self.decode_map(vm, len, depth + 1)
            }
            0xdf => {
                let len = u32::from_be_bytes(self.read_exact::<4>(vm)?) as usize;
                self.decode_map(vm, len, depth + 1)
            }
            _ => Err(vm.error(format!("Bad data format in input (0x{tag:02x})"))),
        }
    }

    fn decode_array(&mut self, vm: &mut Vm, len: usize, depth: usize) -> Result<Value, LuaError> {
        let table = vm.new_table()?;
        for i in 1..=len {
            let val = self.decode_value(vm, depth)?;
            if !matches!(val, Value::Nil) {
                vm.raw_set(table, Value::Number(i as f64), val)?;
            }
        }
        Ok(Value::Table(table))
    }

    fn decode_map(&mut self, vm: &mut Vm, len: usize, depth: usize) -> Result<Value, LuaError> {
        let table = vm.new_table()?;
        for _ in 0..len {
            let k = self.decode_value(vm, depth)?;
            let v = self.decode_value(vm, depth)?;
            if !matches!(k, Value::Nil) && !matches!(v, Value::Nil) {
                vm.raw_set(table, k, v)?;
            }
        }
        Ok(Value::Table(table))
    }
}
