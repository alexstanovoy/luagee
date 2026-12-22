//! A strictly safe, auditable, fast, deterministic, fuel-metered, sandboxed Lua 5.1 + LuaJIT 2.1
//! interpreter in zero-dependency Rust (`#![forbid(unsafe_code)]`).
//!
//! The language targets Lua 5.1 with LuaJIT 2.1 extensions (`goto`, `bit`, `string.buffer`, LuaJIT
//! number syntax and library behavior, plus Lua 5.3 `utf8` and `newproxy`), keeping 5.1 function
//! environments (`setfenv`, `getfenv`, `module`). The host exposes capabilities explicitly through
//! host functions, typed userdata, and a [`Loader`].
//!
//! # The sandbox
//!
//! Scripts are treated as hostile input. Whatever a script does, the host keeps running:
//! - `#![forbid(unsafe_code)]` with zero external runtime dependencies: only this crate and Rust's
//!   standard library execute script code;
//! - every VM instruction, stdlib operation, allocation, compile token, and incremental GC step is
//!   pre-charged in fuel before the work runs; memory is capped by the interpreter's own
//!   platform-independent byte count, never the OS allocator;
//! - crossing fuel ([`Limit::FuelPerCall`], [`Limit::FuelPerTick`]), memory ([`Limit::Memory`]), or
//!   source budgets ([`Limit::ModuleSize`], [`Limit::ScriptsSize`], [`Limit::ModuleCount`]) ends
//!   the call immediately with an uncatchable [`Error::Limit`]: `pcall` and `xpcall` cannot catch
//!   it. The other bounds of [`Limits`] raise catchable Lua errors (every retry still pays fuel):
//!   `"stack overflow"` (`call_depth`), `"C stack overflow"` (200 nested native callbacks/resumes),
//!   `"string length overflow"` (`string_length`), `"pattern too complex"` (`pattern_depth`),
//!   `"chunk has too many syntax levels"` (`syntax_depth`), and
//!   `"function at line N has more than M upvalues"` (`function_upvalues`);
//! - Lua call frames live on the interpreter's heap and all Rust recursion (parser, compiler,
//!   pattern matcher, native reentry) is bounded so default limits stay within a 1 MiB native stack
//!   and a 448 KiB WASI stack;
//! - table keys and interned strings hash with host-keyed SipHash-1-3 so untrusted scripts cannot
//!   trigger hash collisions;
//! - no `io`, `os`, `ffi`, `jit`, `string.dump`, or bytecode loading: `load`, `loadstring`,
//!   `loadfile`, and `dofile` accept source text only, and `debug` exposes only `traceback` and
//!   `getinfo` (source and lines);
//! - `require`, `loadfile`, and `dofile` accept validated [`ModuleName`] identifiers resolved
//!   exclusively through the host's [`Loader`] (or confined `FolderLoader` with default feature
//!   `fs`), never raw filesystem paths;
//! - script errors end the call with [`Error`], never panic the host, and leave the interpreter
//!   usable for the next call.
//!
//! # The dialect
//!
//! Lua 5.1 with LuaJIT 2.1 extensions, verified against LuaJIT 2.1, PUC-Rio Lua 5.1, LuaJIT's
//! test-cleanup suite, Lua 5.1-compatible Luau tests, differential fuzzing, and 17 real-world
//! upstream Lua projects: `0x` hex floats, `0b` binary literals, `inf`/`nan`, `%.14g` formatting,
//! `goto`, `bit`, `string.buffer` (`lj_serialize` wire format without FFI raw pointers), `utf8`,
//! `newproxy`, `string.rep` separator, 64-bit `%d`/`%x`, `table.getn`/`foreach`/`foreachi`/`maxn`/
//! `move`/`new`/`clear`/`nkeys`/`isempty`/`isarray`/`clone`, `package.loaders`, and
//! `coroutine.isyieldable`. Coroutines can yield across Lua metamethods, `pcall`/`xpcall`,
//! `tostring`, `table.foreach`/`foreachi`/`move`/`sort`, and `string.gsub`; host callbacks,
//! finalizers, and other non-resumable boundaries documented in
//! [docs/features.md](https://github.com/alexstanovoy/luagee/blob/main/docs/features.md) require
//! synchronous completion. Weak tables (`__mode`) use deterministic Lua 5.2+ ephemeron semantics
//! for weak keys, and userdata `__gc` finalizers run in reverse creation order under fuel and
//! memory bounds.
//!
//! # Determinism
//!
//! A call's results, output, errors, tracebacks, `%p`/`tostring` identities, insertion-ordered
//! `pairs()`, fuel spent, and memory counted depend strictly on source text, host calls,
//! [`Limits`], [`Keys::random`], and crate version — never on [`Keys::hash`], host addresses,
//! clocks, threads, or allocator behavior. Transcendental math is bit-exact across IEEE 754
//! binary64 platforms (including `wasm32`) under the default [`MathMode::Deterministic`];
//! [`MathMode::Native`] opts into platform libm. See
//! [docs/determinism.md](https://github.com/alexstanovoy/luagee/blob/main/docs/determinism.md) for
//! verified pins and cross-engine checks.
//!
//! # Embedding
//!
//! [`Lua::new`] creates an interpreter with the sandboxed standard library open (`Lua` is `Send`);
//! [`Lua::load`] compiles source, [`Lua::call`] and [`Lua::exec`] run code under call and tick fuel
//! budgets. Route `print` with [`Lua::set_print`] and modules with [`Lua::set_loader`]. For an
//! `mlua`-compatible API see [`luagee_mlua`](https://docs.rs/luagee_mlua); for C hosts see
//! [`luagee_capi`](https://docs.rs/luagee_capi).
//!
//! # Quick start
//!
//! ```
//! use luagee::{Error, Keys, Limits, Lua};
//!
//! // Draw both from the host's entropy: scripts must never learn the hash key.
//! let keys = Keys { hash: [0x1234_5678_9abc_def0, 0x0fed_cba9_8765_4321], random: 42 };
//! let mut lua = Lua::new(Limits::DEFAULT, keys)?;
//! let results = lua.exec(
//!     "squares",
//!     b"local t = {} for i = 1, 3 do t[i] = i * i end return table.concat(t, ' ')",
//! )?;
//! assert_eq!(lua.bytes(results[0]), Some(&b"1 4 9"[..]));
//!
//! // A runaway script runs out of fuel; the interpreter stays usable afterwards.
//! lua.begin_tick();
//! assert!(matches!(lua.exec("loop", b"while true do end"), Err(Error::Limit(_))));
//! # Ok::<(), Error>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[doc(hidden)]
pub mod aot;
#[doc(hidden)]
mod ast;
mod compiler;
mod error;
mod fuel;
mod heap;
mod host;
mod lexer;
mod limits;
mod loader;
mod lua;
mod module_name;
pub mod number;
mod parser;
mod proto;
mod root;
#[doc(hidden)]
mod stdlib;
mod table;
mod table_reads;
mod value;
mod vm;
mod work;

