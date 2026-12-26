//! Zero-cost work-accounting hooks used by fuel-proportionality audits in `luagee`'s test suite.

/// A kind of work measured against fuel spent in proportionality tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// Table slots looked at.
    Slots,
    /// Bytes copied or hashed.
    Bytes,
    /// Values the collector looks at.
    Collector,
    /// Work paid one fuel a unit.
    Steps,
    /// Name lookups the compiler makes.
    Names,
    /// Cells a closure copies into its upvalues.
    Cells,
}

/// Sink for recording work units; compiles away completely when implemented by a no-op zero-sized type.
pub trait WorkSink {
    /// Records `units` of `work`.
    fn visit(&mut self, work: Work, units: usize);
}

/// No-op zero-sized work sink used in production and AOT paths.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoWork;

impl WorkSink for NoWork {
    #[inline(always)]
    fn visit(&mut self, _work: Work, _units: usize) {}
}

impl<W: WorkSink + ?Sized> WorkSink for &mut W {
    #[inline(always)]
    fn visit(&mut self, work: Work, units: usize) {
        (**self).visit(work, units);
    }
}
