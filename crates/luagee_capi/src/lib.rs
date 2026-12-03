//! Lua 5.1 C-API (`cdylib` + `staticlib` + `rlib`, 126 exported C symbols) over the
//! `#![forbid(unsafe_code)]`, zero-dependency, sandboxed, deterministic `luagee` interpreter.
//!
//! All `unsafe` FFI code is isolated strictly inside this crate; `luagee` itself stays 100% safe
//! Rust with zero external dependencies. Public C headers (`lua.h`, `lauxlib.h`, `lualib.h`,
//! `luaconf.h`, `luagee_capi.h`) compile under strict C89, error propagation uses
//! `extern "C-unwind"` instead of `longjmp` over Rust frames, and states default to
//! [`luagee::Limits::DEFAULT`] and [`luagee::MathMode::Deterministic`]. [`luaL_openlibs`] opens
//! the sandboxed libraries (`base`, `coroutine`, `package`, `table`, `string`, `math`, `debug`,
//! `bit`, `utf8`) without `io` or `os`.
//!
//! # Example
//!
//! ```
//! use luagee_capi::{
//!     LUA_OK, luaL_loadstring, luaL_newstate, luaL_openlibs, lua_close, lua_pcall, lua_tonumber,
//! };
//!
//! unsafe {
//!     let l = luaL_newstate();
//!     assert!(!l.is_null());
//!     luaL_openlibs(l);
//!     assert_eq!(luaL_loadstring(l, c"return 20 + 22".as_ptr()), LUA_OK);
//!     assert_eq!(lua_pcall(l, 0, 1, 0), LUA_OK);
//!     assert_eq!(lua_tonumber(l, -1), 42.0);
//!     lua_close(l);
//! }
//! ```

#![allow(non_camel_case_types, non_snake_case, clippy::too_many_lines)]
#![warn(missing_docs)]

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