pub use error::{Error, Limit};

/// LuaJIT interpolates variable and callee names as C strings; other bytes remain unchanged.
pub(crate) fn c_string_prefix(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    &bytes[..end]
}

/// A script's bytes as an error message shows them: at most 60 of them, so that no message copies a huge string.
pub(crate) fn shown(bytes: &[u8]) -> String {
    const SHOWN: usize = 60;
    if bytes.len() <= SHOWN {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    format!("{}...", String::from_utf8_lossy(&bytes[..SHOWN]))
}
pub use heap::HostFn;
pub use limits::{Limits, LimitsError, MathMode};
#[cfg(feature = "fs")]
pub use loader::FolderLoader;
pub use loader::{Loader, ModuleSource};
pub use lua::{HostFunction, Keys, Lua};
pub use module_name::{ModuleName, ModuleNameError};
pub use root::RootId;
pub use value::{FuncId, StrId, TableId, ThreadId, UserdataId, Value};
pub use vm::{
    Args, DebugInfo, GcStress, LuaError, PcallOutcome, PrintSink, ResumeOutcome, ThreadStatusKind,
    Thrown, Traceback, Vm,
};

pub use table_reads::{MAX_OBSERVED_TABLES, MissingReadObserver};

const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_send_sync<T: Send + Sync>() {}

    assert_send::<Lua>();
    assert_send::<Vm>();
    assert_send::<PrintSink>();
    assert_send_sync::<Error>();
    assert_send_sync::<Limit>();
    assert_send_sync::<Limits>();
    assert_send_sync::<LimitsError>();
    assert_send_sync::<MathMode>();
    assert_send_sync::<Keys>();
    assert_send_sync::<Value>();
    assert_send_sync::<StrId>();
    assert_send_sync::<TableId>();
    assert_send_sync::<FuncId>();
    assert_send_sync::<UserdataId>();
    assert_send_sync::<ThreadId>();
    assert_send_sync::<RootId>();
    assert_send_sync::<Args>();
    assert_send_sync::<DebugInfo>();
    assert_send_sync::<PcallOutcome>();
    assert_send_sync::<ResumeOutcome>();
    assert_send_sync::<ThreadStatusKind>();
    assert_send_sync::<GcStress>();
    assert_send_sync::<LuaError>();
    assert_send_sync::<Thrown>();
    assert_send_sync::<Traceback>();
    assert_send_sync::<HostFunction>();
    assert_send_sync::<MissingReadObserver>();
    assert_send_sync::<ModuleName>();
    assert_send_sync::<ModuleNameError>();
    assert_send_sync::<ModuleSource<'static>>();
    #[cfg(feature = "fs")]
    assert_send_sync::<FolderLoader>();
};
