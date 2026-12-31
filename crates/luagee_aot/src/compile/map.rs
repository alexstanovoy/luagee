//! Hash tables with a fixed, quick hash: the same program is always compiled the same way, and what is hashed is small.

use std::fmt;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::rc::Rc;

pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<Quick>>;
pub type HashSet<K> = std::collections::HashSet<K, BuildHasherDefault<Quick>>;

/// Multiplies and rotates, word by word.
#[derive(Clone, Copy, Debug, Default)]
pub struct Quick(u64);

impl Quick {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

impl Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        words
            .iter()
            .for_each(|word| self.add(u64::from_le_bytes(*word)));
        self.add(
            rest.iter()
                .fold(rest.len() as u64, |all, byte| all << 8 | u64::from(*byte)),
        );
    }

    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }

    fn write_u32(&mut self, n: u32) {
        self.add(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    fn finish(&self) -> u64 {
        // The table takes its bits from both ends.
        self.0 ^ (self.0 >> 32)
    }
}

/// Values in the order they were first added, each once. There may be as many as a large program has expressions.
pub struct Distinct<T> {
    list: Vec<Rc<T>>,
    known: HashSet<Rc<T>>,
}

impl<T: Eq + Hash> Distinct<T> {
    pub fn add(&mut self, value: T) {
        if !self.contains(&value) {
            let value = Rc::new(value);
            self.known.insert(value.clone());
            self.list.push(value);
        }
    }

    pub fn contains(&self, value: &T) -> bool {
        self.known.contains(value)
    }

    /// Asks of each value once, in their order.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        self.list.retain(|value| {
            let kept = keep(value);
            if !kept {
                self.known.remove(value);
            }
            kept
        });
    }

    pub fn clear(&mut self) {
        self.list.clear();
        self.known.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.list.iter().map(|value| &**value)
    }
}

impl<T> Default for Distinct<T> {
    fn default() -> Distinct<T> {
        Distinct {
            list: Vec::new(),
            known: HashSet::default(),
        }
    }
}

impl<T> Clone for Distinct<T> {
    fn clone(&self) -> Distinct<T> {
        Distinct {
            list: self.list.clone(),
            known: self.known.clone(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Distinct<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.list.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn listed<T: Copy + Eq + Hash>(values: &Distinct<T>) -> Vec<T> {
        values.iter().copied().collect()
    }

    #[test]
    fn distinct_values_keep_the_order_they_were_first_added_in() {
        let mut values = Distinct::default();
        for value in [5, 3, 5, 9, 3, 1, 9] {
            values.add(value);
        }
        assert_eq!(listed(&values), [5, 3, 9, 1]);
        assert_eq!(format!("{values:?}"), "[5, 3, 9, 1]");
    }

    #[test]
    fn a_value_that_was_taken_out_can_be_added_again() {
        let mut values = Distinct::default();
        for value in [5, 3, 9] {
            values.add(value);
        }
        let before = values.clone();
        values.retain(|value| *value != 3);
        assert_eq!(listed(&values), [5, 9]);
        for value in [9, 3] {
            values.add(value);
        }
        assert_eq!(listed(&values), [5, 9, 3]);
        values.clear();
        assert!(values.is_empty());
        values.add(9);
        assert_eq!(listed(&values), [9]);
        assert_eq!(listed(&before), [5, 3, 9]);
    }

    #[test]
    fn each_value_is_asked_of_once_and_in_order_whether_to_keep_it() {
        let mut values = Distinct::default();
        for value in 0..100 {
            values.add(value);
        }
        let mut asked = Vec::new();
        values.retain(|value| {
            asked.push(*value);
            asked.len() % 2 == 1
        });
        assert!(asked.into_iter().eq(0..100));
        assert!(values.iter().copied().eq((0..100).step_by(2)));
        for value in 0..100 {
            assert_eq!(values.contains(&value), value % 2 == 0, "{value}");
        }
    }

    #[test]
    fn adding_a_value_does_not_compare_it_with_all_others() {
        thread_local!(static COMPARED: Cell<usize> = const { Cell::new(0) });
        #[derive(Eq)]
        struct Counted(usize);
        impl PartialEq for Counted {
            fn eq(&self, other: &Counted) -> bool {
                COMPARED.set(COMPARED.get() + 1);
                self.0 == other.0
            }
        }
        impl Hash for Counted {
            fn hash<H: Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }
        const VALUES: usize = 100_000;
        let mut values = Distinct::default();
        for value in (0..VALUES).chain(0..VALUES) {
            values.add(Counted(value));
        }
        assert!(values.iter().map(|value| value.0).eq(0..VALUES));
        let compared = COMPARED.get();
        assert!(compared < 4 * VALUES, "{compared} comparisons");
    }
}
