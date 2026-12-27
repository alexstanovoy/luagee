//! Leaving compiled code in the middle of a function.
//!
//! What a stranger stored may be what the function did not reckon with, so after each place where one may have run, the
//! function asks whether that is so. If it is, it hands over all it holds, as the evaluator would have it there, and that
//! runs what is left of the function. For whoever called it as compiled code that is no result of the form it knows:
//! it gets something like an error, takes the results from where they wait, and hands over as well, because what called
//! a function that relied on something relied on it, too. Whoever calls through the function's value sees nothing.

use super::Vm;
use super::call::Args;
use super::dynamic::Rest;
use super::error::{Kind, R, Thrown};
use super::value::Value;

impl Vm {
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
