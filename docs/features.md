# Features, Limitations, and Non-Goals

What `luagee` supports today, what it does not support, what it deliberately excludes forever, and where its behavior differs from reference LuaJIT 2.1 and PUC-Rio Lua 5.1.5. For determinism guarantees and cross-engine verification, see [determinism.md](determinism.md). For fuel and memory accounting, see [fuel.md](fuel.md).

## What is supported

### Language dialect (Lua 5.1 + LuaJIT 2.1 extensions)

- **Core Lua 5.1**: full Lua 5.1 syntax and semantics, lexical closures, varargs (`...`), tail calls, multiple returns, all metamethods, function environments (`setfenv`, `getfenv`, `module`, `package.seeall`), and Lua 5.1's binary64 number model.
- **LuaJIT 2.1 extensions**: `goto` and labels (LuaJIT scoping rules), `bit` library (`tobit`, `tohex`, `bnot`, `band`, `bor`, `bxor`, `lshift`, `rshift`, `arshift`, `rol`, `ror`, `bswap`), `string.buffer` (`require("string.buffer")` with exact LuaJIT 2.1 `lj_serialize` wire format for pure-Lua values), Lua 5.3 `utf8` library, `newproxy`, `0x` hexadecimal floats, `0b` binary literals, `\x`, `\z`, and `\u{...}` string escapes.
- **Standard library coverage**: `base`, `table` (including `getn`, `foreach`, `foreachi`, `maxn`, `move`, plus `table.new`, `table.clear`, `table.nkeys`, `table.isempty`, `table.isarray`, `table.clone` via `require`), `string` (including `string.rep` with separator, 64-bit `%d`/`%x`, LuaJIT `nan` formatting and repeated flags), `math` (including deterministic IEEE-754 transcendentals and seeded `xoshiro256**` PRNG), `coroutine` (including `coroutine.isyieldable`), `package` (host-routed `require`), `bit`, `utf8`, `string.buffer`, and sandboxed `debug.traceback` / `debug.getinfo`.
- **LuaJIT-matched diagnostics**: error messages include variable and field names (`attempt to call global 'f' (a nil value)`), caller-visible library names, and LuaJIT tail-call error locations.

### Runtime, GC, and coroutines

- **Ephemeron weak tables and `__gc` finalizers**: `__mode = "k"`, `"v"`, and `"kv"` tables with Lua 5.2+ ephemeron convergence for weak-key tables (unrooted `a[t] = t` cycles are collected cleanly), plus userdata `__gc` finalizers executed in reverse creation order under active resource bounds.
- **Resumable coroutines**: coroutines yield cleanly across all VM metamethods, `pcall`, `xpcall`, `tostring`, `table.foreach`, `table.foreachi`, `table.move`, `table.sort` comparators (including `__lt`), and `string.gsub` replacement callbacks and tables via heap-allocated VM continuation frames with zero native stack growth.
- **Deterministic incremental GC**: live-object-paced incremental collector that is deterministic across platforms, hash seeds, and `GcStress` modes.

### Determinism, containment, and portability

- **Bit-exact cross-platform determinism**: `MathMode::Deterministic` (default) uses portable IEEE-754 binary64 transcendentals without platform `libm` or FMA drift (opt into platform `libm` with `MathMode::Native`). Table `pairs()` follows insertion order independent of hash keys, `tostring`/`%p` format typed arena handles instead of memory addresses, and `math.random` uses host-seeded `xoshiro256**`.
- **Hostile-input containment (`11/11`)**: pre-charged fuel per VM instruction, stdlib operation, allocation, compile token, and GC step; interpreter-tracked heap cap; uncatchable `Error::Limit` on fuel/memory/source exhaustion; catchable Lua errors on call depth, syntax/pattern recursion, and string length; host-keyed SipHash-1-3 hash-flood defense; validated `ModuleName` routing through the host's `Loader` (or confined `FolderLoader` under default feature `fs`).
- **Safety and footprint**: `#![forbid(unsafe_code)]` core VM (~32k LoC) with zero runtime dependencies.
- **Targets and interfaces**: native (`Send`) + `wasm32-unknown-unknown` + `wasm32-wasip1`, exposed through native Rust (`luagee`), `mlua`-compatible Rust (`luagee_mlua`), and Lua 5.1 C API (`luagee_capi`, 126 exported symbols, strict C89 headers).

## What is not supported

These features are absent from `luagee` today (either outside the Lua 5.1 + LuaJIT 2.1 target dialect or not implemented):

