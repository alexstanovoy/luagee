# Deterministic External Test Suites & Golden SHA-256 Pins

Every suite listed below enforces bit-identical output SHA-256 digests and exact fuel consumption
under `MathMode::Deterministic` across hash seeds (`Keys::hash`), garbage collection stress modes
(`GcStress::Off` vs `GcStress::Incremental`), cross-thread `Send` migration (where applicable),
cross-architecture WebAssembly (`wasm32-wasip1` under pinned `wasmtime`), and reference LuaJIT
`-joff` (where applicable).

All pins below are asserted directly in code (`assert_eq!` in Rust tests/examples) and checked by
`tools/extended_suites.sh` and `tools/wasm.sh corpus`.

## Pinned Suites

| Suite | Upstream Repo & Pinned Commit | License & Storage | Enforced By | Golden SHA-256 Pin(s) | Golden Fuel |
|---|---|---|---|---|---|
| **Factorio Data-Stage** | `wube/factorio-data` @ `786a8fd717a95cffbcb7b26197eafa31ecdc778f` (+ `pkulchenko/serpent` @ `139fc18263bc5ffecc1729147891f1eb383046bf`) | Proprietary (`factorio-data`) + MIT (`serpent`); fetched to gitignored `temp/suites/` via `tools/suites/fetch_factorio.sh` | `tools/extended_suites.sh factorio` | `raw_pairs_sha256`: `6d17fe850ff604e0330f088e7d05fa2bfb773a5308a1d9de428cd73a98c10b3c`<br>`sorted_sha256` (= LuaJIT `-joff`): `356f3c80936ae75f2fcfbf179be72ed41a17c14e81e42f4aaf81adbc3480cf54` | `10055724` |
| **SupCom FAF Core** | `FAForever/fa` @ `6574f57722c92f53ba1b9479c6a819251df590c3` (10 modules: 4 unmodified pure Lua 5.1, 6 Moho Lua 5.0 normalized in-memory) | Game-derived / non-MIT; fetched to gitignored `temp/suites/faf/` via `tools/suites/fetch_faf.sh` | `crates/luagee/examples/faf_suite.rs` & `tools/extended_suites.sh faf` | `raw_pairs_sha256`: `039422df9b60670505aad7e8ae9e30b1bc14e494edbab9f5adf2e0da86920435`<br>`sorted_sha256` (= LuaJIT `-joff`): `0527512eeec90578aeacc8b22342d4863b37e3781ef79417d531094faf101914`<br>`ephemeron_sha256`: `de8b2b07e00483fa810519f4d550ac5ac898796bc66c05003d5281f952751c90` | `200950` |
| **FAF Patterns (Offline)** | Project-authored (`crates/luagee/tests/faf_patterns.rs`) | MIT (in-repo) | `cargo test -p luagee --test faf_patterns` & `tools/wasm.sh corpus` | `sha256`: `4737586562d74b142d8919bb28898520228a7daef55c62176c07f7469f3da387` | `38741` |
| **`kividb` Lua Scripting & Parallel Scripts** | `kividbio/kividb` @ `32ab92952867d518b26f541fc110ebf201fb561d` (`tests/luascripting.rs`, `tests/parallel_scripts.rs`) | AGPL-3.0; fetched to gitignored `temp/suites/kividb/` via `tools/suites/fetch_kividb.sh` (parsed at runtime; zero AGPL bytes in git) | `crates/luagee_mlua/examples/kividb_suite.rs` & `tools/extended_suites.sh kividb` | `transcript_sha256`: `fed3efdfc2e8384b60f1ab796eafda3eb7f6696e2777948ed550b7a193fc79e9` | `20631` |
| **`bevy_mod_scripting` Lua ECS** | `makspll/bevy_mod_scripting` @ `002a7e4c91a1639ec2e28ce0d84bfa469d50b3cf` (50 unmodified upstream Lua test scripts + multi-script `Send` ECS sim) | MIT / Apache-2.0 dual-licensed; vendored with `LICENSE`, `PROVENANCE.md`, and `SHA256SUMS` under `crates/luagee_mlua/tests/suites/bevy_mod_scripting/` | `cargo test -p luagee_mlua --test bevy_mod_scripting` & `tools/wasm.sh corpus` | `sha256`: `225028a2d3b0b239ddb94513e4a2735d341b5cafe74a4224627883e233fb1bbe` | `71248` |

## Hard Invariants Checked Per Suite

- **Hash-key independence:** `Keys::hash` Seed A vs Seed B must produce identical SHA-256 and exact fuel.
- **GC determinism:** `GcStress::Off` vs `GcStress::Incremental` must produce identical SHA-256.
- **Cross-thread `Send` determinism (`kividb`, `bevy_mod_scripting`):** Migrating live `luagee_mlua::Lua` instances, `RegistryKey` caches, and `UserData` handles across OS threads (`std::thread::scope`) must produce bit-identical SHA-256 and exact fuel versus single-threaded execution.
- **Cross-architecture WASM determinism:** Native `x86-64` vs `wasm32-wasip1` under pinned `wasmtime` must produce bit-identical SHA-256 and exact fuel.
- **Reference LuaJIT `-joff` equivalence (Factorio, SupCom FAF):** Sorted canonical SHA-256 must match `tools/ref/build.sh` LuaJIT `-joff` byte-for-byte.
