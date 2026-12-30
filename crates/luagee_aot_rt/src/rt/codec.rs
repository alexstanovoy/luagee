//! How the compiler writes numbers into a program for the runtime to read.
//!
//! They are printable characters, five bits in each and one that says that more follow, so that they take little room
//! in the source of a program.

use super::num;

/// Writes numbers as printable characters: neither a quote nor a backslash is among them.
#[derive(Default)]
pub struct Writer(Vec<u8>);

/// The characters: from `0` on, without the backslash.
const FIRST: u8 = b'0';
const LEFT_OUT: u8 = b'\\';
const BITS: u32 = 5;
const MORE: u64 = 1 << BITS;

impl Writer {
    pub fn wide(&mut self, mut n: u64) {
        loop {
            let digit = n % MORE;
            n >>= BITS;
            let more = if n > 0 { MORE } else { 0 };
            let c = FIRST + (digit | more) as u8;
            self.0.push(if c < LEFT_OUT { c } else { c + 1 });
            if n == 0 {
                return;
            }
        }
    }

    pub fn number(&mut self, n: usize) {
        self.wide(n as u64);
    }

    /// A whole number of moderate size is short; anything else is all of its bits.
    pub fn float(&mut self, n: f64) {
        let whole = n as i64;
        if whole as f64 == n && whole.unsigned_abs() < 1 << 60 {
            self.wide(whole.unsigned_abs() << 2 | u64::from(whole < 0) << 1);
        } else {
            self.number(1);
            self.wide(num::canonical(n).to_bits());
        }
    }

    /// Numbers in ascending order.
    pub fn list(&mut self, numbers: &[usize]) {
        self.number(numbers.len());
        let mut before = 0;
        for n in numbers {
            self.number(n - before);
            before = *n;
        }
    }

    /// Functions in ascending order, for a reader that may never ask for them.
    pub fn functions(&mut self, numbers: &[usize]) {
        let (mut list, mut before) = (Writer::default(), 0);
        for n in numbers {
            list.number(n - before);
            before = *n;
        }
        self.number(list.0.len());
        self.raw(&list.0);
    }

    pub fn raw(&mut self, written: &[u8]) {
        self.0.extend_from_slice(written);
    }

    pub fn done(self) -> Vec<u8> {
        self.0
    }
}

/// Reads what a [`Writer`] wrote. The compiler wrote it for this very runtime: past its end there are only zeros.
pub struct Reader(std::slice::Iter<'static, u8>);

impl Reader {
    pub fn new(bytes: &'static [u8]) -> Reader {
        Reader(bytes.iter())
    }

    pub fn wide(&mut self) -> u64 {
        let (mut n, mut shift) = (0, 0);
        for &c in self.0.by_ref() {
            let digit = u64::from(if c > LEFT_OUT { c - 1 } else { c } - FIRST);
            n |= (digit % MORE).checked_shl(shift).unwrap_or(0);
            shift += BITS;
            if digit < MORE {
                break;
            }
        }
        n
    }

    pub fn number(&mut self) -> usize {
        self.wide() as usize
    }

    /// How many characters are left.
    pub fn left(&self) -> usize {
        self.0.len()
    }

    pub fn float(&mut self) -> f64 {
        match self.wide() {
            1 => num::canonical(f64::from_bits(self.wide())),
            n if n & 2 != 0 => num::neg((n >> 2) as f64),
            n => (n >> 2) as f64,
        }
    }

    pub fn list(&mut self) -> Vec<u32> {
        let mut list = Vec::new();
        self.list_into(&mut list);
        list
    }

    /// Adds a list to others. Each number takes a character at least: a count that is wrong adds no more than that.
    pub fn list_into(&mut self, all: &mut Vec<u32>) {
        let mut before = 0;
        for _ in 0..self.number().min(self.0.len()) {
            before += self.wide() as u32;
            all.push(before);
        }
    }

    pub fn skip(&mut self, count: usize) {
        self.0 = self.0.as_slice().get(count..).unwrap_or_default().iter();
    }
}

/// The numbers of some functions, as they were written: they matter only once a fact is true no more.
#[derive(Clone, Copy, Debug, Default)]
pub struct Functions(&'static [u8]);

impl Functions {
    pub fn new(written: &'static [u8]) -> Functions {
        Functions(written)
    }

    pub fn read_into(self, all: &mut Vec<u32>) {
        let (mut from, mut before) = (Reader::new(self.0), 0);
        while from.left() > 0 {
            before += from.wide() as u32;
            all.push(before);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_come_back_as_they_were_written_in_characters_a_literal_can_hold() {
        let numbers = [0, 1, 31, 32, 1000, u64::from(u32::MAX), u64::MAX];
        let floats = [
            0.0,
            5.0,
            -5.0,
            0.5,
            1e300,
            f64::INFINITY,
            -2_251_799_813_685_248.0,
        ];
        let mut out = Writer::default();
        numbers.iter().for_each(|n| out.wide(*n));
        floats.iter().for_each(|n| out.float(*n));
        out.list(&[2, 3, 1000]);
        let written = out.done();
        assert!(written.iter().all(u8::is_ascii_graphic));
        assert!(!written.iter().any(|c| b"\"\\'".contains(c)));
        let mut from = Reader::new(written.leak());
        assert_eq!(numbers.map(|_| from.wide()), numbers);
        assert_eq!(floats.map(|_| from.float()), floats);
        assert_eq!(from.list(), [2, 3, 1000]);
        assert_eq!((from.wide(), from.list()), (0, Vec::new()), "past the end");
    }
}
