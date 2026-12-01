//! Compact pure-Rust Redis/Valkey `struct` Lua library (`struct.pack`, `struct.unpack`, `struct.size`).

use std::sync::Arc;

use luagee::{Error, Lua, LuaError, TableId, Value, Vm};

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

/// Builds the `struct` table (not yet wrapped in readonly protection).
pub fn build_table(lua: &mut Lua) -> Result<TableId, Error> {
    let table = lua.vm().new_table().map_err(map_setup_err)?;
    lua.pin(Value::Table(table))?;

    let pack = lua.function(
        "struct.pack",
        Arc::new(|vm, args| {
            let fmt_id = vm.check_string(args, 0)?;
            let fmt = vm.bytes(Value::String(fmt_id)).unwrap_or_default().to_vec();
            let mut endian = Endian::Little;
            let mut max_align = 1usize;
            let mut out = Vec::new();
            let mut idx = 0usize;
            let mut arg_i = 1usize;

            while idx < fmt.len() {
                vm.charge_fuel(1)?;
                let op = fmt[idx];
                idx += 1;
                match op {
                    b' ' => continue,
                    b'<' => endian = Endian::Little,
                    b'>' => endian = Endian::Big,
                    b'!' => {
                        let n = read_opt_num(&fmt, &mut idx, 8);
                        if !n.is_power_of_two() {
                            return Err(vm.error("alignment is not a power of 2"));
                        }
                        max_align = n;
                    }
                    b'x' => out.push(0),
                    b'b' | b'B' | b'h' | b'H' | b'l' | b'L' | b'i' | b'I' | b'T' => {
                        let size = int_size(vm, op, &fmt, &mut idx)?;
                        align_out(&mut out, size.min(max_align));
                        let n = vm.check_number(args, arg_i)?;
                        arg_i += 1;
                        let signed = matches!(op, b'b' | b'h' | b'l' | b'i');
                        pack_int(&mut out, n, size, signed, endian);
                    }
                    b'f' => {
                        align_out(&mut out, 4usize.min(max_align));
                        let n = vm.check_number(args, arg_i)? as f32;
                        arg_i += 1;
                        let bytes = match endian {
                            Endian::Little => n.to_le_bytes(),
                            Endian::Big => n.to_be_bytes(),
                        };
                        out.extend_from_slice(&bytes);
                    }
                    b'd' => {
                        align_out(&mut out, 8usize.min(max_align));
                        let n = vm.check_number(args, arg_i)?;
                        arg_i += 1;
                        let bytes = match endian {
                            Endian::Little => n.to_le_bytes(),
                            Endian::Big => n.to_be_bytes(),
                        };
                        out.extend_from_slice(&bytes);
                    }
                    b'c' => {
                        let len = read_opt_num(&fmt, &mut idx, 0);
                        let s_id = vm.check_string(args, arg_i)?;
                        arg_i += 1;
                        let s = vm.bytes(Value::String(s_id)).unwrap_or_default();
                        if len == 0 {
                            out.extend_from_slice(s);
                        } else if s.len() < len {
                            return Err(vm.error("string too short"));
                        } else {
                            out.extend_from_slice(&s[..len]);
                        }
                    }
                    b's' => {
                        let s_id = vm.check_string(args, arg_i)?;
                        arg_i += 1;
                        let s = vm.bytes(Value::String(s_id)).unwrap_or_default();
                        out.extend_from_slice(s);
                        out.push(0);
                    }
                    _ => return Err(vm.error(format!("invalid format option '{}'", op as char))),
                }
            }
            let s = vm.new_string(&out)?;
            vm.results(&[s])
        }),
    )?;

    let unpack = lua.function(
        "struct.unpack",
        Arc::new(|vm, args| {
            let fmt_id = vm.check_string(args, 0)?;
            let fmt = vm.bytes(Value::String(fmt_id)).unwrap_or_default().to_vec();
            let data_id = vm.check_string(args, 1)?;
            let data = vm
                .bytes(Value::String(data_id))
                .unwrap_or_default()
                .to_vec();
            let start = vm.opt_integer(args, 2, 1)?;
            if start < 1 || (start as usize) > data.len() + 1 {
                return Err(vm.error("initial position out of string"));
            }
            let mut pos = (start - 1) as usize;
            let mut endian = Endian::Little;
            let mut max_align = 1usize;
            let mut idx = 0usize;
            let mut out = Vec::new();

            while idx < fmt.len() {
                vm.charge_fuel(1)?;
                let op = fmt[idx];
                idx += 1;
                match op {
                    b' ' => continue,
                    b'<' => endian = Endian::Little,
                    b'>' => endian = Endian::Big,
                    b'!' => {
                        let n = read_opt_num(&fmt, &mut idx, 8);
                        if !n.is_power_of_two() {
                            return Err(vm.error("alignment is not a power of 2"));
                        }
                        max_align = n;
                    }
                    b'x' => {
                        if pos >= data.len() {
                            return Err(vm.error("data string too short"));
                        }
                        pos += 1;
                    }
                    b'b' | b'B' | b'h' | b'H' | b'l' | b'L' | b'i' | b'I' | b'T' => {
                        let size = int_size(vm, op, &fmt, &mut idx)?;
                        pos = align_pos(pos, size.min(max_align));
                        if pos + size > data.len() {
                            return Err(vm.error("data string too short"));
                        }
                        let signed = matches!(op, b'b' | b'h' | b'l' | b'i');
                        let val = unpack_int(&data[pos..pos + size], signed, endian);
                        pos += size;
                        out.push(Value::Number(val));
                    }
                    b'f' => {
                        pos = align_pos(pos, 4usize.min(max_align));
                        if pos + 4 > data.len() {
                            return Err(vm.error("data string too short"));
                        }
                        let arr = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
                        pos += 4;
                        let n = match endian {
                            Endian::Little => f32::from_le_bytes(arr),
                            Endian::Big => f32::from_be_bytes(arr),
                        };
                        out.push(Value::Number(f64::from(n)));
                    }
                    b'd' => {
                        pos = align_pos(pos, 8usize.min(max_align));
                        if pos + 8 > data.len() {
                            return Err(vm.error("data string too short"));
                        }
                        let mut arr = [0u8; 8];
                        arr.copy_from_slice(&data[pos..pos + 8]);
                        pos += 8;
                        let n = match endian {
                            Endian::Little => f64::from_le_bytes(arr),
                            Endian::Big => f64::from_be_bytes(arr),
                        };
                        out.push(Value::Number(n));
                    }
                    b'c' => {
                        let len = if read_has_digit(&fmt, idx) {
                            read_opt_num(&fmt, &mut idx, 0)
                        } else {
                            0
                        };
                        let len = if len == 0 {
                            match out.pop() {
                                Some(Value::Number(n)) if n >= 0.0 => {
                                    luagee::number::truncate(n) as usize
                                }
                                _ => return Err(vm.error("format 'c0' needs a previous size")),
                            }
                        } else {
                            len
                        };
                        if pos + len > data.len() {
                            return Err(vm.error("data string too short"));
                        }
                        let s = vm.new_string(&data[pos..pos + len])?;
                        pos += len;
                        out.push(s);
                    }
                    b's' => {
                        let Some(nul) = data[pos..].iter().position(|&b| b == 0) else {
                            return Err(vm.error("unfinished string in data"));
                        };
                        let s = vm.new_string(&data[pos..pos + nul])?;
                        pos += nul + 1;
                        out.push(s);
                    }
                    _ => return Err(vm.error(format!("invalid format option '{}'", op as char))),
                }
            }
            out.push(Value::Number((pos + 1) as f64));
            vm.results(&out)
        }),
    )?;

    let size_fn = lua.function(
        "struct.size",
        Arc::new(|vm, args| {
            let fmt_id = vm.check_string(args, 0)?;
            let fmt = vm.bytes(Value::String(fmt_id)).unwrap_or_default().to_vec();
            let mut max_align = 1usize;
            let mut total = 0usize;
            let mut idx = 0usize;

            while idx < fmt.len() {
                vm.charge_fuel(1)?;
                let op = fmt[idx];
                idx += 1;
                match op {
                    b' ' | b'<' | b'>' => continue,
                    b'!' => {
                        let n = read_opt_num(&fmt, &mut idx, 8);
                        if !n.is_power_of_two() {
                            return Err(vm.error("alignment is not a power of 2"));
                        }
                        max_align = n;
                    }
                    b'x' => total += 1,
                    b'b' | b'B' | b'h' | b'H' | b'l' | b'L' | b'i' | b'I' | b'T' => {
                        let sz = int_size(vm, op, &fmt, &mut idx)?;
                        total = align_pos(total, sz.min(max_align)) + sz;
                    }
                    b'f' => total = align_pos(total, 4usize.min(max_align)) + 4,
                    b'd' => total = align_pos(total, 8usize.min(max_align)) + 8,
                    b'c' => {
                        let len = read_opt_num(&fmt, &mut idx, 0);
                        if len == 0 {
                            return Err(vm.error("option 'c0' has no fixed size"));
                        }
                        total += len;
                    }
                    b's' => return Err(vm.error("option 's' has no fixed size")),
                    _ => return Err(vm.error(format!("invalid format option '{}'", op as char))),
                }
            }
            vm.results(&[Value::Number(total as f64)])
        }),
    )?;

    for &(name, val) in &[
        (&b"pack"[..], pack),
        (&b"unpack"[..], unpack),
        (&b"size"[..], size_fn),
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
            message: "struct setup failed".to_owned(),
            traceback: Vec::new(),
        },
    }
}

