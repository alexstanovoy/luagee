//! What a value can be: primitive kinds, the range of its numbers, and the exact tables, functions and strings.
#![allow(
    clippy::float_arithmetic,
    reason = "ranges of doubles are computed with doubles"
)]

use std::ops::{Add, Div, Mul, Neg, Sub};
use std::rc::Rc;

use super::hir::Name;
use super::set::Set;

pub const NIL: u16 = 1;
pub const FALSE: u16 = 2;
pub const TRUE: u16 = 4;
pub const BOOL: u16 = FALSE | TRUE;
pub const NUM: u16 = 8;
pub const STR: u16 = 16;
/// A table; which ones is in `objs`.
pub const TABLE: u16 = 32;
/// A function; which ones is in `objs`.
pub const FUNC: u16 = 64;
pub const USER: u16 = 128;
pub const THREAD: u16 = 256;
/// What the collector follows.
pub const HEAP: u16 = STR | TABLE | FUNC | USER | THREAD;

/// 2^51: integers up to here are kept as `i64`s. All are exact doubles, and so is the sum of any with [`num::int`]'s
/// constant.
///
/// [`num::int`]: crate::rt::num::int
pub use crate::rt::facts::EXACT;
/// 2^53: where a double that counts by ones stands still, as it is the closest one to every sum. One that counts by at
/// most 2^n does 2^n times as far. A counter that starts below never gets past that, and is an `i64`, too: one that
/// [`num::count`] rounds as a double is.
///
/// [`num::count`]: crate::rt::num::count
pub const STILL: f64 = 9_007_199_254_740_992.0;
/// The steps this is done for, a power of two.
const STEP: f64 = 16.0;
/// More values than any list on the stack has: lists grow by recursion alone, which ends long before.
pub const LISTED: f64 = 2_147_483_647.0;
/// 2^49: as far as a `for` counts integers whose limit may be any number. The loop ends with an error there, after days:
/// it starts below [`START`], and a step is at most [`STEP`]. Some arithmetic on such a counter is exact, too.
const COUNTED: f64 = crate::rt::num::COUNTED as f64;
const START: f64 = COUNTED / 2.0;
/// Where a growing range rests before it is given up as unbounded: a remainder or a mask on the way back to the start
/// often bounds it from there.
const RESTS: [f64; 6] = [
    255.0,
    65_535.0,
    2_147_483_647.0,
    4_294_967_295.0,
    1_099_511_627_776.0,
    EXACT,
];
/// Where the bounds of whole numbers of a kind rest: what fits 32 bits, and what leaves room to multiply by.
const KINDS: [f64; 3] = [2_147_483_647.0, 1_099_511_627_776.0, EXACT];
/// The most constant strings or objects followed one by one.
const STRINGS: usize = 64;

/// The most beginnings of unknown strings followed one by one.
const STEMS: usize = 8;

/// A table made at some place (a class), a compiled function, a library function, or one of the host's.
pub type Obj = u32;
pub const FUNCTION: Obj = 1 << 30;
pub const BUILTIN: Obj = 1 << 31;
pub const HOST: Obj = 3 << 30;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Num {
    pub lo: f64,
    pub hi: f64,
    /// May have a fraction, be negative zero, be NaN.
    pub frac: bool,
    pub neg_zero: bool,
    pub nan: bool,
    /// It was counted, so that one past [`EXACT`] is an integer all the same.
    pub far: bool,
}

impl Num {
    pub const ANY: Num = Num {
        lo: f64::NEG_INFINITY,
        hi: f64::INFINITY,
        frac: true,
        neg_zero: true,
        nan: true,
        far: false,
    };

    pub const fn int(lo: f64, hi: f64) -> Num {
        Num {
            lo,
            hi,
            frac: false,
            neg_zero: false,
            nan: false,
            far: false,
        }
    }

    pub fn of(n: f64) -> Num {
        if n.is_nan() {
            return Num::ANY;
        }
        Num {
            lo: n,
            hi: n,
            frac: n.trunc() != n,
            neg_zero: n == 0.0 && n.is_sign_negative(),
            nan: false,
            far: false,
        }
    }

    /// Whether an `i64` holds every such number.
    pub fn is_int(self) -> bool {
        self.is_within(if self.far { STILL * STEP } else { EXACT })
    }

    /// Whether every such number is an integer that is exact in all that is done with integers.
    pub fn is_exact(self) -> bool {
        self.is_within(EXACT)
    }

    fn is_within(self, bound: f64) -> bool {
        !self.frac && !self.neg_zero && !self.nan && self.lo >= -bound && self.hi <= bound
    }

