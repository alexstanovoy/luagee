//! Lua 5.1 C-API (`cdylib` + `staticlib` + `rlib`) over the `#![forbid(unsafe_code)]` core crate `luagee`.
//!
//! All `unsafe` FFI code is strictly isolated in this crate; `luagee` itself remains 100% safe Rust with zero
//! dependencies. Defaults to [`luagee::MathMode::Deterministic`] and preserves `luagee`'s sandbox, fuel metering,
//! memory accounting, and deterministic iteration guarantees.

#![allow(
    non_camel_case_types,
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::too_many_lines
)]

mod api;
mod auxlib;
mod ext;
mod fmt;
mod state;
mod types;

pub use api::*;
pub use auxlib::*;
pub use ext::*;
pub use fmt::{lua_pushfstring, luaL_error};
pub use types::*;
