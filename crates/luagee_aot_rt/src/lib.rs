//! Runtime and host embedding API for Lua programs compiled ahead of time by `luagee_aot`.
//!
//! Closed-mode programs link this crate with default features (depending only on `luagee_core`). Open-mode programs
//! that load unknown Lua source at run time enable feature `open`, pulling in `luagee_syntax` for single-pass parsing
//! and validation.
#![forbid(unsafe_code)]

pub mod host;
pub mod rt;

/// Compact static exit-frame table for reconstructing a function's evaluator frame on deoptimization.
#[derive(Clone, Copy, Debug)]
pub struct ExitTable {
    /// Varint-encoded frame-slot operations shared across exit sites.
    pub ops: &'static [u8],
    /// Deduplicated constant values referenced by `ops`.
    pub consts: &'static [rt::Value],
}

/// Frame descriptor and non-shadow-stack live values for one deoptimization exit site.
#[derive(Clone, Copy, Debug)]
pub struct ExitFrame<'a> {
    pub table: &'static ExitTable,
    pub start: u32,
    pub end: u32,
    pub extras: &'a [rt::Value],
}

impl ExitTable {
    /// Descriptor for an exit whose live values all live on the shadow stack or in static constants.
    #[inline(always)]
    #[must_use]
    pub const fn get(&'static self, start: u32, end: u32) -> ExitFrame<'static> {
        ExitFrame {
            table: self,
            start,
            end,
            extras: &[],
        }
    }

    /// Descriptor for an exit that also carries non-shadow-stack live values in `extras`.
    #[inline(always)]
    #[must_use]
    pub const fn with<'a>(
        &'static self,
        start: u32,
        end: u32,
        extras: &'a [rt::Value],
    ) -> ExitFrame<'a> {
        ExitFrame {
            table: self,
            start,
            end,
            extras,
        }
    }
}