    pub fn constant(self) -> Option<f64> {
        (self.lo == self.hi && !self.nan && !(self.lo == 0.0 && self.neg_zero)).then_some(self.lo)
    }

    pub fn has_zero(self) -> bool {
        self.lo <= 0.0 && self.hi >= 0.0
    }

    fn unbounded(self) -> bool {
        self.lo == f64::NEG_INFINITY || self.hi == f64::INFINITY
    }

    fn join(self, o: Num) -> Num {
        Num {
            lo: self.lo.min(o.lo),
            hi: self.hi.max(o.hi),
            frac: self.frac || o.frac,
            neg_zero: self.neg_zero || o.neg_zero,
            nan: self.nan || o.nan,
            far: self.far || o.far,
        }
    }

    /// The hull of some bounds; a NaN among them is an unknown bound.
    fn hull<const N: usize>(bounds: [f64; N], frac: bool) -> Num {
        let unknown = bounds.iter().any(|b| b.is_nan());
        Num {
            lo: if unknown {
                f64::NEG_INFINITY
            } else {
                bounds.iter().copied().fold(f64::INFINITY, f64::min)
            },
            hi: if unknown {
                f64::INFINITY
            } else {
                bounds.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            },
            frac,
            neg_zero: false,
            nan: false,
            far: false,
        }
    }

    pub fn most(self) -> f64 {
        self.lo.abs().max(self.hi.abs())
    }

    /// `a % b` as Lua computes it, `a - floor(a / b) * b`: the remainder of integers up to 2^53, whose quotient no
    /// rounding takes to the next integer, and for other numbers something near it, by what rounding loses.
    pub fn modulo(self, o: Num) -> Num {
        let mut n = self.remainder(o);
        if self.frac || o.frac || self.most() > STILL || o.most() > STILL {
            let least = match o.has_zero() {
                true => 0.0,
                false => o.lo.abs().min(o.hi.abs()),
            };
            // By a number so small the quotient is infinite.
            let endless = o.frac && self.most() / least == f64::INFINITY;
            let lost = match endless {
                true => f64::INFINITY,
                false => self.most() / EXACT,
            };
            n.lo -= lost;
            n.hi += lost;
        }
        n
    }

    /// `math.fmod` of numbers that are not negative, which is exact.
    pub fn remainder(self, o: Num) -> Num {
        let frac = self.frac || o.frac;
        let less = if frac { 0.0 } else { 1.0 };
        let mut n = Num::int(0.0, 0.0);
        if o.hi > 0.0 {
            n.hi = (o.hi - less).max(0.0);
            if self.lo >= 0.0 {
                n.hi = n.hi.min(self.hi);
            }
        }
        if o.lo < 0.0 {
            n.lo = (o.lo + less).min(0.0);
        }
        n.frac = frac;
        n.nan = self.nan || o.nan || o.has_zero() || self.unbounded() || o.unbounded();
        n
    }

    pub fn pow(self, o: Num) -> Num {
        if o.constant() == Some(2.0) {
            let mut n = self * self;
            if self.has_zero() {
                n.lo = 0.0;
            }
            n.neg_zero = false;
            n.nan = self.nan;
            return n;
        }
        if self.lo >= 0.0 && !self.neg_zero && !self.nan && !o.nan {
            return Num {
                lo: 0.0,
                nan: false,
                neg_zero: false,
                ..Num::ANY
            };
        }
        Num::ANY
    }

    pub fn floor(self) -> Num {
        if !self.frac {
            return self;
        }
        Num {
            lo: self.lo.floor(),
            hi: self.hi.floor(),
            frac: false,
            ..self
        }
    }

    pub fn ceil(self) -> Num {
        if !self.frac {
            return self;
        }
        Num {
            lo: self.lo.ceil(),
            hi: self.hi.ceil(),
            frac: false,
            neg_zero: self.neg_zero || self.lo < 0.0,
            ..self
        }
    }

    pub fn abs(self) -> Num {
        Num {
            lo: if self.has_zero() {
                0.0
            } else {
                self.lo.abs().min(self.hi.abs())
            },
            hi: self.most(),
            neg_zero: false,
            ..self
        }
    }

    pub fn sqrt(self) -> Num {
        Num {
            lo: 0.0,
            hi: if self.hi > 0.0 { self.hi.sqrt() } else { 0.0 },
            frac: true,
            neg_zero: self.neg_zero,
            nan: self.nan || self.lo < 0.0,
            far: false,
        }
    }

    /// `math.max` and `math.min`: one of the operands.
    pub fn pick(self, o: Num, max: bool) -> Num {
        let mut n = self.join(o);
        if max && !n.nan {
            n.lo = self.lo.max(o.lo);
        } else if !n.nan {
            n.hi = self.hi.min(o.hi);
        }
        n
    }

