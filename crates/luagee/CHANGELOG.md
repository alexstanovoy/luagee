# Changelog

## 1.0.1

- **Safe pure-Rust VM & table layout optimizations (`perf-1`, `#![forbid(unsafe_code)]`).**
  - Compact 4-byte `Op` bytecode encoding and 16-byte `FieldSite` dispatch (`ProtoPool` split from `Heap`, fixed `RunCache` `native_depth` guard).
  - Compact single-`Vec` chained table storage with negative metamethod cache (`tmcache`), 4-entry polymorphic inline caches, 2-hop `__index` inline caching, and `Op::DupTable` record templates.
  - Inlined `bit.*`, `string.byte`/`len`, and `math.*` hot-loop fast paths, plus `copy_within` array shifts for `table.insert` / `table.remove`.
  - Isolated CCD1 speedups vs `1.0.0`: **x1.30** geometric mean on AWFY (14), **x1.16** on Luau `tests/`+`gc/` (33), **x1.33** on Luau `micro_tests/` (42), and **x1.05** on `luagee`'s micro suite (20), with 100% bit-identical stdout SHA-256 and dual-hash-seed determinism (`89/89` workloads).
- **Accounting note.** Compact table storage and `Op::DupTable` slightly lower fuel and tracked-memory counts on table-heavy workloads; corpus and extended-suite pins have been updated accordingly.
- **Benchmark suites & docs.** Wired the AWFY (14) and Luau (33 + 42) multi-engine benchmark suites into `tools/bench/bench.py` and updated `README.md` / `docs/benchmarks.md` across all 4 suites (98 workloads × 22 configurations).

## 1.0.0

- **Deterministic math by default.** `MathMode::Deterministic` is now the default in `Limits::DEFAULT` so transcendental math is bit-exact across IEEE 754 binary64 platforms unless a host opts into `MathMode::Native`.
- **New embedding crates.** Added `luagee_mlua` (`#![forbid(unsafe_code)]`, `Send + Sync`, `mlua`-compatible Rust facade) and `luagee_capi` (Lua 5.1 C-API `cdylib` + `staticlib`, 126 exported symbols, strict C89 headers, `extern "C-unwind"` error model).
- **Dialect & GC capabilities.** Added `string.buffer` (LuaJIT 2.1 `lj_serialize` wire format without FFI raw pointers), Lua 5.3 `utf8`, `table.nkeys`/`isempty`/`isarray`/`clone`, `newproxy`, `loadfile`, deterministic weak tables (`__mode = "k"`, `"v"`, `"kv"`) with Lua 5.2+ ephemeron semantics, reverse-creation-order userdata `__gc` finalizers, and coroutine yielding across `table.sort` and `string.gsub`.
- **Pure-Rust VM, table, closure, pattern, and GC performance.** Added sparse leading-nil array demotion, single-probe hash inserts, fast array append, live-object GC threshold pacing (cutting closure-churn peak RSS from `236.3` to `4.1 MiB` and Fennel retained VM memory from `61.0` to `12.1 MB`), inline small upvalues and value-capture of immutable locals, precompiled pattern charsets and zero-intern `gsub`, and a pure-leaf hot dispatch loop with in-loop Lua calls/returns and 1-hop `__index` inline caching (`x1.33` faster on `matrix9`, `x1.40` faster across 20 micro kernels, and `x2.11` faster on the 5 `tools/bench/dellingr/*` kernels).
- **Verification & benchmarking.** Added 15 extended real-world suites (`tools/extended_suites.sh`), vendored Valkey `scripting.tcl` and `bevy_mod_scripting` suites, per-tick latency-percentile suite (`examples/bench_latency`), and `cargo-mutants` configuration (`tools/mutants.sh`).

## 0.1.5 (2026-11-27)

- **Deterministic math.** Opt in with `Limits::with_math_mode(MathMode::Deterministic)` for reproducible
  binary64 transcendental results. Native platform math remains the default.
- **Compatibility.** The minimum supported Rust version is 1.85.
- **OOM recovery.** Collection reclaims unused arena storage and preserves handle generations.
- **VM performance.** Use 16-byte `SlotVal` registers, 8-byte `Op` instructions, and polymorphic inline caches
  for field and global accesses.
- **Fuel pricing.** Prepay rendering, native callbacks, bulk library operations, traceback frames, storage growth,
  and compiler goto transfers. Hosts that tune call or tick budgets may see different exhaustion points.

## 0.1.4 (2026-11-27)

- **Table hot-path performance.** Replaced the full-capacity scan in `Table::next` with bounded range scans over live array and hash slices (`x1.72` faster sparse `next`/`pairs` traversal with identical traversal order and fuel accounting), specialized SipHash-2-4 for fixed-size 8-byte integer and pointer table keys (`x1.11` faster sparse ID lookups), and reused the cached string hash directly in `Table::get_str` (`x1.05` faster string-keyed field reads) with zero public API, fuel, memory, or determinism changes.

## 0.1.3 (2026-11-23)

- **Hardened memory & fuel accounting.** Charged `VmBuf` capacity growth (fixing `string.rep` and `debug.traceback` unbounded allocation paths), routed `debug.traceback` and `string.format` `%s` through bounded/streamed paths, charged coroutine stack capacity before resize/push with exact `stack_charged` refunds in `release_dead_stack`, and guarded `base::load` byte-counter arithmetic against overflow.
- **Internal architecture & tests.** Split VM subsystems cleanly and consolidated integration test harnesses (`-213` net LOC) with zero public API changes.

