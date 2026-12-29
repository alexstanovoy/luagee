//! Lua values in eight bytes: a number is its own IEEE-754 bits, everything else a tag above every number's bits.
//!
//! Objects are indexes into the arenas of [`Vm`](super::Vm), so a value is plain data and every access is checked by
//! the arena it goes to. A NaN from arithmetic is the canonical quiet NaN of either sign, below the first tag.

#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "arm64ec",
    target_arch = "loongarch64",
    all(target_arch = "powerpc", not(target_abi = "spe")),
    target_arch = "powerpc64",
    target_arch = "riscv32",
    target_arch = "riscv64",
    target_arch = "s390x",
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "wasm32",
    target_arch = "wasm64",
)))]
compile_error!(
    "Value NaN-boxing requires a target whose floating-point operations cannot emit arbitrary or all-ones NaN payloads colliding with TAGGED (0xfff9..=0xffff)"
);

/// A Lua value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Value(pub u64);

const SHIFT: u32 = 48;
/// The first bit pattern that is not a number.
const TAGGED: u64 = 0xfff9 << SHIFT;
const SHORT: u64 = 0xfffa;
const STRING: u64 = 0xfffb;
const TABLE: u64 = 0xfffc;
const FUNCTION: u64 = 0xfffd;
const USERDATA: u64 = 0xfffe;
const THREAD: u64 = 0xffff;
/// Marks a string too long to be interned: equal contents may have different indexes.
const LONG: u64 = 1 << 32;
/// Marks the box of a captured variable, which no Lua code sees as a value.
const CELL: u64 = 1 << 47;

pub const NIL: Value = Value(TAGGED);
pub const FALSE: Value = Value(TAGGED | 1);
pub const TRUE: Value = Value(TAGGED | 2);

/// The longest string kept inside a value.
pub const SHORT_MAX: usize = 5;

impl Value {
    #[inline(always)]
    pub const fn num(n: f64) -> Value {
        let bits = n.to_bits();
        debug_assert!(
            bits < TAGGED,
            "non-canonical NaN bits collide with value tags"
        );
        Value(bits)
    }

    /// Wraps an arbitrary `f64`, canonicalizing any NaN so no payload can collide with a value tag.
    #[inline(always)]
    pub const fn canonical_num(n: f64) -> Value {
        Value(super::num::canonical(n).to_bits())
    }

    #[inline(always)]
    pub const fn int(n: i64) -> Value {
        Value((n as f64).to_bits())
    }

    #[inline(always)]
    pub const fn bool(b: bool) -> Value {
        Value(TAGGED | (1 + b as u64))
    }

    #[inline(always)]
    pub const fn table(index: u32) -> Value {
        Value(TABLE << SHIFT | index as u64)
    }

    #[inline(always)]
    pub const fn func(index: u32) -> Value {
        Value(FUNCTION << SHIFT | index as u64)
    }

    #[inline(always)]
    pub const fn user(index: u32) -> Value {
        Value(USERDATA << SHIFT | index as u64)
    }

    #[inline(always)]
    pub const fn thread(index: u32) -> Value {
        Value(THREAD << SHIFT | index as u64)
    }

    #[inline(always)]
    pub const fn cell(index: u32) -> Value {
        Value(THREAD << SHIFT | CELL | index as u64)
    }

    #[inline(always)]
    pub const fn heap_str(index: u32, long: bool) -> Value {
        Value(STRING << SHIFT | (long as u64) << 32 | index as u64)
    }

    /// A string of at most [`SHORT_MAX`] bytes. They are read in two parts, which may have some in common.
    #[inline(always)]
    pub const fn short(bytes: &[u8]) -> Value {
        debug_assert!(bytes.len() <= SHORT_MAX);
        let mut text = 0;
        if let Some(first) = bytes.first_chunk::<4>() {
            text = u32::from_le_bytes(*first) as u64;
        } else if let Some(first) = bytes.first_chunk::<2>() {
            text = u16::from_le_bytes(*first) as u64;
        }
        if let Some(last) = bytes.last() {
            text |= (*last as u64) << (8 * (bytes.len() - 1));
        }
        Value::packed(text, bytes.len())
    }

    #[inline(always)]
    const fn packed(text: u64, len: usize) -> Value {
        Value(SHORT << SHIFT | (len as u64) << 40 | text)
    }

    /// Short strings one after another, if that is one, too.
    #[inline]
    pub fn short_join(parts: &[Value]) -> Option<Value> {
        let (mut text, mut len) = (0, 0);
        for part in parts.iter().rev() {
            let own = part.0 >> 40 & 7;
            len += own as usize;
            if !part.is_short() || len > SHORT_MAX {
                return None;
            }
            text = text << (8 * own) | part.0 & ((1 << 40) - 1);
        }
        Some(Value::packed(text, len))
    }

