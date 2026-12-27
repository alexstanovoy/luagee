//! Strings: up to five bytes inside the value, up to [`INTERNED`] interned, so equal ones have equal values, and
//! longer ones by themselves, compared by their bytes.

use std::sync::Arc;

use super::Vm;
use super::error::R;
use super::fuel::BYTES;
use super::gc::{Found, Lives};
use super::value::{SHORT_MAX, Value};

/// The longest interned string; it is also what a [`Str`] keeps without a second allocation.
pub const INTERNED: usize = 38;

/// The least buckets of the interned strings.
const LEAST: usize = 256;

#[derive(Debug)]
enum Data {
    Inline(u8, [u8; INTERNED]),
    Heap(Arc<[u8]>),
}

/// Shared or inline view of a Lua string's bytes (zero-copy for heap strings).
pub(super) enum StrBytes {
    Inline(u8, [u8; INTERNED]),
    Heap(Arc<[u8]>),
}

impl std::ops::Deref for StrBytes {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        match self {
            StrBytes::Inline(len, bytes) => &bytes[..usize::from(*len)],
            StrBytes::Heap(bytes) => bytes,
        }
    }
}

#[derive(Debug)]
pub struct Str {
    data: Data,
    hash: u32,
    /// The next string of the bucket, plus one; in a free place, the next one.
    next: u32,
    pub(super) mark: u8,
}

impl Data {
    /// A short string: both its halves are copied whole, whatever they have in common, which takes no call.
    #[inline]
    fn inline(bytes: &[u8]) -> Data {
        fn ends<const N: usize>(to: &mut [u8; INTERNED], bytes: &[u8]) -> bool {
            let (Some(first), Some(last)) = (bytes.first_chunk::<N>(), bytes.last_chunk::<N>())
            else {
                return false;
            };
            to[..N].copy_from_slice(first);
            to[bytes.len() - N..bytes.len()].copy_from_slice(last);
            true
        }
        const { assert!(INTERNED <= 64, "two halves of 32 bytes cover a string") };
        let mut to = [0; INTERNED];
        if !(ends::<32>(&mut to, bytes)
            || ends::<16>(&mut to, bytes)
            || ends::<8>(&mut to, bytes)
            || ends::<4>(&mut to, bytes))
        {
            to.iter_mut().zip(bytes).for_each(|(to, byte)| *to = *byte);
        }
        Data::Inline(bytes.len() as u8, to)
    }
}

impl Str {
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        match &self.data {
            Data::Inline(len, bytes) => &bytes[..usize::from(*len)],
            Data::Heap(bytes) => bytes,
        }
    }

    /// The bytes of one that needs no second allocation, with zeros behind them.
    pub(super) fn inline_bytes(&self) -> Option<([u8; INTERNED], usize)> {
        match &self.data {
            Data::Inline(len, bytes) => Some((*bytes, usize::from(*len))),
            Data::Heap(_) => None,
        }
    }

    /// Makes a free place lead to the next one.
    pub(super) fn link(&mut self, next: u32) {
        self.next = next;
    }

    pub(super) fn size(&self) -> isize {
        let heap = match &self.data {
            Data::Inline(..) => 0,
            Data::Heap(bytes) => bytes.len(),
        };
        super::STR_SIZE + heap as isize
    }
}

/// The interned strings by the hash of their bytes.
#[derive(Debug, Default)]
pub struct Interner {
    buckets: Vec<u32>,
    count: usize,
}

impl Interner {
    pub(super) fn size(&self) -> isize {
        super::memory::bytes_of(&self.buckets)
    }

    fn clear(&mut self) {
        self.buckets.fill(0);
        self.count = 0;
    }

    /// Has about so many buckets from here on, and puts the strings into them again.
    fn resize(&mut self, buckets: usize, strings: &mut [Str]) {
        // The old ones go before there are new ones.
        self.buckets = Vec::new();
        self.buckets = vec![0; buckets.next_power_of_two().max(LEAST)];
        self.count = 0;
        let strings = strings.iter_mut().enumerate();
        strings.for_each(|(i, s)| self.link(i, s));
    }

