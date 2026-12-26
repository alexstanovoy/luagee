//! Lua 5.3's `utf8` library.

use luagee_core::utf8::{is_cont, posrelat, utf8_decode};

use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::fuel::VALUES;
use super::super::value::{NIL, Value};
use super::super::{Vm, num};
use super::base::MAX_RESULTS;

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("char", char),
    ("codepoint", codepoint),
    ("len", len),
    ("offset", offset),
    ("codes", codes),
];

const MAX_UNICODE: u32 = 0x10_ffff;

/// The UTF-8 form of a code point, and how long it is; surrogates have one too, which `char` would refuse.
fn encode(c: u32) -> ([u8; 4], usize) {
    let low = |shift: u32| 0x80 | (c >> shift & 0x3f) as u8;
    match c {
        0..0x80 => ([c as u8, 0, 0, 0], 1),
        0x80..0x800 => ([0xc0 | (c >> 6) as u8, low(0), 0, 0], 2),
        0x800..0x1_0000 => ([0xe0 | (c >> 12) as u8, low(6), low(0), 0], 3),
        _ => ([0xf0 | (c >> 18) as u8, low(12), low(6), low(0)], 4),
    }
}

fn char(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.spend(a.n / VALUES);
    let text = vm.built(|vm, out| {
        for i in 0..a.n {
            let n = vm.check_num(a, i)?;
            if !(0.0..=f64::from(MAX_UNICODE)).contains(&n) {
                return Err(vm.arg_error(i, "value out of range"));
            }
            let (bytes, length) = encode(num::truncate(n) as u32);
            vm.add(out, &bytes[..length])?;
        }
        Ok(())
    })?;
    vm.ret(a, &[text])
}

fn invalid(vm: &mut Vm) -> Thrown {
    vm.error("invalid UTF-8 code")
}

fn codes(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let step = super::function("", "codes_aux").unwrap_or(NIL);
    vm.ret(a, &[step, s, NIL])
}

pub fn codes_step(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let at = vm.opt_int(a, 1, 0)?;
    let mut scratch = [0; 8];
    let s = vm.bytes(s, &mut scratch);
    let mut i = num::amount(at);
    // `at` is the one-based start of the last character: skip the rest of it.
    while i > 0 && s.get(i).copied().is_some_and(is_cont) {
        i += 1;
    }
    let Some(rest) = s.get(i..).filter(|rest| !rest.is_empty()) else {
        return Ok(0);
    };
    match utf8_decode(rest) {
        Some((c, width)) if !rest.get(width).copied().is_some_and(is_cont) => {
            vm.ret(a, &[Value::int(i as i64 + 1), Value::int(i64::from(c))])
        }
        _ => Err(invalid(vm)),
    }
}

/// The character at a byte offset of a string, and how many bytes it has.
fn decode(vm: &Vm, s: Value, at: usize) -> Option<(u32, usize)> {
    utf8_decode(vm.bytes(s, &mut [0; 8]).get(at..)?)
}

fn codepoint(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let size = vm.str_len(s);
    let first = posrelat(vm.opt_int(a, 1, 1)?, size);
    let last = posrelat(vm.opt_int(a, 2, first)?, size);
    if first < 1 {
        return Err(vm.arg_error(1, "out of range"));
    }
    if last > size as i64 {
        return Err(vm.arg_error(2, "out of range"));
    }
    if first > last {
        return Ok(0);
    }
    let mut out = Vec::new();
    let mut i = first as usize - 1;
    while (i as i64) < last {
        let Some((c, width)) = decode(vm, s, i) else {
            return Err(invalid(vm));
        };
        let c = Value::int(i64::from(c));
        i += width;
        if out.is_empty() && i as i64 >= last {
            return vm.ret(a, &[c]);
        }
        if out.len() >= MAX_RESULTS {
            return Err(vm.error("string slice too long"));
        }
        out.push(c);
    }
    vm.spend(out.len());
    vm.ret_many(a, &out)
}

fn len(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let size = vm.str_len(s);
    let first = posrelat(vm.opt_int(a, 1, 1)?, size);
    let last = posrelat(vm.opt_int(a, 2, -1)?, size);
    if first < 1 || first > size as i64 + 1 {
        return Err(vm.arg_error(1, "initial position out of string"));
    }
    if last > size as i64 {
        return Err(vm.arg_error(2, "final position out of string"));
    }
    let mut i = first as usize - 1;
    let mut count = 0;
    while (i as i64) < last {
        vm.spend(1_u64);
        let Some((_, width)) = decode(vm, s, i) else {
            return vm.ret(a, &[NIL, Value::int(i as i64 + 1)]);
        };
        i += width;
        count += 1;
    }
    vm.ret(a, &[Value::int(count)])
}

fn offset(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let size = vm.str_len(s);
    let mut n = vm.check_int(a, 1)?;
    let start = if n >= 0 { 1 } else { size as i64 + 1 };
    let start = posrelat(vm.opt_int(a, 2, start)?, size);
    if start < 1 || start > size as i64 + 1 {
        return Err(vm.arg_error(2, "position out of range"));
    }
    let mut scratch = [0; 8];
    let text = vm.bytes(s, &mut scratch);
    let mut i = start as usize - 1;
    let cont = |i: usize| text.get(i).copied().is_some_and(is_cont);
    if n == 0 {
        while i > 0 && cont(i) {
            i -= 1;
        }
        return vm.ret(a, &[Value::int(i as i64 + 1)]);
    }
    if cont(i) {
        return Err(vm.error("initial position is a continuation byte"));
    }
    if n > 0 {
        n -= 1;
    }
    while n < 0 && i > 0 {
        i -= 1;
        while i > 0 && cont(i) {
            i -= 1;
        }
        n += 1;
    }
    while n > 0 && i < text.len() {
        i += 1;
        while cont(i) {
            i += 1;
        }
        n -= 1;
    }
    vm.spend(i.abs_diff(start as usize));
    let found = if n == 0 {
        Value::int(i as i64 + 1)
    } else {
        NIL
    };
    vm.ret(a, &[found])
}
