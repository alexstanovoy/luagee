//! Shared LuaJIT 2.1 `string.buffer` wire codec (`lj_serialize.c`), bounds checks, and error messages.

use crate::number::{self, det::CANON_NAN};

/// How deep tables may nest (LuaJIT's `LJ_SERIALIZE_DEPTH`).
pub const DEPTH: u32 = 100;

/// The largest size a buffer's methods take (LuaJIT's `LJ_MAX_BUF`).
pub const MAX_SIZE: i32 = 0x7fff_ff00;

/// Minimum backing capacity when growing an owned buffer (LuaJIT's `LJ_MIN_SBUF`).
pub const MIN_BUFFER_CAP: usize = 32;

/// Upper bound on the initial size hint accepted by `buffer.new(size)`.
pub const MAX_INITIAL_HINT: usize = 1 << 12;

pub const TAG_NIL: u32 = 0x00;
pub const TAG_FALSE: u32 = 0x01;
pub const TAG_TRUE: u32 = 0x02;
pub const TAG_INT: u32 = 0x06;
pub const TAG_NUM: u32 = 0x07;
pub const TAG_TABLE: u32 = 0x08;
pub const TAG_DICT_META: u32 = 0x0e;
pub const TAG_DICT_STR: u32 = 0x0f;
/// A string's tag is this and its length.
pub const TAG_STR: u32 = 0x20;

pub const ERR_NUMBER_OUT_OF_RANGE: &str = "number out of range";
pub const ERR_BAD_OPTIONS: &str = "bad options table";
pub const ERR_LEFT_OVER_DATA: &str = "left-over data in buffer";
pub const ERR_PUT_SELF: &str = "cannot put buffer into itself";
pub const ERR_TOO_MANY_RESULTS: &str = "too many results";
pub const ERR_TOO_DEEP: &str = "too deep to serialize";
pub const ERR_UNEXPECTED_END: &str = "unexpected end of buffer";
pub const ERR_DUPLICATE_KEY: &str = "duplicate table key";
pub const ERR_NIL_KEY: &str = "table index is nil";
pub const ERR_NAN_KEY: &str = "table index is NaN";

/// Validates a LuaJIT `string.buffer` integer size argument (`0..=MAX_SIZE`).
#[inline]
pub fn check_size(n: f64) -> Result<usize, &'static str> {
    let v = number::to_int32_indefinite(n);
    if (0..=MAX_SIZE).contains(&v) {
        Ok(v as usize)
    } else {
        Err(ERR_NUMBER_OUT_OF_RANGE)
    }
}

/// An integer's bytes, and how many of them count.
#[inline]
#[must_use]
pub fn encode_u124(n: u32) -> ([u8; 5], usize) {
    if n < 0xe0 {
        ([n as u8, 0, 0, 0, 0], 1)
    } else if n < 0x1fe0 {
        let rest = n - 0xe0;
        ([0xe0 | ((rest >> 8) as u8), rest as u8, 0, 0, 0], 2)
    } else {
        let [a, b, c, d] = n.to_le_bytes();
        ([0xff, a, b, c, d], 5)
    }
}