- **Lua 5.2 / 5.3 / 5.4 / 5.5 syntax and types**: no `_ENV`, no separate 64-bit `integer` number subtype, no floor division (`//`), no bitwise operators (`&`, `|`, `~`, `<<`, `>>`), no `<const>` or `<close>` attributes / `__close`, no `table.pack` / `table.unpack` / `__pairs` / `__ipairs` / `__len` on tables, no `string.pack` / `string.unpack` / `string.packsize`, and no `math.type` / `math.tointeger`.
- **Recent LuaJIT 2.2+ and Luau extensions**: no `!=`, `+=`, `continue`, or gradual type annotations.
- **Built-in VM checkpointing / save-state serialization**: there is no built-in serializer for snapshotting and restoring live VM state (stacks, closures, coroutines).
- **Rust `async` suspension across host callbacks**: Lua coroutines yield across Lua frames and supported stdlib callbacks, but host Rust callbacks, C-API callbacks, `__gc` finalizers, `xpcall` error handlers, `load` readers, `print`, `string.format`, and `string.buffer` `put` are non-resumable boundaries and reject yields cleanly.
- **Full `debug` library introspection**: only `debug.traceback` and `debug.getinfo` are exposed; `debug.setlocal`, `debug.setupvalue`, `debug.sethook`, `debug.setmetatable`, `debug.getregistry`, and `debug.debug` are omitted to preserve sandbox isolation.
- **Raw-pointer `string.buffer` FFI methods**: `string.buffer` implements the pure-Lua serialization and buffer API (`encode`, `decode`, `put`, `get`, `reset`, `skip`, `tostring`, etc.) without FFI raw-pointer methods (`ref`, `reserve`, `commit`, `putcdata`).

## What will not be added

These are explicit architectural non-goals that conflict with `luagee`'s safety, auditability, determinism, or containment guarantees:

- **Code generation at run time (a JIT)**: `luagee` stays a pure bytecode interpreter so execution remains `#![forbid(unsafe_code)]`, auditable, deterministic, and portable to `wasm32-unknown-unknown`. Programs known when a host is built can be compiled ahead of time to safe Rust by a separate crate, [`luagee_aot`](../crates/luagee_aot/README.md), which contains no interpreter and gives up the sandbox's memory limit.
- **`unsafe` code or external runtime dependencies in core `luagee`**: `crates/luagee` keeps `#![forbid(unsafe_code)]` and zero runtime crates permanently (`unsafe` FFI stays strictly isolated inside `luagee_capi`).
- **Ambient OS authority (`io`, `os`, `ffi`)**: no filesystem, clock, environment, process, network, or FFI access will be added to the core interpreter. Hosts that need capability-scoped functionality expose explicit, fuel-charged Rust or C callbacks.
- **Precompiled bytecode loading and `string.dump`**: `load` and `loadstring` compile Lua source text only; binary bytecode chunks and `string.dump` are permanently refused to keep the bytecode verifier surface closed.
- **Script-controlled GC disabling**: `collectgarbage("stop")`, `"step"`, and tuning options remain no-ops so untrusted scripts cannot disable collection or trigger memory exhaustion.

## Known behavioral differences from LuaJIT

The conformance corpus (`crates/luagee/tests/conformance`) and four vendored upstream suites (PUC-Rio Lua 5.1, LuaJIT `test-cleanup`, Lua 5.1-compatible Luau scripts, Valkey `scripting.tcl`), plus `bevy_mod_scripting` and 15 extended real-world suites in [determinism.md](determinism.md), verify byte-exact parity against LuaJIT 2.1 `-joff` except for the intentional differences below (`skips.txt` records every skipped upstream test with its reason):

- **Weak-key ephemeron collection**: weak-key tables (`__mode = "k"`) use Lua 5.2+ ephemeron semantics rather than Lua 5.1 / LuaJIT reachability, so unrooted key-value cycles (`a[t] = t`) are collected instead of leaking. Primitives and interned strings have value semantics and are never collected.
- **Resumable `table.sort` and `string.gsub`**: coroutines may yield inside `table.sort` comparators (and `__lt` under default sort) and `string.gsub` replacement callbacks/tables.
- **Bounded native recursion**: native-to-Lua reentry (nested coroutine resumes, host Rust/C callbacks, `load`, `string.format`, `__gc` finalizers) stops at 200 levels ("C stack overflow"), matching Lua 5.1. Lua metamethods, `pcall`/`xpcall`, and resumable stdlib callbacks run as heap-allocated VM frames bounded by `Limits::call_depth` with zero native stack growth.
- **Bounded allocations and formatting**: operations that would allocate without bound in LuaJIT (such as a multi-gigabyte `string.rep`) fail cleanly at `Limits::string_length` or `Limits::memory`. `string.format` accepts repeated flags as in LuaJIT (bounded by string length and pre-charged fuel), while width and precision consume at most two decimal digits (maximum width 99).
- **Collector accounting**: `collectgarbage("count")` and `gcinfo` report storage the interpreter retains for reuse, so they do not immediately fall back the way LuaJIT's allocator count does after freeing garbage.
- **`load` reader and compile-time checks**: `load(reader)` reads its reader to completion (charging fuel and `module_size` per piece) before compiling, so a syntax error later in the source does not stop reading early. Function local (200) and upvalue (`Limits::function_upvalues`, default 60, max 255) limits are checked after parsing the chunk, so a subsequent syntax error is reported first.
- **Tracebacks and `xpcall` stack overflow**: `debug.traceback` and `error` levels inspect Lua frames only (no `[C]` frames). A Lua `xpcall` message handler cannot run after a stack overflow, returning `"error in error handling"`.
- **Table length border with holes**: `#t` on a sparse table with holes returns a valid Lua border, though not always the exact border LuaJIT selects.
- **Embedded NUL bytes in `coroutine.wrap`**: `coroutine.wrap` preserves embedded NUL bytes and prefixes numeric error objects with caller position as in PUC Lua 5.1 (LuaJIT formats wrapped error strings via C strings and truncates at the first NUL byte).