    /// Whether a `for` by any such step counts up.
    pub fn counts_up(self) -> bool {
        !self.nan && (self.lo > 0.0 || self.lo == 0.0 && !self.neg_zero)
    }

    /// Whether a numeric `for` can count such integers exactly up to a limit that is exact. Where it starts farther away
    /// than that, no round begins.
    pub fn counts(start: Num, step: Num) -> bool {
        let up = step.hi < 0.0 || start.lo >= -EXACT;
        let down = step.counts_up() || start.hi <= EXACT;
        start.is_int() && step.is_exact() && up && down
    }

    /// The values a numeric `for` gives its variable.
    pub fn counted(start: Num, limit: Num, step: Num) -> Num {
        if start.lo > start.hi || limit.lo > limit.hi {
            // Not reached yet.
            return Num::int(f64::INFINITY, f64::NEG_INFINITY);
        }
        let begins = Num::counts(start, step) && start.most() <= START;
        // Without a limit that is an exact integer, too, the loop ends itself.
        let bound = match begins && step.most() <= STEP && !limit.is_exact() {
            true => COUNTED,
            false => f64::INFINITY,
        };
        // The last one counted up to, and down to.
        let (above, below) = (limit.hi.min(bound), limit.lo.max(-bound));
        Num {
            lo: if step.counts_up() {
                start.lo
            } else if step.hi < 0.0 {
                below.min(start.hi)
            } else {
                below.min(start.lo)
            },
            hi: if step.hi < 0.0 {
                start.hi
            } else if step.counts_up() {
                above.max(start.lo)
            } else {
                above.max(start.hi)
            },
            frac: start.frac || step.frac,
            neg_zero: start.neg_zero,
            nan: false,
            far: false,
        }
    }
}

impl Num {
    /// How often a numeric `for` goes around, at most: without end where it does not count exact integers.
    pub fn rounds(start: Num, limit: Num, step: Num) -> Num {
        let counted = Num::counted(start, limit, step);
        let least = if step.hi < 0.0 { -step.hi } else { step.lo };
        let most = if counted.lo > counted.hi {
            0.0
        } else if Num::counts(start, step) && counted.is_exact() && least >= 1.0 {
            ((counted.hi - counted.lo) / least).floor() + 1.0
        } else {
            f64::INFINITY
        };
        Num::int(0.0, most)
    }

    /// The sum of such integers, from none of them to as many as there are rounds.
    pub fn up_to(self, rounds: Num) -> Num {
        let sum = |bound: f64| if bound == 0.0 { 0.0 } else { bound * rounds.hi };
        Num::int(sum(self.lo.min(0.0)), sum(self.hi.max(0.0)))
    }

    /// The numbers of the same kind: whole ones, not negative if none is, or any.
    pub fn kind(self) -> Num {
        if self.frac || self.nan {
            return Num::ANY;
        }
        if !self.is_exact() {
            // One that was counted, or is too large to be more than a number without a fraction.
            return self;
        }
        let bound = |reached: f64| {
            let mut bounds = KINDS.into_iter();
            bounds.find(|bound| *bound >= reached).unwrap_or(EXACT)
        };
        Num {
            lo: if self.lo >= 0.0 {
                0.0
            } else {
                -bound(-self.lo)
            },
            hi: bound(self.hi.max(0.0)),
            ..self
        }
    }

    /// What is in both of two ranges.
    pub fn within(self, o: Num) -> Num {
        Num {
            lo: self.lo.max(o.lo),
            hi: self.hi.min(o.hi),
            ..self
        }
    }
}

impl Add for Num {
    type Output = Num;

    fn add(self, o: Num) -> Num {
        let mut n = Num::hull([self.lo + o.lo, self.hi + o.hi], self.frac || o.frac);
        n.far = self.far || o.far;
        n.neg_zero = self.neg_zero && o.neg_zero;
        n.nan = self.nan
            || o.nan
            || (self.hi == f64::INFINITY && o.lo == f64::NEG_INFINITY)
            || (self.lo == f64::NEG_INFINITY && o.hi == f64::INFINITY);
        n
    }
}

impl Sub for Num {
    type Output = Num;

    fn sub(self, o: Num) -> Num {
        let mut n = self
            + Num {
                lo: -o.hi,
                hi: -o.lo,
                neg_zero: false,
                ..o
            };
        n.neg_zero = self.neg_zero && o.has_zero();
        n
    }
}

impl Mul for Num {
    type Output = Num;

