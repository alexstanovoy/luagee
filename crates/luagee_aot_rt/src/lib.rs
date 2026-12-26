//! Runtime and host embedding API for Lua programs compiled ahead of time by `luagee_aot`.
//!
//! Closed-mode programs link this crate with default features (depending only on `luagee_core`). Open-mode programs
//! that load unknown Lua source at run time enable feature `open`, pulling in `luagee_syntax` for single-pass parsing
//! and validation.
#![forbid(unsafe_code)]

pub mod host;
pub mod rt;
