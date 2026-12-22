//! Conflict-free standard Lua 5.3 `utf8` library (`char`, `charpattern`, `codes`, `codepoint`, `len`, `offset`),
//! pure Rust, `#![forbid(unsafe_code)]`, deterministic, and bounded by `Limits` (fuel, memory, `string_length`,
//! `MAX_RESULTS`).
//!
//! Follows PUC-Rio Lua 5.3 `lutf8lib.c` semantics: valid codepoints span `0..=0x10FFFF` (rejecting overlong
//! encodings, truncated sequences, stray continuation bytes, and values `> 0x10FFFF`; UTF-16 surrogate codepoints
//! `0xD800..=0xDFFF` are accepted for round-trip compatibility with Lua 5.3's `utf8` library).

use super::base::MAX_RESULTS;
use crate::number;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};
use crate::work;

/// Maximum Unicode codepoint accepted by Lua 5.3 `utf8` (`MAXUNICODE`).
const MAX_UNICODE: u32 = 0x10_FFFF;

/// Exact Lua pattern matching a single UTF-8 byte sequence (`UTF8PATT`).
pub const CHAR_PATTERN: &[u8] = b"[\x00-\x7F\xC2-\xF4][\x80-\xBF]*";

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let library = vm.library(
        "utf8",
        &[
            ("char", utf8_char),
            ("codepoint", codepoint),
            ("len", len),
            ("offset", offset),
        ],
    )?;
    let aux = vm.native("codes_aux", codes_aux, Vec::new())?;
    let codes_fn = vm.native("codes", codes, vec![aux])?;
    vm.set_field(library, "codes", codes_fn)?;
    let pattern = vm.new_string_slot(CHAR_PATTERN)?;
    vm.set_field(library, "charpattern", pattern)?;
    Ok(library)
}

#[inline]
pub fn is_cont(byte: u8) -> bool {
    (byte & 0xC0) == 0x80
}

/// Lua 5.3 `u_posrelat`: converts relative (negative) 1-based byte positions to 1-based positions (or `0` before start).
pub fn posrelat(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else if pos.unsigned_abs() > len as u64 {
        0
    } else {
        len as i64 + pos + 1
    }
}

/// Decodes one UTF-8 sequence starting at `bytes[0]`, returning `(codepoint, byte_width)`.
/// Matches PUC-Rio Lua 5.3 `utf8_decode`: rejects overlong sequences, truncated/invalid continuations,
/// stray continuation bytes, 5/6-byte sequences, and codepoints `> 0x10FFFF`.
pub fn utf8_decode(bytes: &[u8]) -> Option<(u32, usize)> {
    const LIMITS: [u32; 4] = [0xFF, 0x7F, 0x7FF, 0xFFFF];
    let b0 = *bytes.first()?;
    if b0 < 0x80 {
        return Some((u32::from(b0), 1));
    }
    let mut c = b0;
    let mut res = 0u32;
    let mut count = 0usize;
    while (c & 0x40) != 0 {
        count += 1;
        if count > 3 {
            return None;
        }
        let cc = *bytes.get(count)?;
        if !is_cont(cc) {
            return None;
        }
        res = (res << 6) | u32::from(cc & 0x3F);
        c <<= 1;
    }
    res |= u32::from(c & 0x7F) << (count * 5);
    if count == 0 || res > MAX_UNICODE || res <= LIMITS[count] {
        return None;
    }
    Some((res, count + 1))
}

fn utf8_char(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.charge_fuel(args.count as u64 / 4)?;
    vm.with_buf(|vm, out| {
        for i in 0..args.count {
            let n = vm.check_number(args, i)?;
            if !n.is_finite() || n < 0.0 || n > f64::from(MAX_UNICODE) {
                return Err(vm.arg_error(args, i, "value out of range"));
            }
            let cp = number::truncate(n) as u32;
            if cp < 0x80 {
                out.push(vm, cp as u8)?;
            } else if cp < 0x800 {
                out.extend(vm, &[0xC0 | (cp >> 6) as u8, 0x80 | (cp & 0x3F) as u8])?;
            } else if cp < 0x1_0000 {
                out.extend(
                    vm,
                    &[
                        0xE0 | (cp >> 12) as u8,
                        0x80 | ((cp >> 6) & 0x3F) as u8,
                        0x80 | (cp & 0x3F) as u8,
                    ],
                )?;
            } else {
                out.extend(
                    vm,
                    &[
                        0xF0 | (cp >> 18) as u8,
                        0x80 | ((cp >> 12) & 0x3F) as u8,
                        0x80 | ((cp >> 6) & 0x3F) as u8,
                        0x80 | (cp & 0x3F) as u8,
                    ],
                )?;
            }
        }
        vm.push_string(out.as_slice())
    })
}

fn codes(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_local(args, 0)?;
    let aux = vm.native_upvalue(args, 0);
    vm.results_slots(&[aux, SlotVal::String(s), SlotVal::Nil])
}