    fn mul(self, o: Num) -> Num {
        let product = |a: f64, b: f64| if a == 0.0 || b == 0.0 { 0.0 } else { a * b };
        let mut n = Num::hull(
            [
                product(self.lo, o.lo),
                product(self.lo, o.hi),
                product(self.hi, o.lo),
                product(self.hi, o.hi),
            ],
            self.frac || o.frac,
        );
        let negative = self.lo < 0.0 || o.lo < 0.0;
        n.neg_zero = self.neg_zero
            || o.neg_zero
            || (negative && n.frac)
            || (self.has_zero() && o.lo < 0.0)
            || (o.has_zero() && self.lo < 0.0);
        n.nan = self.nan
            || o.nan
            || (self.unbounded() && o.has_zero())
            || (o.unbounded() && self.has_zero());
        n
    }
}

impl Div for Num {
    type Output = Num;

    fn div(self, o: Num) -> Num {
        if o.has_zero() || o.unbounded() || self.unbounded() {
            return Num {
                neg_zero: self.lo < 0.0 || o.lo < 0.0 || self.neg_zero || o.neg_zero,
                nan: self.nan
                    || o.nan
                    || (self.has_zero() && o.has_zero())
                    || (self.unbounded() && o.unbounded()),
                ..Num::ANY
            };
        }
        let mut n = Num::hull(
            [
                self.lo / o.lo,
                self.lo / o.hi,
                self.hi / o.lo,
                self.hi / o.hi,
            ],
            true,
        );
        n.neg_zero = self.lo < 0.0 || o.lo < 0.0 || self.neg_zero;
        n.nan = self.nan || o.nan;
        n
    }
}

impl Neg for Num {
    type Output = Num;

    fn neg(self) -> Num {
        Num {
            lo: -self.hi,
            hi: -self.lo,
            neg_zero: self.has_zero(),
            ..self
        }
    }
}

/// The bound a gap below another, or above it.
pub fn below(bound: f64, gap: f64) -> f64 {
    bound - gap
}

pub fn above(bound: f64, gap: f64) -> f64 {
    bound + gap
}

#[derive(Clone, PartialEq, Debug)]
pub struct Ty {
    pub tags: u16,
    /// Its numbers, when it can be one.
    pub num: Num,
    /// Its tables and functions, in order.
    pub objs: Option<Set>,
    /// All the strings it can be, when they are few and known.
    pub strs: Option<Rc<[Name]>>,
    /// When they are not: what each begins with, if that is known.
    pub stems: Option<Rc<[Name]>>,
    /// Those are only what some of them begin with, while others may be any: whoever looks for the files that a program may
    /// ask for goes by it, and nobody relies on it.
    pub unsure: bool,
    /// A coroutine that the program made may be among them, and not only those of code nobody knows.
    pub own_thread: bool,
}

const NO_NUM: Num = Num::int(f64::INFINITY, f64::NEG_INFINITY);

impl Default for Ty {
    fn default() -> Ty {
        Ty::BOTTOM
    }
}

/// Some of the beginnings in either of two sorted lists: the shortest ones, so that it comes to an end when a loop puts
/// more and more before a string.
fn shortest(a: &[Name], b: &[Name]) -> Rc<[Name]> {
    let mut all = merge(a, b).to_vec();
    all.sort_by_key(|stem| stem.len());
    all.truncate(STEMS);
    all.sort_unstable();
    all.into()
}

/// What is in either of two sorted lists.
fn merge<T: Ord + Clone>(a: &[T], b: &[T]) -> Rc<[T]> {
    let mut all = Vec::with_capacity(a.len() + b.len());
    let (mut a, mut b) = (a.iter().peekable(), b.iter().peekable());
    loop {
        let next = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) if x == y => {
                b.next();
                a.next()
            }
            (Some(x), Some(y)) if x > y => b.next(),
            (Some(_), _) => a.next(),
            _ => b.next(),
        };
        match next {
            Some(item) => all.push(item.clone()),
            None => return all.into(),
        }
    }
}

impl Ty {
    /// No value: code not reached yet.
    pub const BOTTOM: Ty = Ty::tags(0);

    pub const fn tags(tags: u16) -> Ty {
        Ty {
            tags,
            num: if tags & NUM != 0 { Num::ANY } else { NO_NUM },
            objs: None,
            strs: None,
            stems: None,
            unsure: false,
            own_thread: false,
        }
    }

    pub const NIL: Ty = Ty::tags(NIL);
    pub const BOOL: Ty = Ty::tags(BOOL);
    pub const STR: Ty = Ty::tags(STR);

    pub fn num(num: Num) -> Ty {
        Ty {
            num,
            ..Ty::tags(NUM)
        }
    }

    pub fn int(lo: f64, hi: f64) -> Ty {
        Ty::num(Num::int(lo, hi))
    }