fn read_has_digit(fmt: &[u8], idx: usize) -> bool {
    fmt.get(idx).is_some_and(u8::is_ascii_digit)
}

fn read_opt_num(fmt: &[u8], idx: &mut usize, default: usize) -> usize {
    if !read_has_digit(fmt, *idx) {
        return default;
    }
    let mut val = 0usize;
    while let Some(&b) = fmt.get(*idx) {
        if !b.is_ascii_digit() {
            break;
        }
        val = val.saturating_mul(10).saturating_add(usize::from(b - b'0'));
        *idx += 1;
    }
    val
}

fn int_size(vm: &mut Vm, op: u8, fmt: &[u8], idx: &mut usize) -> Result<usize, LuaError> {
    match op {
        b'b' | b'B' => Ok(1),
        b'h' | b'H' => Ok(2),
        b'l' | b'L' | b'T' => Ok(8),
        b'i' | b'I' => {
            let sz = read_opt_num(fmt, idx, 4);
            if !(1..=8).contains(&sz) {
                return Err(vm.error(format!("integral size {sz} is out of limits [1,8]")));
            }
            Ok(sz)
        }
        _ => unreachable!(),
    }
}

fn align_pos(pos: usize, align: usize) -> usize {
    if align <= 1 {
        return pos;
    }
    let rem = pos % align;
    if rem == 0 { pos } else { pos + (align - rem) }
}