fn codes_aux(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let raw_n = vm.opt_integer(args, 1, 0)?;
    let len = s.len();
    let idx = if raw_n <= 0 {
        0usize
    } else {
        let prev = (raw_n - 1) as u64;
        if prev >= len as u64 {
            return Ok(0);
        }
        let mut i = prev as usize + 1;
        let mut skipped = 0usize;
        while i < len && is_cont(s[i]) {
            i += 1;
            skipped += 1;
            if skipped & 15 == 0 {
                vm.charge_fuel(1)?;
                work::visit(work::Work::Bytes, 16);
            }
        }
        i
    };
    if idx >= len {
        return Ok(0);
    }
    vm.charge_fuel(1)?;
    let Some((cp, width)) = utf8_decode(&s[idx..]) else {
        return Err(vm.error("invalid UTF-8 code"));
    };
    if s.get(idx + width).copied().is_some_and(is_cont) {
        return Err(vm.error("invalid UTF-8 code"));
    }
    vm.results_slots(&[
        SlotVal::Number((idx + 1) as f64),
        SlotVal::Number(f64::from(cp)),
    ])
}

fn codepoint(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let len = s.len();
    let posi = posrelat(vm.opt_integer(args, 1, 1)?, len);
    let pose = posrelat(vm.opt_integer(args, 2, posi)?, len);
    if posi < 1 {
        return Err(vm.arg_error(args, 1, "out of range"));
    }
    if pose > len as i64 {
        return Err(vm.arg_error(args, 2, "out of range"));
    }
    if posi > pose {
        return Ok(0);
    }
    let mut idx = (posi - 1) as usize;
    let end = pose as usize;
    let mut count = 0usize;
    while idx < end {
        vm.charge_fuel(1)?;
        let Some((cp, width)) = utf8_decode(&s[idx..]) else {
            return Err(vm.error("invalid UTF-8 code"));
        };
        if count >= MAX_RESULTS {
            return Err(vm.error("string slice too long"));
        }
        vm.push(SlotVal::Number(f64::from(cp)))?;
        count += 1;
        idx += width;
    }
    Ok(count)
}

fn len(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let byte_len = s.len();
    let posi = posrelat(vm.opt_integer(args, 1, 1)?, byte_len);
    let posj = posrelat(vm.opt_integer(args, 2, -1)?, byte_len);
    if posi < 1 || posi > byte_len as i64 + 1 {
        return Err(vm.arg_error(args, 1, "initial position out of string"));
    }
    if posj > byte_len as i64 {
        return Err(vm.arg_error(args, 2, "final position out of string"));
    }
    let mut idx = (posi - 1) as usize;
    let end = posj;
    let mut count = 0usize;
    let mut uncharged = 0usize;
    while (idx as i64) < end {
        let Some((_, width)) = utf8_decode(&s[idx..]) else {
            return vm.results_slots(&[SlotVal::Nil, SlotVal::Number((idx + 1) as f64)]);
        };
        idx += width;
        count += 1;
        uncharged += width;
        if uncharged >= 16 {
            let fuel = (uncharged / 16) as u64;
            vm.charge_fuel(fuel)?;
            work::visit(work::Work::Bytes, uncharged - (uncharged % 16));
            uncharged %= 16;
        }
    }
    vm.results_slots(&[SlotVal::Number(count as f64)])
}

fn offset(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let byte_len = s.len();
    let mut n = vm.check_integer(args, 1)?;
    let default_i = if n >= 0 { 1 } else { byte_len as i64 + 1 };
    let posi = posrelat(vm.opt_integer(args, 2, default_i)?, byte_len);
    if posi < 1 || posi > byte_len as i64 + 1 {
        return Err(vm.arg_error(args, 2, "position out of range"));
    }
    let mut idx = (posi - 1) as usize;
    let mut scanned = 0usize;
    if n == 0 {
        while idx > 0 && s.get(idx).copied().is_some_and(is_cont) {
            idx -= 1;
            scanned += 1;
            if scanned & 15 == 0 {
                vm.charge_fuel(1)?;
                work::visit(work::Work::Bytes, 16);
            }
        }
        return vm.results_slots(&[SlotVal::Number((idx + 1) as f64)]);
    }
    if idx < byte_len && is_cont(s[idx]) {
        return Err(vm.error("initial position is a continuation byte"));
    }
    if n < 0 {
        while n < 0 && idx > 0 {
            loop {
                idx -= 1;
                scanned += 1;
                if scanned & 15 == 0 {
                    vm.charge_fuel(1)?;
                    work::visit(work::Work::Bytes, 16);
                }
                if idx == 0 || !is_cont(s[idx]) {
                    break;
                }
            }
            n += 1;
        }
    } else {
        n -= 1;
        while n > 0 && idx < byte_len {
            loop {
                idx += 1;
                scanned += 1;
                if scanned & 15 == 0 {
                    vm.charge_fuel(1)?;
                    work::visit(work::Work::Bytes, 16);
                }
                if idx >= byte_len || !is_cont(s[idx]) {
                    break;
                }
            }
            n -= 1;
        }
    }
    if n == 0 {
        vm.results_slots(&[SlotVal::Number((idx + 1) as f64)])
    } else {
        vm.results_slots(&[SlotVal::Nil])
    }
}

#[cfg(test)]
mod tests;