    /// The integers of at most some magnitude.
    pub fn within(bound: f64) -> Ty {
        Ty::int(-bound, bound)
    }

    pub fn string(s: &Name) -> Ty {
        Ty {
            strs: Some(Rc::from([s.clone()])),
            ..Ty::STR
        }
    }

    /// Unknown strings that begin with `stem`.
    pub fn starting_with(stem: Name) -> Ty {
        Ty {
            stems: (!stem.is_empty()).then(|| Rc::from([stem])),
            ..Ty::STR
        }
    }

    /// It among strings that may begin in any other way.
    pub fn among_others(mut self) -> Ty {
        if self.has(STR) {
            self.stems = self.strs.take().or(self.stems);
            self.unsure = self.stems.is_some();
        }
        self
    }

    pub fn bool(b: bool) -> Ty {
        Ty::tags(if b { TRUE } else { FALSE })
    }

    pub fn obj(obj: Obj) -> Ty {
        Ty {
            objs: Set::of(vec![obj]),
            ..Ty::tags(if obj < FUNCTION { TABLE } else { FUNC })
        }
    }

    /// A type whose only values are the given tables and functions.
    pub fn objs(items: Vec<Obj>) -> Ty {
        let Some(set) = Set::of(items) else {
            return Ty::BOTTOM;
        };
        let mut tags = 0;
        if !set.tables().is_empty() {
            tags |= TABLE;
        }
        if !set.functions().is_empty() {
            tags |= FUNC;
        }
        Ty {
            objs: Some(set),
            ..Ty::tags(tags)
        }
    }

    pub fn has(&self, tags: u16) -> bool {
        self.tags & tags != 0
    }

    /// Whether it can be nothing but `tags`.
    pub fn only(&self, tags: u16) -> bool {
        self.tags & !tags == 0 && self.tags != 0
    }

    pub fn is_bottom(&self) -> bool {
        self.tags == 0
    }

    pub fn objects(&self) -> &[Obj] {
        self.objs.as_ref().map(Set::items).unwrap_or_default()
    }

    pub fn classes(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.objs
            .as_ref()
            .map(Set::tables)
            .unwrap_or_default()
            .iter()
            .map(|o| *o as usize)
    }

    pub fn functions(&self) -> &[Obj] {
        self.objs.as_ref().map(Set::functions).unwrap_or_default()
    }

    pub fn builtins(&self) -> &[Obj] {
        self.objs.as_ref().map(Set::builtins).unwrap_or_default()
    }

    /// The one object it always is.
    pub fn single(&self) -> Option<Obj> {
        match self.objects() {
            [obj] if self.only(TABLE | FUNC) && *obj < HOST => Some(*obj),
            _ => None,
        }
    }

    /// Whether it may be what a weak table loses. Strings are values, and stay.
    pub fn may_be_lost(&self) -> bool {
        self.has(TABLE | FUNC | USER | THREAD)
    }

    /// The strings it can be, when all are known.
    pub fn strings(&self) -> Option<&[Name]> {
        if self.has(STR) {
            self.strs.as_deref()
        } else {
            None
        }
    }

    /// What every string it can be begins with, when that is known.
    pub fn stems(&self) -> Option<&[Name]> {
        let known = self.stems.as_deref().filter(|_| !self.unsure);
        self.strs.as_deref().or(known)
    }

    /// What strings it can be begin with, as far as any is known: there may be others.
    pub fn likely_stems(&self) -> Option<&[Name]> {
        self.strs.as_deref().or(self.stems.as_deref())
    }

    /// The one string it always is.
    pub fn one_string(&self) -> Option<&Name> {
        match self.strings() {
            Some([s]) if self.only(STR) => Some(s),
            _ => None,
        }
    }

    /// Whether it can be this string.
    pub fn may_be(&self, name: &Name) -> bool {
        self.has(STR) && self.strings().is_none_or(|names| names.contains(name))
    }

