//! Leaving compiled code in the middle of a function.
//!
//! What a stranger stored may be what the function did not reckon with, so after each place where one may have run, the
//! function asks whether that is so. If it is, it hands over all it holds, as the evaluator would have it there, and that
//! runs what is left of the function. For whoever called it as compiled code that is no result of the form it knows:
//! it gets something like an error, takes the results from where they wait, and hands over as well, because what called
//! a function that relied on something relied on it, too. Whoever calls through the function's value sees nothing.

use crate::ExitFrame;

use super::call::Args;
use super::dynamic::Rest;
use super::error::{Kind, R, Site, Thrown};
use super::value::{FALSE, NIL, TRUE, Value};
use super::{CALL, Vm};

const NO_ARGS: Args = Args { base: 0, n: 0 };
/// Inline staging buffer size for reconstructing compacted exit frames before writing to `Vm::stack`.
const INLINE_FRAME_CAP: usize = 64;

#[inline(always)]
fn extra_or_empty(extra: Option<Args>) -> Args {
    extra.unwrap_or(NO_ARGS)
}

#[inline]
fn decode_varint(ops: &[u8], cursor: &mut usize) -> u32 {
    let (mut val, mut shift) = (0u32, 0u32);
    loop {
        let byte = ops[*cursor];
        *cursor += 1;
        val |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return val;
        }
        shift += 7;
    }
}

#[inline]
fn decode_slot(
    vm: &Vm,
    fp: usize,
    consts: &[Value],
    extras: &[Value],
    extra_i: &mut usize,
    op: u32,
) -> Value {
    match op {
        0 => NIL,
        1 => {
            let v = extras[*extra_i];
            *extra_i += 1;
            v
        }
        2 => FALSE,
        3 => TRUE,
        n if n & 1 == 0 => {
            debug_assert!(
                fp != usize::MAX,
                "shadow-stack exit op requires a framed function"
            );
            vm.stack[fp + ((n - 4) >> 1) as usize]
        }
        n => consts[((n - 5) >> 1) as usize],
    }
}

impl Vm {
    #[inline(always)]
    fn leave_home(&self, home: usize) -> usize {
        if home == usize::MAX { self.top } else { home }
    }

    /// Reconstructs a compacted exit frame from `frame` and hands it over to the evaluator.
    #[cold]
    #[inline(never)]
    fn hand_over_frame(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: R<Args>,
    ) -> R<Rest> {
        let base_home = self.leave_home(home);
        let given = match given {
            Ok(given) => given,
            Err(thrown) => {
                self.top = base_home;
                return Err(thrown);
            }
        };
        let ops = &frame.table.ops[frame.start as usize..frame.end as usize];
        let consts = frame.table.consts;
        let (mut cursor, mut extra_i) = (0usize, 0usize);
        let mut inline_buf = [NIL; INLINE_FRAME_CAP];
        let mut len = 0usize;
        while cursor < ops.len() && len < INLINE_FRAME_CAP {
            let op = decode_varint(ops, &mut cursor);
            inline_buf[len] = decode_slot(self, home, consts, frame.extras, &mut extra_i, op);
            len += 1;
        }
        if cursor == ops.len() {
            debug_assert_eq!(extra_i, frame.extras.len());
            self.top = base_home;
            return self.hand_over(at, extra_or_empty(extra), &inline_buf[..len], Ok(given));
        }
        let mut spill_buf = Vec::with_capacity(len + (ops.len() - cursor));
        spill_buf.extend_from_slice(&inline_buf[..len]);
        while cursor < ops.len() {
            let op = decode_varint(ops, &mut cursor);
            spill_buf.push(decode_slot(
                self,
                home,
                consts,
                frame.extras,
                &mut extra_i,
                op,
            ));
        }
        debug_assert_eq!(extra_i, frame.extras.len());
        self.top = base_home;
        self.hand_over(at, extra_or_empty(extra), &spill_buf, Ok(given))
    }

    #[cold]
    #[inline(never)]
    fn leave_frame(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: R<Args>,
    ) -> Thrown {
        let base_home = self.leave_home(home);
        let rest = self.hand_over_frame(at, extra, home, frame, given);
        let done = rest.and_then(|rest| match self.x.program.loading {
            Some(loading) => (loading.go_on)(self, rest),
            None => unreachable!("only a program that loads code is left"),
        });
        self.end_left(base_home, done)
    }

