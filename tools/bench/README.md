# Benchmark platform

Run the entire platform from the repository root. Use a quiet host or your
scheduler's CPU reservation for measurements. The runner builds release
artifacts, prepares inputs, then runs one measured process at a time on one
logical CPU where affinity is available.

```sh
python3 -I tools/bench/bench.py --suite all --fetch --warmup 2 --runs 9 \
  --engines luagee,luajit-interp,luajit-jit,lua51 --json-out temp/baseline.json
```

On a fresh checkout, `--suite micro` builds and runs luagee offline with
Python, Cargo, Rust, and a C11 compiler on Linux and macOS. With no `--engines`, the runner also uses reference
executables already present in `temp/ref/`. An explicitly selected engine
must be available. `--fetch` uses the checksum-verified reference and
external suite fetchers. `--no-build` uses the existing release Rust
artifacts in `${CARGO_TARGET_DIR:-target}`. The host profile compiles the
shared C driver before sampling. Set `CC` to select the C compiler. All three C drivers link their respective static Lua
libraries using their respective headers.

| Suite | Workloads |
|---|---|
| `micro` | 21 pure-Lua kernels: original and Dellingr kernels, numeric matrix, bit mixing, polymorphic dispatch and upvalues, coroutine ping-pong, large live heap (20k tables + 20k closures), GC churn and userdata finalizers, pattern building, `string.buffer`, `utf8`, and table extensions |
| `host` | The same Lua callback and table/userdata scripts through native Rust (`luagee`) and the `Send` facade (`luagee_mlua`), plus 500,000 protected C → Lua → C round trips (`luagee_capi`) |
| `macro` | Factorio data-stage, SupCom FAF Core, kividb, Bevy Lua ECS, Valkey scripting, LibDeflate compression and decompression, Fennel, mlcache, Jumper, Teal, and Inspect |
| `awfy` | All 14 Are We Fast Yet benchmarks (`bounce`, `cd`, `deltablue`, `havlak`, `json`, `list`, `mandelbrot`, `nbody`, `permute`, `queens`, `richards`, `sieve`, `storage`, `towers`; see `tools/bench/awfy/SOURCES.md`) |
| `luau` | 33 portable Luau `tests/` + `gc/` benchmarks (shootout, SunSpider, ZefBench, VibeMark67, core, GC; see `tools/bench/luau/SOURCES.md`) |
| `luau-micro` | 42 portable Luau `micro_tests/` kernels (see `tools/bench/luau/SOURCES.md`) |
| `luau-all` | Both `luau` and `luau-micro` (75 benchmarks) |
| `all` | `micro`, `host`, and `macro` |

`--engines luagee-aot,luagee-aot-fuel` measures the ahead-of-time compiler
([`luagee_aot`](../../crates/luagee_aot/README.md)), without and with fuel.
Each workload is compiled to an executable before sampling starts; its
compile time is printed and is no part of the samples. With these engines
`macro` gains `factorio_static` and `faf_static`: the same suites with the
modules that their drivers load written out as files (`tools/suites/static.py`),
run by every engine and checked against the original driver's output. Fennel
is skipped, because it compiles Lua at run time.

A program that loads code nobody knew when it was compiled should cost no more
than one that does not. `luagee-aot-idle` measures it after a loaded chunk that
changes nothing the program uses, `luagee-aot-broken` after one that replaces a
function every program calls (`print`); both also with `-fuel`. The chunk stands
before the program's first line, on that line.

Build all 22 cross-engine configurations from [docs/benchmarks.md](../../docs/benchmarks.md) into `temp/engines/` with `tools/bench/engines/build.sh` and run with `--engines matrix --allow-engine-failures --check-hash-seeds` to verify dual-hash-seed determinism on `luagee`, classify dialect/stdlib `n/a` skips explicitly, and exclude any engine failing verification or output matching from timing tables.

For per-tick responsiveness tail-latency percentiles (`p50`/`p95`/`p99`/`p99.9`/`max` µs), run `examples/bench_latency` over the 8 workloads in `tools/bench/latency/*.lua`.

