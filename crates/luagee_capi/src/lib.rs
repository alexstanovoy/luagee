//! Lua 5.1 C-API (`cdylib` + `staticlib` + `rlib`, 126 exported C symbols) over the
//! `#![forbid(unsafe_code)]`, zero-dependency, sandboxed, deterministic `luagee` interpreter.
//!
//! All `unsafe` FFI code is isolated strictly inside this crate; `luagee` itself stays 100% safe
//! Rust with zero external dependencies. Headers (`lua.h`, `lauxlib.h`, `lualib.h`, `luaconf.h`,
//! `luagee_capi.h`) compile under strict C89, error propagation uses `extern "C-unwind"` instead
//! of `longjmp` over Rust frames, and states default to [`luagee::Limits::DEFAULT`] and
//! [`luagee::MathMode::Deterministic`]. `luaL_openlibs` opens the sandboxed libraries (`base`,
//! `coroutine`, `package`, `table`, `string`, `math`, `debug`, `bit`, `utf8`) without `io` or `os`.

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
