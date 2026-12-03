# Guarantees

What a host can rely on when it runs untrusted scripts in luagee: the bounds that keep the host alive, and exactly what a result depends on.
Not covered here: dialect differences ([differences.md](differences.md)) and the host API ([embedding.md](embedding.md)).

## The determinism contract

A call's observable result is a function of these, and of nothing else:

- the **source text** it runs, with the chunk names it is given (error positions print them);
- the **host calls**: which host functions are installed, what they return and do, and the order and timing, in ticks,
  of the host's own calls into the interpreter (`Lua::exec`, `call`, `load`, `begin_tick`, `collect`, `pin`);
- the **`Limits`** the interpreter was made with;
- the **random seed** (`Keys::random`), including every `math.randomseed` the script does;
- the **version of this crate** (and, only if the host opts into `MathMode::Native`, the platform's math library for the
  transcendentals listed in "Numbers" below).

"Observable result" means the returned values, what `print` receives, error messages and tracebacks, `tostring` and
`%p` identities, table iteration order, `collectgarbage("count")`, and the cost: fuel spent, memory counted
(`Lua::memory`), and the point at which a fuel or memory limit ends the call.

It does **not** depend on:

- **the hash key** (`Keys::hash`). The test `hash_key_independence` runs the same programs under three to six keys and
  requires identical output, outcome, fuel spent and memory counted, also when a fuel limit (at the exact cost minus
  one, half, a third) or a memory limit cuts the run short. The programs are: 7 written for it (string keys with
  insertions, deletions, reinsertion and clearing during traversal; number keys through array/hash migration, floats,
  negatives and huge keys; table, function, coroutine and boolean keys with their `%p` identities; interning and
  collection; error messages; random draws used as keys; metatables and coroutines), the 93 conformance scripts
  and the 166 hostile scripts. Nothing differed. Table lookups pay no fuel for probes and the storage a table holds
  depends on how many keys it has, never on where they hash;
- the **platform** for the script-level operations defined below. Word size and byte order do not enter the
  interpreter's accounting. Transcendental math is platform-independent by default under `MathMode::Deterministic`;
  `MathMode::Native` opts into platform libm. The corpora and pinned deterministic math test run
  under `wasm32-wasip1` in the project's gate (`tools/gate.sh`, step `wasm-corpus`).
- **addresses**: `tostring` and `%p` print a kind and an arena slot with its generation, never a host address
  (`tests/pointer_process.rs` compares fresh processes); table iteration does not follow hash order or addresses;
- **time and threads**: the library reads no clock and starts no thread (`tools/wasm_audit.sh` checks that it uses no
  host clock), and an interpreter is single-threaded. The process-wide counter that tells interpreters apart is not
  visible to scripts, and results do not change with how many interpreters run at once (the same test runs eight in parallel);
- **the allocator**: the memory limit and `Lua::memory` count what the interpreter itself asks for, never what the
  allocator returns.

`math.random` is xoshiro256** seeded by SplitMix64 from `Keys::random`; the same seed and calls give the same numbers
on every platform, and `random_stream_is_pinned_for_a_host_seed` pins the first draws for three seeds against an
independent implementation.

### The hash key

`Keys::hash` is the 128-bit key of the SipHash-1-3 that hashes table keys and interned strings. It exists so that a script
cannot choose keys that collide in the index: a lookup walks the colliding entries, and that walk is real time
that fuel does not pay for. So a host facing untrusted scripts keeps the key secret from them and draws a different one
per interpreter from its entropy. Because no result depends on it (above), a host that wants identical reruns may fix it:
doing so changes nothing a script or the host can observe through this API, and it only removes a source of difference
in how long the index walks take. Fixing it is safe only where scripts cannot learn it by timing.

### Not guaranteed

- **Anything the embedder injects.** Its own functions, the clocks or entropy they read, when and how often it
  calls the interpreter and what it passes in are the embedder's; so is the point in wall time at which it gives up on a call.
- **Other versions of this crate.** Fuel prices, memory figures, error wording and `%p` encodings may change between
  versions (see [embedding.md](embedding.md) and [fuel_audit.md](fuel_audit.md)). A recorded run is reproducible with the version that recorded it.
  Different Rust compiler versions are not tested against each other.
- **Different `Limits`.** Limits are inputs: another limit gives another stopping point, and nothing is promised about how
  the costs of two runs under different limits relate.
- **Bit-identical transcendental math under opt-in `MathMode::Native`.** By default (`MathMode::Deterministic`),
  `^` and the transcendental `math.*` functions are bit-exact across platforms. When a host explicitly selects
  `Limits::with_math_mode(MathMode::Native)`, those functions call the platform's math library for speed (see "Numbers" below).
- **Host-visible NaN payloads from basic arithmetic.** Operations such as `0/0` and `math.sqrt(-1)` may
  expose hardware-specific NaN bits through `Value::Number`. Scripts render them as `nan`.
- **The length of a table with holes**, beyond being a border (see [differences.md](differences.md)), though it is the same one every time.

## The sandbox

A script is treated as hostile input. Whatever it does, the host keeps running:

- Every call runs on fuel counted in VM instructions, and every library function pays for its work: bytes copied,
  pattern-matching steps, values moved, comparisons, allocations, the collector's walks. Fuel is bounded per call and
  per host tick.
- Memory is capped by the interpreter's own count of what it holds (objects, the storage they sit in, stacks,
  compiled code), the same on every platform.
- The collector is incremental and pays fuel for every value it traces and every slot it sweeps, as it goes: its
  work never outruns a call's fuel, and the next call goes on where it stopped.