    /// Calls what may be anybody's function from a traced non-tail site.
    #[inline(never)]
    pub fn call_at(&mut self, f: Value, a: Args, d: u64, site: &Site) -> R<usize> {
        self.trace_call(f, site);
        self.set_depth(d);
        let n = self.call_any(f, a).map_err(|e| self.at(e, site))?;
        self.trace_return();
        Ok(n)
    }

    /// Calls what may be anybody's function with up to three arguments for its first result.
    #[inline(never)]
    pub fn quick_at(
        &mut self,
        f: Value,
        [x, y, z]: [Value; 3],
        n: u32,
        d: u64,
        site: &Site,
    ) -> R<Value> {
        self.trace_call(f, site);
        self.set_depth(d);
        let given = self
            .quick_any(f, x, y, z, n)
            .map_err(|e| self.at(e, site))?;
        self.trace_return();
        Ok(given)
    }

    /// Reads a value's own entry under `key` after recording `d` before a slower metamethod lookup.
    #[inline(never)]
    pub fn get_at(&mut self, o: Value, key: Value, d: u64) -> Value {
        self.set_depth(d);
        if o.is_table() { self.get(o, key) } else { NIL }
    }

    /// Resolves a failed or left direct call: takes its results if it left, else notes its depth and locates its error.
    #[cold]
    #[inline(never)]
    pub fn leave_err(&mut self, e: Thrown, d: u64, site: &Site) -> R<Args> {
        self.note_err_depth(d + CALL as u64);
        self.given(e).map_err(|e| self.at(e, site))
    }

    /// [`Vm::leave`] after an operation that produced no values.
    #[cold]
    #[inline(never)]
    pub fn leave_none(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
    ) -> Thrown {
        self.leave_frame(at, extra, home, frame, Ok(NO_ARGS))
    }

    /// [`Vm::leave`] with the single value an operation produced.
    #[cold]
    #[inline(never)]
    pub fn leave_one(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: Value,
    ) -> Thrown {
        let given = self.args(&[given]);
        self.leave_frame(at, extra, home, frame, given)
    }

    /// [`Vm::leave`] with a list of values an operation produced.
    #[cold]
    #[inline(never)]
    pub fn leave_many(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: &[Value],
    ) -> Thrown {
        let given = self.args(given);
        self.leave_frame(at, extra, home, frame, given)
    }

    /// [`Vm::leave`] with all results already on the stack at `given`.
    #[cold]
    #[inline(never)]
    pub fn leave_all(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: Args,
    ) -> Thrown {
        self.leave_frame(at, extra, home, frame, Ok(given))
    }

    /// [`Vm::leave`] with the outcome of a direct call, popping its trace frame when it did not fail.
    #[cold]
    #[inline(never)]
    pub fn leave_given(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: R<Args>,
        traced: bool,
    ) -> Thrown {
        if traced {
            self.trace_given(&given);
        }
        self.leave_frame(at, extra, home, frame, given)
    }

    /// [`Vm::leave`] after a direct stack-returning call whose outcome is `given.0` at `given.1`.
    #[cold]
    #[inline(never)]
    pub fn leave_stack(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        (outcome, base): (R<usize>, usize),
        (site, traced): (&Site, bool),
    ) -> Thrown {
        let given = match outcome {
            Ok(n) => Ok(Args { base, n }),
            Err(e) => self.leave_err(e, at.2, site),
        };
        self.leave_given(at, extra, home, frame, given, traced)
    }

    /// [`Vm::hand_over`] after an operation that produced no values.
    #[cold]
    #[inline(never)]
    pub fn hand_over_none(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
    ) -> R<Rest> {
        self.hand_over_frame(at, extra, home, frame, Ok(NO_ARGS))
    }

    /// [`Vm::hand_over`] with the single value an operation produced.
    #[cold]
    #[inline(never)]
    pub fn hand_over_one(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: Value,
    ) -> R<Rest> {
        let given = self.args(&[given]);
        self.hand_over_frame(at, extra, home, frame, given)
    }