    pub fn join(&mut self, o: &Ty) -> bool {
        if o.tags == 0 {
            return false;
        }
        let before_tags = self.tags;
        let mut changed = o.tags & !self.tags != 0 || o.own_thread && !self.own_thread;
        self.own_thread |= o.own_thread;
        if o.has(STR) {
            let strs = match (&self.strs, &o.strs) {
                _ if !self.has(STR) => o.strs.clone(),
                (Some(a), Some(b)) if a == b => self.strs.clone(),
                (Some(a), Some(b)) => Some(merge(a, b)).filter(|all| all.len() <= STRINGS),
                _ => None,
            };
            let (stems, unsure) = match (self.stems(), o.stems()) {
                _ if strs.is_some() => (None, false),
                _ if !self.has(STR) => (o.stems.clone(), o.unsure),
                (Some(a), Some(b)) => {
                    let all = Some(merge(a, b)).filter(|all| all.len() <= STEMS);
                    (all, false)
                }
                // What was sure of the strings on one side is nothing to go by with any others.
                _ => {
                    let some = |ty: &Ty| ty.stems.clone().filter(|_| ty.unsure);
                    let both = match (some(self), some(o)) {
                        (Some(a), Some(b)) => Some(shortest(&a, &b)),
                        (a, b) => a.or(b),
                    };
                    let unsure = both.is_some();
                    (both, unsure)
                }
            };
            changed |= before_tags & STR != 0
                && (strs != self.strs || stems != self.stems || unsure != self.unsure);
            (self.strs, self.stems, self.unsure) = (strs, stems, unsure);
        }
        if o.has(NUM) {
            let num = if self.has(NUM) {
                self.num.join(o.num)
            } else {
                o.num
            };
            changed |= num != self.num;
            self.num = num;
        }
        if let Some(other) = &o.objs {
            let objs = self
                .objs
                .as_ref()
                .map_or_else(|| other.clone(), |own| own.union(other));
            changed |= self.objs.as_ref() != Some(&objs);
            self.objs = Some(objs);
        }
        self.tags |= o.tags;
        changed
    }

    /// Whether [`Ty::join`] of `o` would change nothing, as far as that is quick to tell.
    pub fn covers(&self, o: &Ty) -> bool {
        if o.tags == 0 {
            return true;
        }
        if o.tags & !self.tags != 0 || o.own_thread && !self.own_thread {
            return false;
        }
        let objs = match (&self.objs, &o.objs) {
            (_, None) => true,
            (Some(own), Some(other)) => {
                own == other || (other.len() < own.len() && own.union(other) == *own)
            }
            (None, Some(_)) => false,
        };
        let strings = || match (&self.strs, &o.strs) {
            (Some(own), Some(other)) => {
                Rc::ptr_eq(own, other) || other.iter().all(|s| own.binary_search(s).is_ok())
            }
            (None, _) => self.stems.is_none() && !o.unsure,
            (Some(_), None) => false,
        };
        objs && (!o.has(NUM) || self.num.join(o.num) == self.num) && (!o.has(STR) || strings())
    }

    pub fn or(mut self, o: &Ty) -> Ty {
        self.join(o);
        self
    }

    /// It with some kinds ruled out.
    pub fn without(&self, tags: u16) -> Ty {
        self.keep(!tags)
    }

    /// It without one specific table or function object.
    pub fn without_obj(&self, obj: Obj) -> Ty {
        let Some(objs) = &self.objs else {
            return self.clone();
        };
        if !objs.items().contains(&obj) {
            return self.clone();
        }
        let mut kept = self.clone();
        let items: Vec<Obj> = objs.items().iter().copied().filter(|&o| o != obj).collect();
        kept.objs = Set::of(items);
        if obj < FUNCTION {
            if kept.objs.as_ref().is_none_or(|s| s.tables().is_empty()) {
                kept.tags &= !TABLE;
            }
        } else if kept.objs.as_ref().is_none_or(|s| s.functions().is_empty()) {
            kept.tags &= !FUNC;
        }
        kept
    }

    /// It with only some kinds left.
    pub fn keep(&self, tags: u16) -> Ty {
        let mut kept = self.clone();
        kept.tags &= tags;
        if !kept.has(NUM) {
            kept.num = NO_NUM;
        }
        if !kept.has(STR) {
            (kept.strs, kept.stems, kept.unsure) = (None, None, false);
        }
        kept.own_thread &= kept.has(THREAD);
        if let (Some(objs), false) = (&self.objs, kept.has(TABLE) && kept.has(FUNC)) {
            let [tables, functions] = objs.halves();
            kept.objs = if kept.has(TABLE) {
                tables
            } else {
                functions.filter(|_| kept.has(FUNC))
            };
        }
        kept
    }

    /// It when a condition on it held, or did not.
    pub fn when(&self, truthy: bool) -> Ty {
        if truthy {
            self.without(NIL | FALSE)
        } else {
            self.keep(NIL | FALSE)
        }
    }

