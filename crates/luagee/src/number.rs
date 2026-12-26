//! Lua's numbers: IEEE-754 doubles, re-exported from `luagee_core::number`.

pub use luagee_core::number::*;

#[cfg(test)]
#[path = "number/tests_lua.rs"]
mod tests;