PUC Lua 5.1.5 runs the portable micro kernels and C driver. Pinned LuaJIT
adds `bit`, `string.buffer`, `table.new`, `table.clear`, Factorio, and FAF.
`utf8` and the `table.clone` / `table.nkeys` / `table.isarray` kernel require
luagee with the pinned references. Kividb runs with one active worker and
moves the existing Lua states, userdata, and registry handles to that
worker. Bevy runs the 50 scripts and ECS scenario once through the facade.
Valkey runs the 178 cases in 579 API and compatibility-mode combinations.
Without `--fetch`, unavailable external inputs are shown as skips. The
Dellingr kernels retain their MIT notice and per-file provenance.

The Wave-2 inputs are staged per benchmark invocation from SHA-256-verified
archives in `temp/suites/wave2/`. Populate that cache with `--fetch` or
`tools/extended_suites.sh all`. Fennel's bootstrap uses Git, Make, and the
pinned PUC Lua 5.1.5 interpreter. LuaJIT runs all seven added workloads.
PUC Lua runs LibDeflate, Fennel, Jumper, and Teal. The mlcache and Inspect
profiles use LuaJIT's `string.buffer` extension.

Every warmup and measured sample must match its adjacent `.out` or the
canonical SHA-256 pin. The Factorio and FAF LuaJIT drivers serialize the
same canonical payload that the native drivers hash. The native FAF side
also checks the raw iteration and ephemeron digests. Valkey hashes its
transcript of command replies and completed cases. Host and micro checks
compare exact bytes. A failure exits nonzero and atomically replaces any
previous success report at the requested path.

`macro/libdeflate_compress` and `macro/libdeflate_decompress` each process
five fixtures in raw DEFLATE and zlib format. An untimed verification run
checks the full stream transcript, independently decodes it with Python's
zlib, and prepares the byte oracles. Each measured process compares all
ten results byte for byte and emits a short pinned success line.
The Fennel source digest is engine-specific for PUC Lua's `%q`.
mlcache checks an engine-specific raw stdout pin before hashing its
canonical transcript with the raw map wire line removed. See the
[suite pins](../../docs/determinism.md#wave-2-external-suites).

Samples are fresh processes and include startup, compilation, and teardown
of the workload. JIT warmup occurs inside each LuaJIT process. The external
warmup rounds prime host caches and are excluded from statistics. Each
round reverses engine order and `--cpu` chooses the measurement CPU from
the caller's allowed affinity. The runner raises the standalone luagee
CLI fuel and memory ceilings to 2⁴⁰ fuel and 512 MiB. Peak memory is the
operating system's process high-water RSS in bytes, including the host
driver. A small C launcher on Linux and macOS records wall time and RSS
for the workload process from fork through exit. Mfuel/s divides measured
fuel by median wall time.

The schema-versioned JSON records the checkout and executable hashes,
machine and compiler details, selected engines and skips, input and
output hashes, all samples, medians, inclusive interquartile ranges,
extrema, fuel, peak RSS, per-workload ratios, and geometric means over
available pairs. Ratios in a measurement report are elapsed times in
numerator/denominator order. Read
[docs/benchmarks.md](../../docs/benchmarks.md) for current `d490f9d` cross-engine
`matrix9`, containment, and tail-latency results and
[docs/determinism.md](../../docs/determinism.md) for verified determinism pins.

```sh
python3 -I tools/bench/bench.py --compare temp/baseline.json temp/candidate.json \
  --fail-on-regression 10
```

A/B time change is `(candidate / baseline - 1) * 100`. Speedup is
`baseline / candidate`. A positive time change is a regression, and the
threshold is inclusive. Output digest mismatches always fail. The
regression gate also rejects missing baseline pairs and changed workload
inputs. Added pairs are displayed and excluded from the geometric mean
until they have a baseline. Wave-2 input digests fingerprint the staged
files by relative name and bytes. Comparison uses each engine's verified
output digest.

To compare standalone interpreters from two checkouts, keep their release
executables and source trees and use the micro profile. Use
`--kernels DIRECTORY` for a subset with a colocated `.out` for each Lua file.
The `--source` values supply provenance for each candidate.

```sh
python3 -I tools/bench/bench.py --candidate before=../before/target/release/examples/lua \
  --source before=../before --candidate after=../after/target/release/examples/lua \
  --source after=../after --json-out temp/standalone.json
```
