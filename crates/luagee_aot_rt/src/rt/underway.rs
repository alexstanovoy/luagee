//! What the calls under way have the state hold until they end: how deep they nest, the record of them, who vouches for
//! whom, the memory in passing. Each puts its part back when it ends, be it with an error. A panic of the host's code
//! ends them all before they can: for whoever catches it that is put back here, and where it cannot be, the state retires.

use super::Vm;
use super::call::{Said, Trust};

/// What is under way at some point. By default that is nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Underway {
    depth: u32,
    stack_depth: u32,
    c_depth: u32,
    /// How many calls the record has, and in how many of them `xpcall` waits for a handler that asks for it.
    calls: usize,
    xpcall_depth: u32,
    /// The running coroutine, and how many resume one another.
    current: u32,
    nesting: u32,
    trust: Trust,
    /// What is said of the next call.
    maker: u32,
    told: u32,
    vouched: u32,
    passing: isize,
}

impl Underway {
    /// How many calls the record had.
    pub(crate) fn calls(&self) -> usize {
        self.calls
    }

    /// The same without what was said of a next call: there is none.
    pub(crate) fn unvouched(self) -> Underway {
        Underway {
            trust: Trust::None,
            maker: 0,
            told: 0,
            vouched: 0,
            ..self
        }
    }
}

impl Vm {
    pub(crate) fn underway(&self) -> Underway {
        let x = &self.x;
        Underway {
            depth: self.depth,
            stack_depth: self.stack_depth,
            c_depth: x.c_depth,
            calls: self.trace_depth(),
            xpcall_depth: x.trace.xpcall_depth,
            current: x.current,
            nesting: x.nesting,
            trust: x.trust,
            maker: x.maker,
            told: x.told,
            vouched: x.vouched,
            passing: x.account.passing,
        }
    }

    /// Whether no call is under way, nor has left anything behind. What is said of the next one says nothing of others,
    /// and the depths are set before it.
    pub(crate) fn is_idle(&self) -> bool {
        let found = self.underway();
        let idle = Underway {
            depth: found.depth,
            stack_depth: found.stack_depth,
            maker: found.maker,
            told: found.told,
            vouched: found.vouched,
            ..Underway::default()
        };
        found == idle && self.x.hosting == 0 && self.x.finalizing == 0
    }

    /// Ends the calls made since, which a panic has cut short.
    #[cold]
    pub(crate) fn abandon(&mut self, since: &Underway) {
        let elsewhere = (self.x.current, self.x.nesting) != (since.current, since.nesting);
        self.x.retired |= elsewhere || self.is_torn();
        self.depth = since.depth;
        self.stack_depth = since.stack_depth;
        self.trace_cut(since.calls);
        // The texts that were being put together went with the calls.
        self.pass(since.passing - self.x.account.passing);
        let x = &mut self.x;
        x.c_depth = since.c_depth;
        x.trace.xpcall_depth = since.xpcall_depth;
        (x.trust, x.maker, x.told) = (since.trust, since.maker, since.told);
        x.said = Said::Nothing;
        // The one call of a function that runs once may have been among them: there is no other.
        if x.vouched != since.vouched {
            x.vouched = 0;
        }
    }

    /// Whether a panic came where nobody can put things back: in a collection, or in the host's observer of reads, which
    /// loops call that hold the items of their tables in variables.
    fn is_torn(&self) -> bool {
        let reads = self.x.table_reads.as_ref();
        self.x.collecting || reads.is_some_and(|reads| reads.is_reporting())
    }
}