    /// [`Vm::hand_over`] with a list of values an operation produced.
    #[cold]
    #[inline(never)]
    pub fn hand_over_many(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: &[Value],
    ) -> R<Rest> {
        let given = self.args(given);
        self.hand_over_frame(at, extra, home, frame, given)
    }

    /// [`Vm::hand_over`] with all results already on the stack at `given`.
    #[cold]
    #[inline(never)]
    pub fn hand_over_all(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: Args,
    ) -> R<Rest> {
        self.hand_over_frame(at, extra, home, frame, Ok(given))
    }

    /// [`Vm::hand_over`] with the outcome of a direct call, popping its trace frame when it did not fail.
    #[cold]
    #[inline(never)]
    pub fn hand_over_given(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        given: R<Args>,
        traced: bool,
    ) -> R<Rest> {
        if traced {
            self.trace_given(&given);
        }
        self.hand_over_frame(at, extra, home, frame, given)
    }

    /// [`Vm::hand_over`] after a direct stack-returning call whose outcome is `given.0` at `given.1`.
    #[cold]
    #[inline(never)]
    pub fn hand_over_stack(
        &mut self,
        at: (u32, u32, u64),
        extra: Option<Args>,
        home: usize,
        frame: ExitFrame<'_>,
        (outcome, base): (R<usize>, usize),
        (site, traced): (&Site, bool),
    ) -> R<Rest> {
        let given = match outcome {
            Ok(n) => Ok(Args { base, n }),
            Err(e) => self.leave_err(e, at.2, site),
        };
        self.hand_over_given(at, extra, home, frame, given, traced)
    }

    /// Leaves a function at an instruction of its unit. `frame` is what it holds, `given` what the call before that
    /// instruction gave, or its error.
    #[cold]
    #[inline(never)]
    pub fn leave(
        &mut self,
        (function, at, depth): (u32, u32, u64),
        extra: Args,
        frame: &[Value],
        given: R<Args>,
    ) -> Thrown {
        let home = self.top;
        let rest = self.hand_over((function, at, depth), extra, frame, given);
        let done = rest.and_then(|rest| match self.x.program.loading {
            Some(loading) => (loading.go_on)(self, rest),
            None => unreachable!("only a program that loads code is left"),
        });
        self.end_left(home, done)
    }

    /// Lays out what the function holds for the evaluator.
    #[cold]
    #[inline(never)]
    pub fn hand_over(
        &mut self,
        (function, at, depth): (u32, u32, u64),
        extra: Args,
        frame: &[Value],
        given: R<Args>,
    ) -> R<Rest> {
        let given = given?;
        let base = self.top;
        let first = base + frame.len();
        let end = first + given.n;
        if end + super::MARGIN > self.stack.len() {
            self.stretch(end)?;
        }
        // The results may lie where the function's values go.
        self.stack
            .copy_within(given.base..given.base + given.n, first);
        self.stack[base..first].copy_from_slice(frame);
        self.top = end;
        Ok(Rest {
            function,
            at,
            base,
            given: given.n,
            extra,
            depth,
        })
    }

    /// What compiled code that called the function gets.
    pub(super) fn end_left(&mut self, home: usize, done: R<usize>) -> Thrown {
        self.top = home;
        match done {
            Ok(n) => {
                self.x.given = Args { base: home, n };
                self.thrown(Kind::Left)
            }
            Err(thrown) => thrown,
        }
    }

    /// The results of a call whose function was left; else its error.
    pub fn given(&mut self, thrown: Thrown) -> R<Args> {
        if self.x.thrown != Kind::Left {
            return Err(thrown);
        }
        // The next error may be one that says nothing.
        self.x.thrown = Kind::Overflow;
        Ok(self.x.given)
    }

    /// The same for a function called through its value: the results go where its arguments were.
    #[cold]
    pub fn gave(&mut self, thrown: Thrown, a: Args) -> R<usize> {
        let given = self.given(thrown)?;
        let end = a.base + given.n;
        if end + super::MARGIN > self.stack.len() {
            self.stretch(end)?;
        }
        self.stack
            .copy_within(given.base..given.base + given.n, a.base);
        Ok(given.n)
    }

    /// The first of them.
    #[cold]
    pub fn gave_one(&mut self, thrown: Thrown) -> R<Value> {
        let given = self.given(thrown)?;
        Ok(self.result(given, given.n))
    }
}