## 0.1.2 (2026-11-22)

- **GC safety.** Added `Vm::temp_roots` with RAII `RootGuard` to root values held across native-to-Lua re-entry, closing two pure-Lua GC use-after-free panics (`xpcall` native handlers and `table.foreach` keys) as well as protecting `table.sort`, `string.gsub`, `load`, `require` and `module`.
- **Fuel and memory accounting.** Added `VmBuf` to enforce `string_length` and charge copy fuel incrementally in `string.gsub`; priced `__call` chain stack shifts at `VALUES_PER_FUEL`; counted `Proto::lines` and `Proto::locals` in `Proto::bytes()` and refunded `Proto` charges on compile failure; replaced `gc_memory_at_sweep` with `Heap::swept_delta` and per-slot `SweepArena::Threads` accounting (including `release_dead_stack()` refunds) so incremental sweeps neither double-count nor drop live thread stacks.
- **Correctness and portability.** Checked `usize::try_from(level)` on 32-bit targets in `getfenv`/`setfenv`/`debug.getinfo`/`debug.traceback`/`native_where`; cleared and reclaimed dead coroutine stacks on error/limit; preserved caller frame and metamethod attribution on `Op::TailCall` failure; wrapped host setup/inspection APIs in `Vm::unmetered` (guarding `FuelGuard::drop` on retired VMs); avoided double `coerce_number` fuel charges on `Op::Arith` metamethods.

## 0.1.1 (2026-11-14)

No price, limit or result of a script changed since 0.1.0: the fuel tests of 0.1.0 pass unchanged, and nothing below
changes any behaviour of an existing host.

- **Embedding.** `Vm::observe_missing_reads` reports missing string keys from up to sixteen
  application-selected tables, including ordinary indexing and `rawget`. The observer leaves
  tables, metatables, lookup values, errors, collection roots and fuel unchanged. Synthesized
  metatable values are not misses; an observer cannot return a script value or mutate the VM.
- **Embedding.** `Lua::collect` is documented as the way to end host setup: a host that builds a large heap with host
  calls collects once before the first script call, so that call is not billed for tracing the host's heap (the
  collector's threshold starts at a megabyte, and host calls run no instruction at which it could start). The method is
  not new and its behaviour is unchanged, so hosts that do not call it see no difference; `host_collect` pins that a
  collected heap costs the first call what an empty heap costs, at any size, and the same on every run.
- **Documentation.** The README is now a one-screen introduction; the technical text moved, unchanged in substance, to
  `docs/determinism.md` (safety bounds and the determinism contract), `docs/embedding.md`,
  `docs/features.md` and `docs/development.md`. The determinism contract states what a result depends on: source,
  host calls, limits, random seed and crate version, and not the hash key, platform, addresses, time or threads (the
  math functions `^`, `exp`, `log` and the trigonometric ones use the platform's routines). The documentation of
  `Keys::hash` says the same.
- **Tests.** New tests pin the contract: `hash_key_independence` (output, fuel and memory equal under different hash
  keys, also at fuel and memory cuts, and the pinned `math.random` stream), `readme_example` (the README's example
  compiles and is shown verbatim) and `missing_reads` (the observer changes no result, fuel or iteration order).

## 0.1.0 (2026-11-13)

The first release of luagee: a Lua 5.1 interpreter with LuaJIT 2.1's extensions (`goto`, the `bit` library, number
syntax, library behaviour and error wording), in safe Rust, with no dependencies, for running scripts nobody vouches for.
It runs under WebAssembly (`wasm32-unknown-unknown`, `wasm32-wasip1`) on one thread and wasm's default stacks.

- **Limits.** The host gives every interpreter `Limits` (non-exhaustive: start from `Limits::DEFAULT`): fuel per call and
  per tick, memory by the interpreter's own count, string length, call depth, syntax and pattern depth, the upvalues a
  function may capture (60 as in Lua 5.1 and LuaJIT, at most 255), and the size and number of modules. Running out of fuel
  or memory, or of source, ends the call with `Error::Limit`, which no script can catch. `Lua::new` refuses limits that
  cannot hold an interpreter (`Error::InvalidLimits`).
- **Fuel.** Every VM instruction costs a fuel and every library function pays for its work, before it does it: bytes
  copied, pattern steps, values moved, allocations, the collector's walks, and compilation, which costs a quarter fuel a
  source byte and 8 fuel a token as the lexer reads it, and 4 fuel for each upvalue a function takes. The prices and the
  measurements behind them are in `docs/fuel.md` of the repository.
- **Host boundaries.** Host functions are trusted Rust; `Lua::call`, `Vm::call`, handles, pinning and userdata are
  described in `docs/embedding.md`. `Error`, `Limit`, `LimitsError` and `ModuleNameError` are
  `#[non_exhaustive]`: match them with a wildcard arm that treats an unknown error as a failed call.
- **Determinism.** The same keys and the same calls give the same output on every platform; the hash key and
  `math.random`'s seed come from the host.
- **Differences from LuaJIT** are listed in `docs/features.md`.