    /// Widens the numbers of a place that keeps growing: a counter goes as far as such steps lead, anything else rests at
    /// a few bounds and then becomes unbounded.
    pub fn widen(&mut self, old: Num) {
        let step = (old.lo - self.num.lo).max(self.num.hi - old.hi);
        let counts = step <= STEP && self.num.is_int();
        self.num.far |= counts;
        let mut still = STILL;
        while still < STILL * step.min(STEP) {
            still *= 2.0;
        }
        let bound = |reached: f64| match counts {
            true => still,
            false => RESTS
                .into_iter()
                .find(|rest| *rest >= reached)
                .unwrap_or(f64::INFINITY),
        };
        let (lo, hi) = (bound(-self.num.lo), bound(self.num.hi));
        if self.num.lo < old.lo {
            self.num.lo = if self.num.lo >= 0.0 { 0.0 } else { -lo };
        }
        if self.num.hi > old.hi {
            self.num.hi = if self.num.hi <= 0.0 { 0.0 } else { hi };
        }
    }
}

/// What the analysis asks of types that large sets are in. The slices that [`Ty::functions`] and its like give of a
/// bitmap must be made first, and are kept.
impl Ty {
    /// A type whose only values are the members of a set.
    pub fn of_set(set: Option<Set>) -> Ty {
        let Some(set) = set else {
            return Ty::BOTTOM;
        };
        let tag = |has: bool, tag| if has { tag } else { 0 };
        Ty {
            tags: tag(set.has_tables(), TABLE) | tag(set.has_functions(), FUNC),
            objs: Some(set),
            ..Ty::BOTTOM
        }
    }

    pub fn count_objects(&self) -> usize {
        self.objs.as_ref().map_or(0, Set::len)
    }

    /// [`Ty::single`] for a type that is likely to have many objects.
    pub fn sole(&self) -> Option<Obj> {
        if self.count_objects() == 1 {
            self.single()
        } else {
            None
        }
    }