fn align_out(out: &mut Vec<u8>, align: usize) {
    let target = align_pos(out.len(), align);
    out.resize(target, 0);
}

fn pack_int(out: &mut Vec<u8>, n: f64, size: usize, signed: bool, endian: Endian) {
    let bits: u64 = if signed {
        luagee::number::to_int64(n) as u64
    } else {
        luagee::number::to_uint64(n)
    };
    let bytes = match endian {
        Endian::Little => {
            let le = bits.to_le_bytes();
            le[..size].to_vec()
        }
        Endian::Big => {
            let be = bits.to_be_bytes();
            be[8 - size..].to_vec()
        }
    };
    out.extend_from_slice(&bytes);
}

fn unpack_int(slice: &[u8], signed: bool, endian: Endian) -> f64 {
    let size = slice.len();
    let mut raw = 0u64;
    match endian {
        Endian::Little => {
            for (i, &b) in slice.iter().enumerate() {
                raw |= u64::from(b) << (i * 8);
            }
        }
        Endian::Big => {
            for &b in slice {
                raw = (raw << 8) | u64::from(b);
            }
        }
    }
    if signed {
        let shift = (8 - size) * 8;
        let signed_val = ((raw << shift) as i64) >> shift;
        signed_val as f64
    } else {
        raw as f64
    }
}