/// The integer at a position, which moves behind it, or `None` where the input ends too early.
#[inline]
pub fn decode_u124(input: &[u8], pos: &mut usize) -> Option<u32> {
    let &first = input.get(*pos)?;
    *pos += 1;
    let n = u32::from(first);
    if n < 0xe0 {
        Some(n)
    } else if n != 0xff {
        let &second = input.get(*pos)?;
        *pos += 1;
        Some(((n & 0x1f) << 8) + u32::from(second) + 0xe0)
    } else {
        let bytes = input.get(*pos..*pos + 4)?;
        *pos += 4;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

/// Encodes a Lua number with canonical NaN into `[TAG_NUM, le_f64_bytes...]`.
#[inline]
#[must_use]
pub fn encode_number(n: f64) -> [u8; 9] {
    let bits = if n.is_nan() {
        CANON_NAN.to_bits()
    } else {
        n.to_bits()
    };
    let b = bits.to_le_bytes();
    [
        TAG_NUM as u8,
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
    ]
}

/// Encodes a string header `TAG_STR + len`, returning `None` on `u32` overflow.
#[inline]
#[must_use]
pub fn encode_string_header(len: usize) -> Option<([u8; 5], usize)> {
    let len = u32::try_from(len).ok()?;
    let tag = TAG_STR.checked_add(len)?;
    Some(encode_u124(tag))
}

/// Encodes a dictionary reference (`TAG_DICT_STR` or `TAG_DICT_META`) plus its 0-based index.
#[inline]
#[must_use]
pub fn encode_dict_ref(tag: u32, idx: u32) -> ([u8; 6], usize) {
    let (bytes, count) = encode_u124(idx);
    let mut out = [0u8; 6];
    out[0] = tag as u8;
    out[1..1 + count].copy_from_slice(&bytes[..count]);
    (out, 1 + count)
}

/// Encodes a table header tag and optional 1-based array count / hash count into a stack buffer.
#[inline]
#[must_use]
pub fn encode_table_header(array_end: usize, live_hash: usize) -> Option<([u8; 11], usize)> {
    let has_array = array_end > 0;
    let has_hash = live_hash > 0;
    let tag = TAG_TABLE + u32::from(has_hash) + if has_array { 4 } else { 0 };
    let mut out = [0u8; 11];
    out[0] = tag as u8;
    let mut len = 1;
    if has_array {
        let narray = u32::try_from(array_end.checked_add(1)?).ok()?;
        let (b, n) = encode_u124(narray);
        out[len..len + n].copy_from_slice(&b[..n]);
        len += n;
    }
    if has_hash {
        let nhash = u32::try_from(live_hash).ok()?;
        let (b, n) = encode_u124(nhash);
        out[len..len + n].copy_from_slice(&b[..n]);
        len += n;
    }
    Some((out, len))
}

/// Wire decode error with LuaJIT-compatible formatting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    UnexpectedEnd,
    TooDeep,
    BadTag(u32),
    BadDictIndex(i64),
}

impl WireError {
    #[cold]
    #[inline(never)]
    #[must_use]
    pub fn message(self) -> String {
        match self {
            WireError::UnexpectedEnd => ERR_UNEXPECTED_END.to_owned(),
            WireError::TooDeep => ERR_TOO_DEEP.to_owned(),
            WireError::BadTag(tag) => format!("cannot deserialize tag 0x{tag:02x}"),
            WireError::BadDictIndex(idx) => format!("cannot deserialize dictionary index {idx}"),
        }
    }
}

/// Validated table header decoded from the wire stream (bounds-checked against remaining bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableHeader {
    /// Starting array index (`0` or `1`).
    pub first: usize,
    /// Raw array upper bound (exclusive, loop `first..items`).
    pub items: usize,
    /// Number of hash key/value pairs following the array items.
    pub keys: usize,
    /// Array capacity hint to preallocate.
    pub alloc_array: usize,
    /// Hash capacity hint to preallocate.
    pub alloc_hash: usize,
}

/// One decoded wire item before VM-specific allocation.
#[derive(Clone, Copy, Debug)]
pub enum WireToken<'a> {
    Nil,
    False,
    True,
    Number(f64),
    String(&'a [u8]),
    DictStr(i64),
    DictMeta(i64),
    Table(TableHeader),
}