    /// Gives back buckets that far fewer strings are left for than there were once.
    pub(super) fn shrink(&mut self, strings: &mut [Str]) {
        if self.buckets.len() > (4 * self.count).max(LEAST) {
            self.resize(2 * self.count, strings);
        }
    }

    /// Puts a string into its bucket, if it is an interned one.
    fn link(&mut self, index: usize, s: &mut Str) {
        let bucket = s.hash as usize & self.buckets.len().wrapping_sub(1);
        if let (true, Some(first)) = (s.hash != 0, self.buckets.get_mut(bucket)) {
            s.next = std::mem::replace(first, index as u32 + 1);
            self.count += 1;
        }
    }
}

impl Vm {
    /// The bytes of a string value; `scratch` holds those of a short one.
    #[inline]
    pub fn bytes<'a>(&'a self, s: Value, scratch: &'a mut [u8; 8]) -> &'a [u8] {
        if s.is_short() {
            let (bytes, len) = s.short_bytes();
            *scratch = bytes;
            return &scratch[..len];
        }
        let text = &self.strs[s.at()];
        debug_assert!(
            text.mark != super::gc::FREE,
            "a string used after it was collected"
        );
        text.bytes()
    }

    /// A copy of a string's bytes, for code that calls nothing while it has it: what does takes a [`Text`](super::Text).
    pub fn text(&mut self, s: Value) -> R<Vec<u8>> {
        let len = self.str_len(s);
        self.check_length(len)?;
        self.spend(len / BYTES);
        Ok(self.bytes(s, &mut [0; 8]).to_vec())
    }

    #[inline]
    pub fn str_len(&self, s: Value) -> usize {
        if s.is_short() {
            return s.short_bytes().1;
        }
        self.strs[s.at()].bytes().len()
    }

    /// Shared or inline view of a string's bytes without copying heap strings.
    #[inline]
    pub(super) fn str_bytes(&self, s: Value) -> StrBytes {
        if s.is_short() {
            let (bytes, len) = s.short_bytes();
            let mut buf = [0u8; INTERNED];
            buf[..len].copy_from_slice(&bytes[..len]);
            return StrBytes::Inline(len as u8, buf);
        }
        let text = &self.strs[s.at()];
        debug_assert!(
            text.mark != super::gc::FREE,
            "a string used after it was collected"
        );
        match &text.data {
            Data::Inline(len, bytes) => StrBytes::Inline(*len, *bytes),
            Data::Heap(bytes) => StrBytes::Heap(Arc::clone(bytes)),
        }
    }

    #[inline]
    pub fn str(&mut self, bytes: &[u8]) -> Value {
        if bytes.len() <= SHORT_MAX {
            Value::short(bytes)
        } else if bytes.len() <= INTERNED {
            self.intern(bytes, false)
        } else {
            self.intern(bytes, true)
        }
    }

    /// A string of the program's text: one that stands for its equals as a key, however long.
    pub(super) fn constant(&mut self, text: &[u8]) -> Value {
        if text.len() > INTERNED {
            self.intern(text, true)
        } else {
            self.str(text)
        }
    }

    /// A string from bytes already allocated.
    pub fn string(&mut self, bytes: Box<[u8]>) -> Value {
        self.str(&bytes)
    }

    fn new_str(&mut self, data: Data, hash: u32, long: bool) -> Value {
        let s = Str {
            data,
            hash,
            next: 0,
            mark: 0,
        };
        self.allocated(s.size());
        let index = self.x.free.strs.next;
        if index == 0 {
            super::memory::push(
                &mut self.strs,
                s,
                super::STR_SIZE,
                &mut self.x,
                &mut self.debt,
            );
            return Value::heap_str(self.strs.len() as u32 - 1, long);
        }
        self.x.free.strs.next = self.strs[index as usize].next;
        self.strs[index as usize] = s;
        Value::heap_str(index, long)
    }

