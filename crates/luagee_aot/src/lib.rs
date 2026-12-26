//! Ahead-of-time compilation of Lua 5.1 / LuaJIT-dialect programs to safe Rust.
//!
//! [`compile`] turns a program (a main chunk and every module it can load) into the source of one Rust module, and
//! [`rt`] is what that module runs on. There is no interpreter behind it: code a program could only learn at run time
//! is a compile error that names the file, line and expression.
//!
//! The compiler, the runtime and every line of generated code are under `#![forbid(unsafe_code)]`.
#![forbid(unsafe_code)]

#[cfg(feature = "compiler")]
pub mod compile;
pub use luagee_aot_rt::{host, rt};
