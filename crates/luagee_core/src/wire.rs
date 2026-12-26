//! The parts of LuaJIT 2.1's binary form of Lua values (`lj_serialize.c`): its tags, and its integers of one, two or five
//! bytes.

/// How deep tables may nest (LuaJIT's `LJ_SERIALIZE_DEPTH`).
pub const DEPTH: u32 = 100;

/// The largest size a buffer's methods take (LuaJIT's `LJ_MAX_BUF`).
pub const MAX_SIZE: i32 = 0x7fff_ff00;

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
