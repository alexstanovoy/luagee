//! Counts, in tests only, the work done where a script chooses how much there is (slots scanned, bytes copied,
//! values moved), at the places that do it: the tests in `work/tests.rs` hold the counts against the fuel paid. Outside
//! tests `visit` does nothing and compiles away.

pub(crate) use luagee_core::work::{Work, WorkSink};

/// Zero-sized work sink forwarding to [`visit`] (compiles away completely outside `#[cfg(test)]`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WorkRecorder;

impl WorkSink for WorkRecorder {
    #[inline(always)]
    fn visit(&mut self, work: Work, units: usize) {
        visit(work, units);
    }
}

/// Records `units` of `work` done.
#[inline(always)]
pub(crate) fn visit(work: Work, units: usize) {
    #[cfg(test)]
    tests::record(work, units);
    #[cfg(not(test))]
    let _ = (work, units);
}

#[cfg(test)]
mod tests;