    /// The bytes `start..end` of a short string.
    #[inline(always)]
    pub const fn short_slice(self, start: usize, end: usize) -> Value {
        debug_assert!(start <= end && end <= SHORT_MAX);
        let len = end - start;
        Value::packed(self.0 >> (8 * start) & ((1 << (8 * len)) - 1), len)
    }

    /// A short string with every byte changed; `map` leaves 0 as it is.
    #[inline(always)]
    pub fn short_map(self, map: impl Fn(&u8) -> u8) -> Value {
        let mut bytes = self.0.to_le_bytes();
        for byte in &mut bytes[..SHORT_MAX] {
            *byte = map(byte);
        }
        Value(u64::from_le_bytes(bytes))
    }

    #[inline(always)]
    pub const fn is_num(self) -> bool {
        self.0 < TAGGED
    }

    /// The number of a value known to be one (any other value gives a NaN).
    #[inline(always)]
    pub const fn f(self) -> f64 {
        f64::from_bits(self.0)
    }

    /// The integer of a value known to hold one of at most 2^51 in magnitude.
    #[inline(always)]
    pub fn i(self) -> i64 {
        super::num::int(self.f())
    }

    /// The integer of a value known to hold any that an `i64` can be.
    #[inline(always)]
    pub fn far(self) -> i64 {
        self.f() as i64
    }

    /// The integer a number is.
    #[inline(always)]
    pub fn as_int(self) -> Option<i64> {
        if self.is_num() {
            super::num::exact(self.f())
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn as_num(self) -> Option<f64> {
        self.is_num().then(|| self.f())
    }

    #[inline(always)]
    pub const fn truthy(self) -> bool {
        self.0.wrapping_sub(TAGGED) > 1
    }

    #[inline(always)]
    pub fn is_nil(self) -> bool {
        self == NIL
    }

    #[inline(always)]
    pub const fn is_bool(self) -> bool {
        self.0 == FALSE.0 || self.0 == TRUE.0
    }

    #[inline(always)]
    pub const fn is_str(self) -> bool {
        self.0 >> SHIFT == SHORT || self.0 >> SHIFT == STRING
    }

    #[inline(always)]
    pub const fn is_short(self) -> bool {
        self.0 >> SHIFT == SHORT
    }

    #[inline(always)]
    pub const fn is_heap_str(self) -> bool {
        self.0 >> SHIFT == STRING
    }

    /// Whether a string has at most [`INTERNED`](super::INTERNED) bytes.
    #[inline(always)]
    pub const fn len_at_most_inline(self) -> bool {
        !self.is_long()
    }

    /// Whether equality with this string must compare bytes.
    #[inline(always)]
    pub const fn is_long(self) -> bool {
        self.is_heap_str() && self.0 & LONG != 0
    }

    /// Whether neither is a number and both are of one kind. Strings of at most five bytes are a kind of their own.
    #[inline(always)]
    pub const fn is_like(self, other: Value) -> bool {
        (self.0 ^ other.0) >> SHIFT == 0 && !self.is_num()
    }

    /// Lua raw equality on runtime values (`NaN ~= NaN`, `+0.0 == -0.0`, interned strings/objects by identity)
    /// without charging long-string equality fuel.
    #[inline(always)]
    pub fn same_value(self, other: Value) -> bool {
        if self.is_num() && other.is_num() {
            self.f() == other.f()
        } else {
            self == other
        }
    }

    #[inline(always)]
    pub const fn is_table(self) -> bool {
        self.0 >> SHIFT == TABLE
    }

    #[inline(always)]
    pub const fn is_func(self) -> bool {
        self.0 >> SHIFT == FUNCTION
    }

    #[inline(always)]
    pub const fn is_user(self) -> bool {
        self.0 >> SHIFT == USERDATA
    }

    #[inline(always)]
    pub const fn is_thread(self) -> bool {
        self.0 >> SHIFT == THREAD && self.0 & CELL == 0
    }

    #[inline(always)]
    pub const fn is_cell(self) -> bool {
        self.0 >> SHIFT == THREAD && self.0 & CELL != 0
    }

    /// Whether the collector has something to follow here.
    #[inline(always)]
    pub const fn is_object(self) -> bool {
        self.0 >> SHIFT >= STRING
    }

    /// The arena index of an object.
    #[inline(always)]
    pub const fn at(self) -> usize {
        self.0 as u32 as usize
    }

    /// The length and bytes of a short string.
    #[inline(always)]
    pub const fn short_bytes(self) -> ([u8; 8], usize) {
        (self.0.to_le_bytes(), (self.0 >> 40 & 7) as usize)
    }

    pub const fn type_name(self) -> &'static str {
        match self.0 >> SHIFT {
            _ if self.is_num() => "number",
            SHORT | STRING => "string",
            TABLE => "table",
            FUNCTION => "function",
            USERDATA => "userdata",
            THREAD => "thread",
            _ if self.0 == NIL.0 => "nil",
            _ => "boolean",
        }
    }
}
