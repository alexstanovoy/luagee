//! Foundational types shared by the `luagee` interpreter, `luagee_syntax`, `luagee_aot_rt`, and `luagee_aot`:
//! sandbox limits, errors, keys and PRNG, deterministic IEEE-754 binary64 numbers, module names, loaders,
//! fuel accounting, pattern matching, string formatting, UTF-8 helpers, and the binary serialization wire format.
#![forbid(unsafe_code)]

pub mod base;
pub mod bit;
pub mod buffer;
pub mod debug;
pub mod error;
pub mod format;
pub mod fuel;
pub mod limits;
pub mod loader;
pub mod math;
pub mod module_name;
pub mod number;
pub mod pattern;
pub mod random;
pub mod string;
pub mod table;
pub mod utf8;
pub mod wire;
pub mod work;

pub use error::{Error, Limit, RETIRED_MESSAGE};
pub use fuel::Fuel;
pub use limits::{Limits, LimitsError, MathMode};
#[cfg(feature = "fs")]
pub use loader::FolderLoader;
pub use loader::{Loader, ModuleSource};
pub use module_name::{ModuleName, ModuleNameError, chunk_id, module_name, shown};
pub use random::{Keys, Random};

/// LuaJIT interpolates variable and callee names as C strings; other bytes remain unchanged.
#[must_use]
pub fn c_string_prefix(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    &bytes[..end]
}