/// Decodes the next wire token from `input` at `*pos`, enforcing `depth` and remaining-byte bounds.
#[inline]
pub fn decode_token<'a>(
    input: &'a [u8],
    pos: &mut usize,
    depth: u32,
) -> Result<WireToken<'a>, WireError> {
    let tp = decode_u124(input, pos).ok_or(WireError::UnexpectedEnd)?;
    if tp >= TAG_STR {
        let len = (tp - TAG_STR) as usize;
        let slice = input
            .get(*pos..(*pos).saturating_add(len))
            .ok_or(WireError::UnexpectedEnd)?;
        *pos += len;
        return Ok(WireToken::String(slice));
    }
    match tp {
        TAG_NIL => Ok(WireToken::Nil),
        TAG_FALSE => Ok(WireToken::False),
        TAG_TRUE => Ok(WireToken::True),
        TAG_INT => {
            let slice = input
                .get(*pos..(*pos).saturating_add(4))
                .ok_or(WireError::UnexpectedEnd)?;
            *pos += 4;
            let n = i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
            Ok(WireToken::Number(f64::from(n)))
        }
        TAG_NUM => {
            let slice = input
                .get(*pos..(*pos).saturating_add(8))
                .ok_or(WireError::UnexpectedEnd)?;
            *pos += 8;
            let bits = u64::from_le_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ]);
            let n = f64::from_bits(bits);
            Ok(WireToken::Number(if n.is_nan() { CANON_NAN } else { n }))
        }
        TAG_DICT_STR => {
            let idx = decode_u124(input, pos).ok_or(WireError::UnexpectedEnd)?;
            Ok(WireToken::DictStr(i64::from(idx) + 1))
        }
        TAG_DICT_META => {
            if depth == 0 {
                return Err(WireError::TooDeep);
            }
            let idx = decode_u124(input, pos).ok_or(WireError::UnexpectedEnd)?;
            Ok(WireToken::DictMeta(i64::from(idx) + 1))
        }
        TAG_TABLE..TAG_DICT_META => {
            if depth == 0 {
                return Err(WireError::TooDeep);
            }
            decode_table_header(tp, input, pos).map(WireToken::Table)
        }
        other => Err(WireError::BadTag(other)),
    }
}

/// Decodes the table tag + header that must immediately follow a `TAG_DICT_META` index.
#[inline]
pub fn decode_table_after_meta(input: &[u8], pos: &mut usize) -> Result<TableHeader, WireError> {
    let next_tp = decode_u124(input, pos).ok_or(WireError::UnexpectedEnd)?;
    if !(TAG_TABLE..TAG_DICT_META).contains(&next_tp) {
        return Err(WireError::BadTag(next_tp));
    }
    decode_table_header(next_tp, input, pos)
}

#[inline]
fn decode_table_header(tp: u32, input: &[u8], pos: &mut usize) -> Result<TableHeader, WireError> {
    let items = if tp >= TAG_TABLE + 2 {
        decode_u124(input, pos).ok_or(WireError::UnexpectedEnd)? as usize
    } else {
        0
    };
    let keys = if (tp & 1) != 0 {
        decode_u124(input, pos).ok_or(WireError::UnexpectedEnd)? as usize
    } else {
        0
    };
    let first = usize::from(tp >= TAG_TABLE + 4);
    let array_items = items.saturating_sub(first);
    // Bound allocation against remaining bytes BEFORE allocating (each value >= 1 byte, each pair >= 2 bytes).
    let remaining = input.len() - *pos;
    let min_bytes = (array_items as u64).saturating_add((keys as u64).saturating_mul(2));
    if min_bytes > remaining as u64 {
        return Err(WireError::UnexpectedEnd);
    }
    Ok(TableHeader {
        first,
        items,
        keys,
        alloc_array: items.saturating_sub(1),
        alloc_hash: keys.saturating_add(usize::from(items > 0 && first == 0)),
    })
}

#[must_use]
pub fn format_cannot_serialize(type_name: &str) -> String {
    format!("cannot serialize '{type_name}'")
}

#[must_use]
pub fn format_bad_concat(type_name: &str) -> String {
    format!("attempt to concatenate a {type_name} value")
}

#[must_use]
pub fn format_bad_put_value(type_name: &str) -> String {
    format!("string/number/__tostring expected, got {type_name}")
}