- Running out of fuel or memory, or loading too much source (per module, in all, or too many modules), ends the call
  with `Error::Limit`. No `pcall` catches it, so no script can retry its way past a bound.
- The other bounds raise Lua's own errors, which scripts may catch: "stack overflow" (Lua calls are frames on the
  interpreter's heap), "C stack overflow" (native code calling back into Lua, a metamethod, a library callback or a
  coroutine resume, nests at most 200 deep, as Lua 5.1's C calls do), "string length overflow", "pattern too
  complex", "chunk has too many syntax levels".
- All Rust recursion is bounded, and so is the native stack it takes. At default limits the deepest script-induced
  nesting (`tests/hostile/deepest_native_nesting_*.lua`: native nesting at its bound, then deepest source and patterns
  at its top) stays well inside a 1 MiB native stack on x86-64. The tests enforce a 1 MiB native stack, and
  `tools/wasm.sh corpus` runs the corpora, borrowed suites, and 17,406 fuzz scripts under a 448 KiB `wasmtime` engine
  stack (64 KiB below wasmtime's 512 KiB default) and a 512 KiB linear module stack. Raising `syntax_depth` or
  `pattern_depth` takes more stack: up to 2 KiB of native stack per syntax level, 0.3 KiB per pattern level.
- Table keys are hashed with a keyed SipHash-1-3 the script never sees, so no script can choose keys that collide. The
  hash key and `math.random`'s seed are separate, and both come from the host (see "The hash key" above).
- No IO, OS, FFI, JIT, or bytecode: `load`, `loadstring`, `loadfile`, and `dofile` accept source text only (rejecting
  `\x1bLua` bytecode). There is no `string.dump`, `io`, `os`, `ffi`, or `jit`, and `debug` exposes only `traceback` and
  `getinfo` (reporting a function's source and lines). `newproxy` is supported as bounded empty userdata with an
  optional metatable and deterministic `__gc` finalization.
- `require`, `loadfile`, and `dofile` name a module, never a path: `ModuleName` admits only names that stay inside a
  folder, and the host's `Loader` reads it. The default `fs` feature adds `FolderLoader`, which reads
  `<root>/<name>.lua` and refuses symlinks, non-regular files, and files past a size bound.
- An error inside a script never panics the host, and the interpreter runs the next call.

The hostile corpus (`crates/luagee/tests/hostile`) holds scripts that attack these bounds; each declares on its first
line how it must end, and the tests check that it does.

## Numbers, identities and iteration order

The numeric contract assumes IEEE 754 binary64 evaluation with round-to-nearest, ties-to-even, gradual
underflow and binary64 intermediates. Floating-point arithmetic happens in the `number` module, with
rounding at each basic operation and no fused multiply-add. Rust reads and prints numeric text.

`Limits::math_mode` selects how the interpreter evaluates `^`, `math.pow`, `exp`, `log`, `log10`, `sin`, `cos`,
`tan`, `asin`, `acos`, `atan`, `atan2`, `sinh`, `cosh` and `tanh`.

- **`MathMode::Deterministic` (default)** uses safe Rust, with results reproducible bit-for-bit across IEEE 754 binary64
  targets. The kernels use polynomial approximations and return the
  canonical quiet NaN `0x7ff8_0000_0000_0000` for NaN results. Native tests check the sampled error against
  `f64` reference results and selected high-precision values. The Lua-level pinned outputs are checked on x86-64
  and under Wasmtime (`tools/wasm.sh deterministic`).
- **`MathMode::Native` (opt-in)** uses the platform's math library through Rust's `f64` routines; select it with
  `Limits::with_math_mode`. `math.*` selects its implementations when the library opens. The mode check for `^` adds negligible overhead.

Tables iterate in the order their keys first arrived (`src/table.rs`), `tostring` of a table or function prints an id
(below), the collector runs at points the interpreter's own accounting decides, and `math.random` draws from a stream
the host seeds.

Weak tables (`__mode = "k"`, `"v"`, `"kv"`) are fully deterministic: collection timing is driven strictly by the
interpreter's deterministic allocation/memory/fuel accounting and explicit `collectgarbage()` calls, never by host
addresses, clocks, or `Keys::hash`. Weak-key tables (`__mode = "k"`) converge as ephemerons in deterministic table and
insertion order, dead weak entries are cleared before `Phase::Sweeping` begins (so no script or host call can observe a
condemned object through a weak table during sweeping), and `pairs()`/`next()` over weak tables preserve deterministic
insertion order. Primitives (`nil`, `boolean`, `number`) and interned strings have value semantics and are never
collected as weak keys or weak values.

Numeric-for loops preserve LuaJIT's signed-zero direction for real steps. A NaN step always uses the Lua 5.1
nonpositive comparison (`limit <= index`), independent of its sign or payload. This intentionally differs from
LuaJIT where its sign-bit test makes unequal-bound NaN loops depend on how that NaN was produced or the platform.
Equal-bound and NaN-bound cases remain reference-tested; unequal-bound NaN expectations test this explicit rule.

`string.format("%p", value)` uses deterministic, type-tagged local handles, including their generations, instead of
host addresses. The encoding is `0x`, a kind digit (string 1, table 2, function 3, userdata 4, thread 5), then
sixteen hex digits containing a 32-bit generation and a 32-bit slot. Strings with equal bytes share an identity. Nil, booleans and numbers print `NULL`, as in LuaJIT;
width, precision and flags do not affect `%p`. Default `tostring` object text uses the same hex identity;
its type prefix (including the native function's `builtin` label) is preserved.