    pub fn each_object(&self) -> impl Iterator<Item = Obj> + '_ {
        self.objs.iter().flat_map(Set::iter)
    }

    /// Its functions in order.
    pub fn each_function(&self) -> impl Iterator<Item = Obj> + '_ {
        self.functions_from(FUNCTION)
    }

    /// Library and host functions (`>= BUILTIN`).
    pub fn each_builtin(&self) -> impl Iterator<Item = Obj> + '_ {
        self.functions_from(BUILTIN)
    }

    /// Host functions alone.
    pub fn each_of_host(&self) -> impl Iterator<Item = Obj> + '_ {
        self.functions_from(HOST)
    }

    fn functions_from(&self, least: Obj) -> impl Iterator<Item = Obj> + '_ {
        self.objs
            .iter()
            .flat_map(move |set| set.functions_from(least))
    }

    pub fn has_function(&self, o: Obj) -> bool {
        o >= FUNCTION && self.objs.as_ref().is_some_and(|set| set.contains(o))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loop_without_a_limit_counts_exact_integers_unless_it_starts_too_far_away() {
        let rounds = Num::counted(Num::of(1.0), Num::ANY, Num::of(1.0));
        assert_eq!(rounds, Num::int(1.0, COUNTED));
        assert!((rounds + Num::of(1.0)).is_exact());
        assert!(!Num::counted(Num::of(COUNTED), Num::ANY, Num::of(1.0)).is_int());
    }

    #[test]
    fn a_counter_stays_an_integer_where_doubles_stand_still_and_a_sum_of_large_terms_does_not() {
        for (step, still) in [(1.0, 1.0), (2.0, 2.0), (3.0, 4.0), (STEP, STEP)] {
            let mut counter = Ty::int(0.0, 5.0 + step);
            counter.widen(Num::int(0.0, 5.0));
            assert_eq!((counter.num.lo, counter.num.hi), (0.0, STILL * still));
            assert!(counter.num.is_int());
            assert!(!counter.num.is_exact());
            assert_eq!((counter.num + Num::of(step)).hi, counter.num.hi);
            assert!((counter.num + Num::of(step)).is_int());
            assert!(!(counter.num * Num::of(2.0)).is_int());
        }
        let mut sum = Ty::int(0.0, 4e9);
        for _ in 0..RESTS.len() {
            let old = sum.num;
            sum.num = old + Num::int(0.0, 1e9);
            sum.widen(old);
        }
        assert!(!sum.num.is_int());
    }

    #[test]
    fn products_and_negations_that_can_give_negative_zero_are_no_integers() {
        let some = Num::int(-3.0, 3.0);
        assert!((some * some).neg_zero);
        assert!((-some).neg_zero);
        assert!(!(Num::int(0.0, 3.0) * Num::int(-2.0, 5.0)).is_int());
        assert!((Num::int(1.0, 3.0) * Num::int(-2.0, 5.0)).is_int());
    }

    #[test]
    fn beginnings_that_are_unsure_outlast_any_other_string_in_whatever_order_they_are_joined() {
        let name = |text: &str| Name::from(text.as_bytes());
        let begins = |text: &str| Ty::starting_with(name(text));
        let types = [
            begins("a/").among_others(),
            begins("b/").among_others(),
            begins("sure/"),
            Ty::string(&name("one")),
            Ty::STR,
            Ty::NIL,
        ];
        let expected = Ty::NIL.or(&begins("a/").or(&begins("b/")).among_others());
        assert_eq!(expected.likely_stems().map(<[Name]>::len), Some(2));
        assert_eq!(expected.stems(), None);
        for from in 0..types.len() {
            for step in [1, 5] {
                let order = (0..types.len()).map(|i| &types[(from + i * step) % types.len()]);
                let joined = order.fold(Ty::BOTTOM, |all, ty| all.or(ty));
                assert_eq!(joined, expected, "from {from} by {step}");
                assert!(!joined.clone().join(&expected));
            }
        }
        assert_eq!(begins("sure/").or(&Ty::STR), Ty::STR);
    }

    #[test]
    fn a_loop_that_puts_ever_more_before_a_string_comes_to_an_end() {
        let mut path = Ty::starting_with(Name::from(&b"z"[..])).among_others();
        let grows = |path: &mut Ty| {
            let longer = path.likely_stems().expect("some").iter();
            let longer = longer.map(|stem| Name::from([b"a", &stem[..]].concat()));
            let longer: Vec<Ty> = longer
                .map(|stem| Ty::starting_with(stem).among_others())
                .collect();
            longer.iter().fold(false, |grew, ty| path.join(ty) | grew)
        };
        assert_eq!((0..100).take_while(|_| grows(&mut path)).count(), STEMS - 1);
    }

    #[test]
    fn a_remainder_is_bounded_by_its_divisor() {
        let r = Num::int(-1e15, 1e15).modulo(Num::of(9.0));
        assert_eq!((r.lo, r.hi, r.is_int()), (0.0, 8.0, true));
        assert!(Num::int(0.0, 9.0).modulo(Num::int(0.0, 9.0)).nan);
    }

    #[test]
    fn covers_never_disagrees_with_join_across_lattice_matrix() {
        Set::forget();
        let name = |s: &str| Name::from(s.as_bytes());
        let mut far = Ty::int(0.0, 6.0);
        far.widen(Num::int(0.0, 5.0));
        let own_thread = Ty {
            own_thread: true,
            ..Ty::tags(THREAD)
        };
        let a_str = Ty::string(&name("alpha"));
        let b_str = Ty::string(&name("beta"));
        let ab_str = a_str.clone().or(&b_str);
        let sure_stem = Ty::starting_with(name("mod/"));
        let unsure_stem = sure_stem.clone().among_others();
        let t1 = Ty::obj(1);
        let t2 = Ty::obj(2);
        let f1 = Ty::obj(FUNCTION + 1);
        let t12 = Ty::objs(vec![1, 2]);
        let t12f1 = Ty::objs(vec![1, 2, FUNCTION + 1]);
        let types = [
            Ty::BOTTOM,
            Ty::NIL,
            Ty::bool(true),
            Ty::bool(false),
            Ty::BOOL,
            Ty::num(Num::of(0.0)),
            Ty::num(Num::of(-0.0)),
            Ty::num(Num::of(1.5)),
            Ty::int(0.0, 10.0),
            Ty::int(-5.0, 20.0),
            Ty::num(Num::ANY),
            far,
            a_str.clone(),
            b_str.clone(),
            ab_str.clone(),
            sure_stem.clone(),
            unsure_stem.clone(),
            Ty::STR,
            t1.clone(),
            t2.clone(),
            f1.clone(),
            t12.clone(),
            t12f1.clone(),
            Ty::tags(THREAD),
            own_thread.clone(),
            Ty::NIL.or(&ab_str).or(&t12),
            Ty::STR.or(&Ty::num(Num::ANY)).or(&t12f1),
        ];
        for a in &types {
            for b in &types {
                if a.covers(b) {
                    assert!(
                        !a.clone().join(b),
                        "covers returned true when join changed: a={a:?}, b={b:?}"
                    );
                }
            }
        }
        // Fast-path sanity: common covered relations return true.
        assert!(Ty::BOTTOM.covers(&Ty::BOTTOM));
        assert!(ab_str.covers(&a_str));
        assert!(Ty::STR.covers(&ab_str));
        assert!(Ty::STR.covers(&sure_stem));
        assert!(!Ty::STR.covers(&unsure_stem));
        assert!(t12f1.covers(&t1));
        assert!(t12f1.covers(&t12));
        assert!(!t12.covers(&t12f1));
        assert!(own_thread.covers(&Ty::tags(THREAD)));
        assert!(!Ty::tags(THREAD).covers(&own_thread));
    }
}