    fn hash_bytes(&self, bytes: &[u8]) -> u32 {
        let mut hash = self.seed.0 ^ bytes.len() as u64;
        let mut mix = |word: u64| {
            let product =
                u128::from(hash ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
            hash = (product >> 64) as u64 ^ product as u64;
        };
        let (words, rest) = bytes.as_chunks::<8>();
        words.iter().for_each(|word| mix(u64::from_le_bytes(*word)));
        // What is left over is read as part of the last eight bytes, or, in a shorter string, the first and last four.
        if let (false, Some(last)) = (rest.is_empty(), bytes.last_chunk::<8>()) {
            mix(u64::from_le_bytes(*last));
        } else if let (Some(first), Some(last)) = (rest.first_chunk::<4>(), rest.last_chunk::<4>())
        {
            mix(u64::from(u32::from_le_bytes(*first)) << 32 | u64::from(u32::from_le_bytes(*last)));
        } else {
            rest.iter().for_each(|byte| mix(u64::from(*byte)));
        }
        // 0 marks a string outside the table.
        ((hash ^ hash >> 32) as u32).max(1)
    }

    fn intern(&mut self, bytes: &[u8], long: bool) -> Value {
        let hash = self.hash_bytes(bytes);
        if let Some(found) = self.find_interned(bytes, hash) {
            return Value::heap_str(found, long);
        }
        let data = if long {
            Data::Heap(Arc::from(bytes))
        } else {
            Data::inline(bytes)
        };
        self.add_interned(data, hash, long)
    }

    /// Makes the string that stands for all with these bytes, of which there is none.
    #[inline(always)]
    fn add_interned(&mut self, data: Data, hash: u32, long: bool) -> Value {
        let interner = &mut self.x.interner;
        if interner.count >= interner.buckets.len() {
            let before = interner.size();
            interner.resize(interner.buckets.len() * 2, &mut self.strs);
            let grown = interner.size() - before;
            self.count_aside(grown);
        }
        let value = self.new_str(data, hash, long);
        let index = value.at();
        self.x.interner.link(index, &mut self.strs[index]);
        value
    }

    #[inline(always)]
    fn find_interned(&self, bytes: &[u8], hash: u32) -> Option<u32> {
        let buckets = &self.x.interner.buckets;
        let mut at = *buckets.get(hash as usize & buckets.len().wrapping_sub(1))?;
        while at != 0 {
            let s = &self.strs[at as usize - 1];
            if s.hash == hash && s.bytes() == bytes {
                return Some(at - 1);
            }
            at = s.next;
        }
        None
    }

    /// The one string that stands for every equal one as a table key.
    /// Every string is interned on creation, so every string value is already canonical.
    #[inline(always)]
    pub fn canonical(&mut self, s: Value) -> R<Value> {
        debug_assert_ne!(self.strs[s.at()].hash, 0);
        Ok(s)
    }

    /// The canonical form of a long string that is already some table's key.
    /// Every string is interned on creation, so every string value is already canonical.
    #[inline(always)]
    pub fn find_canonical(&self, s: Value) -> Option<Value> {
        debug_assert_ne!(self.strs[s.at()].hash, 0);
        Some(s)
    }

    /// Frees the strings the collector did not reach, and links the others again. The program's own constants, first
    /// in the arena, stay: the bytes they have elsewhere are given besides.
    pub(super) fn sweep_strings(&mut self, epoch: u8) -> (Lives, isize) {
        let super::Cold {
            free,
            interner,
            constants,
            pattern_cache,
            ..
        } = &mut *self.x;
        pattern_cache.fill(None);
        interner.clear();
        let mut lasting = 0;
        for (i, s) in self.strs[..*constants].iter_mut().enumerate() {
            interner.link(i, s);
            lasting += s.size() - super::STR_SIZE;
        }
        let lives = free
            .strs
            .sweep(&mut self.strs, *constants, Str::link, |i, s| {
                if s.mark == epoch {
                    interner.link(i, s);
                    return Found::Alive(s.size());
                }
                s.data = Data::Inline(0, [0; INTERNED]);
                (s.hash, s.mark) = (0, super::gc::FREE);
                Found::Dead(0)
            });
        (lives, lasting)
    }

    /// Pure byte equality for internal compiler guards and chunk dispatch (never charges fuel).
    #[inline]
    pub fn bytes_eq(&self, a: Value, b: Value) -> bool {
        a == b
    }

    #[inline]
    pub fn str_eq(&self, a: Value, b: Value) -> bool {
        if a == b {
            if a.is_long() {
                let len = self.strs[a.at()].bytes().len();
                self.spend(luagee_core::fuel::string_long_eq(len, len));
            }
            return true;
        }
        if a.is_long() && b.is_long() {
            let (ba, bb) = (self.strs[a.at()].bytes(), self.strs[b.at()].bytes());
            let cost = luagee_core::fuel::string_long_eq(ba.len(), bb.len());
            if cost > 0 {
                self.spend(cost);
            }
        }
        false
    }

    /// Checked string equality (immediate fuel trap on equal-length `> 38`-byte strings, including `a == a`).
    #[inline]
    pub fn eq_str(&mut self, a: Value, b: Value) -> R<bool> {
        if a == b {
            if a.is_long() {
                let len = self.strs[a.at()].bytes().len();
                let cost = luagee_core::fuel::string_long_eq(len, len);
                if cost > 0 {
                    self.pay(cost)?;
                }
            }
            return Ok(true);
        }
        if a.is_long() && b.is_long() {
            let (ba, bb) = (self.strs[a.at()].bytes(), self.strs[b.at()].bytes());
            let cost = luagee_core::fuel::string_long_eq(ba.len(), bb.len());
            if cost > 0 {
                self.pay(cost)?;
            }
        }
        Ok(false)
    }

    /// Lua's `==` without metamethods.
    #[inline]
    pub fn raw_eq(&self, a: Value, b: Value) -> bool {
        if a.is_num() && b.is_num() {
            return a.f() == b.f();
        }
        self.str_eq(a, b)
    }

    /// Checked `==` without metamethods (immediate fuel check on long-string equality).
    #[inline]
    pub fn eq_raw(&mut self, a: Value, b: Value) -> R<bool> {
        if a.is_num() && b.is_num() {
            return Ok(a.f() == b.f());
        }
        self.eq_str(a, b)
    }

    pub fn str_cmp(&self, a: Value, b: Value) -> std::cmp::Ordering {
        let (mut x, mut y) = ([0; 8], [0; 8]);
        let (x, y) = (self.bytes(a, &mut x), self.bytes(b, &mut y));
        self.spend(x.len().min(y.len()) / BYTES);
        x.cmp(y)
    }

    /// Checked string ordering (immediate fuel check on `min(a.len(), b.len()) / 16`).
    #[inline]
    pub fn cmp_str(&mut self, a: Value, b: Value) -> R<std::cmp::Ordering> {
        let cost = (self.str_len(a).min(self.str_len(b)) / BYTES) as u64;
        if cost > 0 {
            self.pay(cost)?;
        }
        let (mut x, mut y) = ([0; 8], [0; 8]);
        let (x, y) = (self.bytes(a, &mut x), self.bytes(b, &mut y));
        Ok(x.cmp(y))
    }

    /// The text of a number, as `tostring` gives it (charging decimal-formatting exponent work for non-integers).
    pub fn num_to_str(&mut self, n: f64) -> R<Value> {
        let mut buffer = [0; 24];
        match super::num::number::format_int_bytes(n, &mut buffer) {
            Some(text) => Ok(self.str(text)),
            None => {
                let cost = super::num::number::default_format_fuel(n);
                if cost > 0 {
                    self.pay(cost)?;
                }
                Ok(self.str(super::num::number::format(n).as_bytes()))
            }
        }
    }

    /// The text of a number, as `tostring` gives it.
    pub fn num_str(&mut self, n: f64) -> Value {
        let mut buffer = [0; 24];
        match super::num::number::format_int_bytes(n, &mut buffer) {
            Some(text) => self.str(text),
            None => {
                let cost = super::num::number::default_format_fuel(n);
                if cost > 0 {
                    self.spend(cost);
                }
                self.str(super::num::number::format(n).as_bytes())
            }
        }
    }

    /// Appends a string's bytes or a number's text without charging byte fuel (caller charges).
    #[inline]
    pub fn append(&self, out: &mut Vec<u8>, value: Value) -> bool {
        if value.is_str() {
            out.extend_from_slice(self.bytes(value, &mut [0; 8]));
        } else if value.is_num() {
            append_number(out, value.f());
        } else {
            return false;
        }
        true
    }

    /// `..` of strings and numbers. The error of an operator does not say where it was.
    pub fn join(&mut self, parts: &[Value]) -> R<Value> {
        self.pay(luagee_core::fuel::STRING_COST)?;
        self.joined(parts).map_err(|thrown| self.nowhere(thrown))
    }

    /// `string.format` of parts that are formatted.
    pub fn compose(&mut self, parts: &[Value]) -> R<Value> {
        self.joined(parts)
    }

    #[inline(always)]
    fn joined(&mut self, parts: &[Value]) -> R<Value> {
        if let Some(short) = Value::short_join(parts) {
            return Ok(short);
        }
        // Charge non-integer decimal formatting work in order, matching `VmBuf::extend_number`.
        let mut total_len = 0usize;
        let mut has_non_int = false;
        let mut buf = [0; 24];
        for &part in parts {
            if part.is_num() {
                let n = part.f();
                if let Some(digits) = super::num::number::format_int_bytes(n, &mut buf) {
                    total_len = total_len.saturating_add(digits.len());
                } else {
                    has_non_int = true;
                    let cost = super::num::number::default_format_fuel(n);
                    if cost > 0 {
                        self.pay(cost)?;
                    }
                    total_len = total_len.saturating_add(super::num::number::format(n).len());
                }
            } else {
                total_len = total_len.saturating_add(self.str_len(part));
            }
        }
        self.check_length(total_len)?;
        let copy_fuel = luagee_core::fuel::copy_bytes(total_len);
        if copy_fuel > 0 {
            self.pay(copy_fuel)?;
        }
        if total_len <= INTERNED && !has_non_int {
            let mut buffer = [0u8; INTERNED];
            let mut at = 0;
            for &part in parts {
                let (mut digits, mut scratch);
                let bytes = if part.is_num() {
                    digits = [0; 24];
                    super::num::number::format_int_bytes(part.f(), &mut digits)
                        .expect("checked integer above")
                } else {
                    scratch = [0; 8];
                    self.bytes(part, &mut scratch)
                };
                buffer[at..at + bytes.len()].copy_from_slice(bytes);
                at += bytes.len();
            }
            return Ok(self.str(&buffer[..at]));
        }
        if total_len <= INTERNED {
            let mut buffer = [0u8; INTERNED];
            let mut at = 0;
            for &part in parts {
                let (mut digits, mut scratch, number);
                let bytes = if part.is_num() {
                    digits = [0; 24];
                    match super::num::number::format_int_bytes(part.f(), &mut digits) {
                        Some(text) => text,
                        None => {
                            number = super::num::number::format(part.f());
                            number.as_bytes()
                        }
                    }
                } else {
                    scratch = [0; 8];
                    self.bytes(part, &mut scratch)
                };
                buffer[at..at + bytes.len()].copy_from_slice(bytes);
                at += bytes.len();
            }
            return Ok(self.str(&buffer[..at]));
        }
        let mut out = Vec::with_capacity(total_len);
        for &part in parts {
            self.append(&mut out, part);
        }
        Ok(self.str(&out))
    }
}

pub fn append_number(out: &mut Vec<u8>, n: f64) {
    match super::num::number::format_int_bytes(n, &mut [0; 24]) {
        Some(text) => out.extend_from_slice(text),
        None => out.extend_from_slice(super::num::number::format(n).as_bytes()),
    }
}
