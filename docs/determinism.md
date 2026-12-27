# Determinism Contract, Cross-Engine Suite & Golden SHA-256 Pins

`luagee` delivers bit-exact determinism by default across operating systems, CPU architectures, compilers, hash keys, and garbage collection stress modes. Execution output, table iteration order, errors, fuel spent, and tracked memory depend strictly on Lua source, host calls, `Limits`, `Keys::random`, and crate version.

## What makes `luagee` deterministic

- **Portable math (`MathMode::Deterministic`, default)**: transcendental functions (`sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `sinh`, `cosh`, `tanh`, `exp`, `log`, `log10`, `pow` / `^`) use portable IEEE-754 binary64 software implementations without host `libm` or FMA drift, matching bit-for-bit across `x86-64`, `aarch64`, and `wasm32-wasip1`. Hosts may explicitly opt into host `libm` via `MathMode::Native`.
- **Keyed hashing decoupled from `pairs()` order**: tables and interned strings use host-keyed SipHash-1-3 (`Keys::hash`) for hash-flood resistance, while `pairs()` iterates in deterministic insertion order so hash keys never influence observable output, fuel, or memory.
- **Zero address leakage**: `tostring` and `string.format("%p", ...)` render deterministic typed arena handles rather than heap pointers.
- **Portable seeded PRNG**: `math.random` uses `xoshiro256**` initialized from `Keys::random` (never host libc `rand()` or wall-clock entropy).
- **Deterministic GC and limits**: incremental collection triggers from live tracked bytes and runs in deterministic steps; ephemeron weak tables and userdata `__gc` finalizers execute in deterministic order; fuel and tracked memory limits abort at the exact same instruction/allocation across runs.

## Cross-Engine Determinism Comparison (9-Test Suite)

To verify determinism objectively across the Lua ecosystem, 22 configurations across 16 engines were tested under 5 fresh ASLR-enabled OS processes per check (plus explicit hash seeds `17` vs `104729` where supported), combined with a source-code audit for cross-platform `libm` vs portable bit-exact math and PRNG implementations:

1. **`Pairs`**: insert 64 string + 64 mixed keys, delete half, reinsert 16, iterate with `pairs()` across 5 fresh OS processes (and across distinct hash seeds where configurable) — PASS if order is identical in every run.
2. **`Pointers`**: `tostring({})`, `tostring(function() end)`, `tostring(coroutine)` across 5 ASLR processes — PASS if zero heap addresses leak.
3. **`Math`**: 20 transcendental/power points (`sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `exp`, `log`, `^`, `sqrt`) — PASS only if repeatable **and** backed by portable cross-platform math rather than host `libm` (`moo` evaluates in Q48.16 fixed-point, saturating `e^100.5` at `2^47`; all other passing engines evaluate in IEEE-754 binary64).
4. **`PRNG`**: `math.randomseed(42)` + 20 draws across 5 processes **and** portable algorithm with deterministic default boot seed (not host libc `rand()` or wall-clock boot seed).
5. **`Ambient`**: default sandbox omits ambient nondeterministic OS sources (`os.time`, `os.clock`, `os.date`, `io`, `os.execute`).
6. **`Fuel`**: fixed loop stops deterministically via an instruction/fuel budget (not wall-clock time or variable safepoints) across 5/5 processes.
7. **`Memory`**: allocation loop under a 4 MiB cap stops cleanly via tracked heap limit at the **exact same completed allocation count** across 5/5 processes (OS process `VmHWM` naturally varies by a few pages under Linux ASLR across all 22 configurations; exact VM stop counts are shown in parentheses).
8. **`Keyed + ordered`**: table hashing defends against hash-flooding (host-keyed or randomized hashing) while keeping `pairs()` iteration order completely independent of the hash key.
9. **`GC`**: allocation + weak-table / `__gc` finalizer transcript repeats identically across 5/5 processes (`N/A` where the runtime lacks Lua weak tables or `__gc`).

| Configuration | Pairs | Pointers | Math | PRNG | Ambient | Fuel | Memory (stop count) | Keyed + ordered | GC | Score |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **`luagee`** (`d490f9d`) | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** (`16,384`) | **PASS** | **PASS** | **9/9** |
| `moonseed` (`0.2.0`) | PASS | PASS | PASS | PASS | PASS | PASS | PASS (`32,662`) | FAIL | PASS | 8/9 |
| `slew` (`0.2.0`) | PASS | PASS | FAIL | PASS | PASS | PASS | PASS (`49,716`) | PASS | PASS | 8/9 |
| `rustia` (`04e148c`, `deterministic`) | PASS | PASS | PASS | PASS | PASS | PASS | PASS (`25,881`) | FAIL | N/A | 7/9 |
| `moo` / `moo_sandbox` (`1.4.0`) | PASS | PASS | PASS *(Q48.16)* | PASS | PASS | FAIL *(safepoints)* | PASS (`32,768`) | FAIL | N/A | 6/9 |
| `dellingr` (`0.8.0`) | PASS | PASS | PASS | PASS | PASS | PASS | FAIL *(no cap)* | FAIL | N/A | 6/9 |
| `lunita` (`0.1.3`) | PASS | FAIL | FAIL | PASS | PASS | PASS | PASS (`12,691`) | PASS | N/A | 6/9 |
| `rilua` (`0.1.30`) | PASS | PASS | FAIL | PASS | FAIL | PASS | PASS (`48,232`) | FAIL | PASS | 6/9 |
| `luars_sandbox` (`0.26.3`) | PASS | FAIL | FAIL | FAIL | PASS | PASS | PASS (`35,341`) | FAIL | PASS | 5/9 |
| `omnilua_sandbox` (`0.7.6`) | FAIL | FAIL | FAIL | PASS | FAIL | PASS | PASS (`28,699`) | FAIL | PASS | 4/9 |
| `luajit_interp` (`-joff`) | FAIL | FAIL | FAIL | PASS | FAIL | PASS | PASS (`41,279`) | FAIL | PASS | 4/9 |
| `luajit_jit` | FAIL | FAIL | FAIL | PASS | FAIL | FAIL | PASS (`41,251`) | FAIL | PASS | 3/9 |
| `c_lua51` (`5.1.5`) | FAIL | FAIL | FAIL | FAIL | FAIL | PASS | PASS (`32,768`) | FAIL | PASS | 3/9 |
| `zenroom_capped` (`5.38.1`) | FAIL | FAIL | FAIL | FAIL | FAIL | PASS | PASS (`32,768`) | FAIL | PASS | 3/9 |
| `remedy_lua` (`0.4.1`) | FAIL | PASS | FAIL | FAIL | FAIL | PASS | PASS (`19,088`) | FAIL | N/A | 3/9 |
| `omnilua_51` (`0.7.6`) | FAIL | FAIL | FAIL | PASS | FAIL | FAIL | FAIL *(no cap)* | FAIL | PASS | 2/9 |
| `luars` (`0.26.3`) | PASS | FAIL | FAIL | FAIL | FAIL | FAIL | FAIL *(no cap)* | FAIL | PASS | 2/9 |
| `piccolo` (`0.3.3`) | FAIL | FAIL | FAIL | FAIL | PASS | PASS | FAIL *(no cap)* | FAIL | N/A | 2/9 |
| `luau` / `luau_sandbox` (`0.748`) | FAIL | FAIL | FAIL | FAIL | FAIL | FAIL | PASS (`32,768`) | FAIL | N/A | 1/9 |
| `zenroom` (`5.38.1`, default) | FAIL | FAIL | FAIL | FAIL | FAIL | FAIL | FAIL *(no cap)* | FAIL | PASS | 1/9 |

Only `luagee`, `dellingr`, `moonseed`, `rustia` (via `libm`), and `moo` (Q48.16 fixed-point) ship portable cross-platform math instead of host `libm`; among all 16 runtimes, only `luagee` combines portable IEEE-754 math, keyed hash-flood resistance decoupled from insertion-ordered `pairs()`, tracked memory limits, instruction-counted fuel, and Lua weak tables / `__gc`. `Zenroom` builds PUC-Rio Lua 5.4 with `LUA_32BITS=1`, host `libm`, pointer-formatted `tostring`, address-hashed object keys in `pairs()`, and default `os`/`io` globals in Lua mode (even with `rngseed` set, `pairs()` and `tostring` still vary across ASLR processes).

## Programs Compiled Ahead of Time

A program compiled by [`luagee_aot`](../crates/luagee_aot/README.md) prints what the interpreter prints for the same text: number formatting, transcendental functions, `math.random` and insertion-ordered `pairs()` are the interpreter's. `cargo test -p luagee_aot` and `tools/wasm.sh aot` compare the two, and check that nothing a compiled program prints depends on

- **the hash key**: the corpora, the suites and the benchmarks run under two or three (`LUAGEE_AOT_SEED`);
- **the moment of a collection**: the conformance corpus, the LuaJIT cases, random loops and the programs for corner cases run again with a collection at every chance (`LUAGEE_AOT_STRESS`);
- **fuel**: everything is compiled with and without counting it; programs that do not observe garbage collection spend the exact same `u64` fuel (including mid-segment `vm.fuel_left()` host observations and exact `0..=exact_cost` exhaustion boundaries) across the interpreter and AOT (`--closed`, `--open`, `LUAGEE_AOT_LEAVE=1`), across hash keys, and across incremental GC stress;
- **the processor**: everything but the host's tests runs natively and as `wasm32-wasip1`, where pointers have half the size and no instruction of x86-64 can be relied on.

The generated Rust is the same on every run for the same sources and options. Multiplications and additions are never fused, whatever `target-cpu` allows. The address `tostring` shows of a table or function is deterministic, but not the interpreter's.

## Pinned Real-World Suites (34 Golden SHA-256 Pins)

All **17 pinned real-world suites** (15 extended suites via `tools/extended_suites.sh` plus 2 offline in-repo suites) and their **34 SHA-256 pins** (golden output/transcript digests and verified upstream archives) enforce bit-identical output and exact fuel consumption under `MathMode::Deterministic` across hash seeds (`Keys::hash` / `luagee_set_keys`), garbage collection stress modes (`GcStress::Off` vs `GcStress::Incremental`, or explicit `lua_gc` collection passes in C-API harnesses), cross-thread `Send` migration, cross-architecture WebAssembly (`wasm32-wasip1` under pinned `wasmtime`), C11 compilers and link modes (GCC + Clang against both `libluagee_capi.so` and `libluagee_capi.a`), and reference LuaJIT `-joff` / PUC Lua 5.1.5. The offline suites also run under `tools/wasm.sh corpus`.

| Suite | Upstream Repo & Pinned Commit | License & Storage | Enforced By | Golden SHA-256 Pin(s) | Golden Fuel | `udata_gc` |
|---|---|---|---|---|---|---|
| **Factorio Data-Stage** | `wube/factorio-data` @ `786a8fd717a95cffbcb7b26197eafa31ecdc778f` (+ `pkulchenko/serpent` @ `139fc18263bc5ffecc1729147891f1eb383046bf`) | Proprietary (`factorio-data`) + MIT (`serpent`); fetched to gitignored `temp/suites/` via `tools/suites/fetch_factorio.sh` | `tools/extended_suites.sh factorio` | `raw_pairs_sha256`: `6d17fe850ff604e0330f088e7d05fa2bfb773a5308a1d9de428cd73a98c10b3c`<br>`sorted_sha256` (= LuaJIT `-joff`): `356f3c80936ae75f2fcfbf179be72ed41a17c14e81e42f4aaf81adbc3480cf54` | `8323154` | — |
| **SupCom FAF Core** | `FAForever/fa` @ `6574f57722c92f53ba1b9479c6a819251df590c3` (10 modules: 4 unmodified pure Lua 5.1, 6 Moho Lua 5.0 normalized in-memory) | Game-derived / non-MIT; fetched to gitignored `temp/suites/faf/` via `tools/suites/fetch_faf.sh` | `crates/luagee/examples/faf_suite.rs` & `tools/extended_suites.sh faf` | `raw_pairs_sha256`: `039422df9b60670505aad7e8ae9e30b1bc14e494edbab9f5adf2e0da86920435`<br>`sorted_sha256` (= LuaJIT `-joff`): `0527512eeec90578aeacc8b22342d4863b37e3781ef79417d531094faf101914`<br>`ephemeron_sha256`: `de8b2b07e00483fa810519f4d550ac5ac898796bc66c05003d5281f952751c90` | `176331` | — |
| **FAF Patterns (Offline)** | Project-authored (`crates/luagee/tests/faf_patterns.rs`) | MIT (in-repo) | `cargo test -p luagee --test faf_patterns` & `tools/wasm.sh corpus` | `sha256`: `4737586562d74b142d8919bb28898520228a7daef55c62176c07f7469f3da387` | `34285` | — |
| **`kividb` Lua Scripting & Parallel Scripts** | `kividbio/kividb` @ `32ab92952867d518b26f541fc110ebf201fb561d` (`tests/luascripting.rs`, `tests/parallel_scripts.rs`) | AGPL-3.0; fetched to gitignored `temp/suites/kividb/` via `tools/suites/fetch_kividb.sh` (parsed at runtime; zero AGPL bytes in git) | `crates/luagee_mlua/examples/kividb_suite.rs` & `tools/extended_suites.sh kividb` | `transcript_sha256`: `15ae776c7501b8cf9ea8b901932724ecbcd0db4263ea8f9379a8ee6cb466fb41` | `13375` | — |
| **`bevy_mod_scripting` Lua ECS** | `makspll/bevy_mod_scripting` @ `002a7e4c91a1639ec2e28ce0d84bfa469d50b3cf` (50 unmodified upstream Lua test scripts + multi-script `Send` ECS sim) | MIT / Apache-2.0 dual-licensed; vendored with `LICENSE`, `PROVENANCE.md`, and `SHA256SUMS` under `crates/luagee_mlua/tests/suites/bevy_mod_scripting/` | `cargo test -p luagee_mlua --test bevy_mod_scripting` & `tools/wasm.sh corpus` | `sha256`: `225028a2d3b0b239ddb94513e4a2735d341b5cafe74a4224627883e233fb1bbe` | `50947` | — |
| **OpenRA Campaign & Missions (C-API)** | `OpenRA/OpenRA` @ `b70cab2b43d831039b21528ac88f46180ae02b88` (8 unmodified files: `utils.lua`, CnC & RA `campaign.lua`, 5 missions: `gdi01`, `gdi02`, `gdi03`, `nod01`, `soviet01`) | GPL-3.0; fetched to gitignored `temp/suites/openra/` via `tools/suites/fetch_openra.sh` (zero GPL bytes in git or Cargo crates) | `tools/suites/openra_capi_harness.c` & `tools/extended_suites.sh openra` | `sha256` (= LuaJIT `-joff` = Lua 5.1.5): `2e922667f3b548b5e0202806cce437cdac5ee2dcdc62f1e242a32ecf82908082` | `331873` | `597` |
| **Aergo Smart Contracts (C-API)** | `aergoio/aergo` @ `5d2e6c8f07ae3ff8ad6f29b9ba7dde9261fd431b` (16 unmodified contract test files: 14 common + `type_utf.lua` + `infiniteloop.lua`) | MIT; fetched to gitignored `temp/suites/aergo/` via `tools/suites/fetch_aergo.sh` (kept out of Cargo crates) | `tools/suites/aergo_capi_harness.c` & `tools/extended_suites.sh aergo` | `common_sha256` (= LuaJIT `-joff`): `14cd0766e97ce337758c6b8293729a4823f656cd2e0ae2821a8606108bd041b0`<br>`full_sha256`: `744e30d6143a9b5d0dd8dc58dab2afef0c94b540af69a039890fc14b04f874be` | `15537727` | `45` |
| **Luanti `builtin/common` Specs (C-API)** | `luanti-org/luanti` @ `27be9943c1542c40def678d8322c370c7a2a0746` (14 unmodified files: 8 `builtin/common` modules + 6 busted spec suites; 137 passing cases, 2 sandbox-skipped `string.dump` cases) | LGPL-2.1; fetched to gitignored `temp/suites/luanti/` via `tools/suites/fetch_luanti.sh` (zero LGPL bytes in git or Cargo crates) | `tools/suites/luanti_capi_harness.c` & `tools/extended_suites.sh luanti` | `sha256` (= LuaJIT `-joff` = Lua 5.1.5): `eb99fe9afa272233c322096cf7a7aeea4c757b8954227bed873bb6ed65c0cda9` | `27792362` | `25` |
| **RecoilEngine / SpringRTS (C-API)** | `beyond-all-reason/RecoilEngine` @ `931a873117ca3266d2b5cc3b4a711d5f7735905b` (5 unmodified modules: `vector.lua` 10,000 `newproxy`+`__mode="k"`+`__gc` recyclings, `table.lua`, `list.lua`, `actions.lua`, `callins.lua`) | GPL-2.0; fetched to gitignored `temp/suites/recoil/` via `tools/suites/fetch_recoil.sh` (zero GPL bytes in git or Cargo crates) | `tools/suites/recoil_capi_harness.c` & `tools/extended_suites.sh recoil` | `sha256` (= LuaJIT `-joff` = Lua 5.1.5): `e387d153391c779833d3f364c6875daf1cd81e4f252d82cf771e08b7ac2012ee` | `1511213` | `40` |

### Hard Invariants Checked Per Suite

- **Hash-key independence**: `Keys::hash` / `luagee_set_keys` Seed A vs Seed B must produce identical SHA-256 and exact fuel.
- **GC determinism & finalizer accounting**: `GcStress::Off` vs `GcStress::Incremental` (Rust suites) and normal vs `lua_gc(LUA_GCCOLLECT)` stress passes (C-API suites) must produce identical SHA-256; all C-API suites additionally assert `udata_created == udata_finalized` upon `lua_close` matching the pinned `udata_gc` count.
- **Cross-thread `Send` determinism (`kividb`, `bevy_mod_scripting`)**: migrating live `luagee_mlua::Lua` instances, `RegistryKey` caches, and `UserData` handles across OS threads (`std::thread::scope`) must produce bit-identical SHA-256 and exact fuel versus single-threaded execution.
- **Cross-architecture WASM determinism (Rust suites)**: native `x86-64` vs `wasm32-wasip1` under pinned `wasmtime` must produce bit-identical SHA-256 and exact fuel.
- **Cross-compiler & ABI link determinism (C-API suites)**: compiling each C11 harness with `-std=c11 -O2 -Wall -Wextra -Werror` under both GCC and Clang against both `libluagee_capi.so` and `libluagee_capi.a` must produce bit-identical SHA-256, exact fuel, and exact `udata_gc`.
- **Reference interpreter equivalence**: sorted/canonical SHA-256 must match `tools/ref/build.sh` LuaJIT `-joff` (Factorio, SupCom FAF, OpenRA, Aergo common, Luanti, RecoilEngine) and PUC Lua 5.1.5 (OpenRA, Luanti, RecoilEngine) byte-for-byte.

## Wave-2 External Suites

Run these with `tools/extended_suites.sh SUITE` or `tools/extended_suites.sh all`. [The source and Lua execution pins](../tools/suites/wave2/pins.json) are also shared with the macro benchmark runner. The suite runner verifies archive SHA-256 and stages selected regular files under the gitignored `temp/suites/wave2/` directory. Seven archives are GitHub codeload tarballs; Fennel uses a SourceHut commit fetched by Git and archived with `git -c tar.umask=0002 archive --format=tar --prefix=fennel/`.

Each Lua suite runs all eight combinations of native `x86-64` and `wasm32-wasip1`, hash seeds `A=[0,0]` and `B=[0x123456789abcdef0,0xfedcba9876543210]`, and default vs incremental collection (both keys use random seed `0`). SHA-256 matches across the entire matrix, and fuel and retained VM bytes match across seed and platform within each collection mode. The `mpv` C harness uses both C-API seeds and a stress mode that runs a full collection before each observer delivery across GCC and Clang, shared and static linkage, and `-std=c11 -O2 -Wall -Wextra -Werror`. Values below are default / stress pairs.

| Suite | Upstream commit | License | Archive SHA-256 | Golden transcript SHA-256 | Fuel | Retained VM bytes |
|---|---|---|---|---|---:|---:|
| `libdeflate` | `safeteeWoW/LibDeflate@afc3b78d12fb3bcfa6b21e5332031ad3d7572e19` | Zlib | `49c0e8a6ab522dd6a6345e9fc7f4f9d6049a8867502077ec83bb1f47d8e00dc1` | `7eb02a9b32895803a7cde9afdd4d077a75d5fd45b2d14ca007f8f63abe8dc529` | 223175471 / 223175471 | 14506498 / 6629975 |
| `fennel` | `technomancy/fennel@47935d4decc61856431e02a6ade29240b0e61c43` | MIT | `b2940e0fc70975c6142a526342de19d95bedcd37caf54739acdbd625232f89a1` | `4b768d8560c1ff4e40a3b2f4d6ad91cce52668c42f2a249f94532de172641fa1` | 80176045 / 80176045 | 10022304 / 4205724 |
| `mlcache` | `thibaultcha/lua-resty-mlcache@3daa9c44de5745a408e18608af32cb0615493416` | MIT | `714c760f77723e56e3321595cbef2ebcdf7807787f18016dc55199c41047b183` | `c6d30163377f8919ddfaf616825ddee88a16a77d39912dc9ae724b6e98812420` (canonical) | 989469 / 983317 | 213368 / 196392 |
| `jumper` | `Yonaba/Jumper@441176b33536f5cc0e915b93c9ab1aa3632aa2a0` | MIT | `a1c763f906ee1248a7baff66d7930ccb6cb37587f74f02225c6d1d8da3ad6a3d` | `03d02636480e1c321df6bcd9a5f8dbcc119ec89fd2e486f057a4ff1918428e19` | 9673373 / 9673373 | 1980031 / 1471868 |
| `teal` | `teal-language/tl@28b9e8148adf3aaec029c753c96034adcfd86c6b` | MIT | `f74be2c67d131c9008b2e4d3a439b17c569a03b95edbf1715c53ff0038cd4aaa` | `dc040c889a13074d55509133b70473e239efe81e98cd850ed4a4479c29c0c559` | 3460418 / 3460418 | 6360206 / 3724587 |
| `inspect` | `kikito/inspect.lua@a8ca3120dfec48801036eaeff9335ab7a096dd24` | MIT | `01f8a177fe50f3e004d5d9a5b1b7fdd979159db51f5d542f7e0ff0f165137cd9` | `5731a79f40cbf57ec52df24bac64b2f3146dfca6f8c87afac7a2c5bb3d85791d` | 10751639 / 10751639 | 969101 / 323393 |
| `awesome` | `awesomeWM/awesome@1a5163ebd2b0c92f0dd19ab9e02762b05f629a80` | GPL-2.0-or-later | `b2940c5d9340ade9c9e8b450deaed09e87d9a074448b79d8c345abd21abfa6b8` | `c3a0b22e55da90c8e99420e34bdbed6bd9fe224584a14629ecf201557ecd7641` | 97150 / 103483 | 179874 / 159295 |
| `mpv` | `mpv-player/mpv@6a981983120a7008d206bfd754837749ab8ea128` | GPL-2.0-or-later with an LGPL-2.1-or-later build subset | `2be7bdff35903dd20e050b4ece4a31eb301f746c543238ef8fb5219bd2d70142` | `e8d9bd09a5ed5e36a3e993276ee81e7293cb41173f292557169bc80adba0d9e0` | 2571 / 2571 | 100531 / 91968 |

All eight suites match the recorded digest against the pinned LuaJIT interpreter; LibDeflate, Jumper, Teal, AwesomeWM, and mpv also match under PUC Lua 5.1.5. The `mlcache` and `inspect` profiles exercise `string.buffer`.

- **LibDeflate**: checks four raw and zlib reference streams (including the 32 KiB dictionary), WeakAuras print encoding, and five level-5 raw/zlib round trips covering 65,535- and 65,537-byte boundary fixtures plus WeakAuras and Total RP 3 exports. Python `zlib` independently decodes all ten compressed outputs back to the original bytes.
- **Fennel**: builds `fennel.lua` with the pinned PUC Lua 5.1.5 source archive (`2640fc56a795f29d28ef15e13c34a47e223960b0240e8cb0a82d9b0738695333`) and checks the generated module against `7d67db39a0736a1411fe7fdab7588a421fabe12385418a8fb997114bd16cea8d`. Six upstream modules compile and pass `loadstring` and two parser fixtures produce the expected errors. PUC Lua's `%q` formats some control bytes differently in the generated source, yielding the separate digest `dc7e417f520a66b94dcf835e2e3e2fbbd380b6b260d524c4bb266edc4a9c1d0b`.
- **mlcache**: exercises the real L2 `lj_serialize` path, yields through L3 `xpcall` and L1 `pcall`, and checks that the weak-value LRU instance map releases a cache with no live owners. The raw `luagee` stdout pin is `ddf8d0aae4cd34ec7dc2b9c07aa4b72abe374bcdc2f056cedab6a131b5a636f9` (LuaJIT may emit that digest or `873659e34f64385846813df32346c6753eaa0a39ac714ef80f0f882a42f460d7` as its map key order varies). The canonical transcript retains the exact array wire record and decoded map values and omits the single raw `MAP_WIRE` record; each engine decodes both producers' actual map and array records through L2.
- **Jumper**: runs 112 Telescope specs and 30 A* plus 30 JPS queries with exact ordered paths. The staged `specs/pathfinder_specs.lua` replaces one backtick with an apostrophe in an escaped test title; the staged heap spec seeds the heap with a number, checks that `push(false)` leaves it unchanged, and retains upstream error assertions for incomparable inputs.
- **Teal & Inspect**: Teal runs all eight generation specs and compiles Teal's own `util.tl` and `attributes.tl` targeting Lua 5.1. Inspect runs 47 applicable upstream specs and 40 renders of the 2,000-entry `perf.lua` table via the mutable buffer path (excluding the optional FFI case and `rawlen` cases).
- **AwesomeWM**: runs 28 upstream specs across `gears.object`, `gears.cache`, and `gears.sort.topological`, plus two added probes pinning signal delivery through `newproxy(true)` finalization and an ordered DAG traversal with its cycle witness.
- **mpv**: runs unmodified `assdraw.lua` and `options.lua` against a deterministic C11 host. The nine-event transcript includes ASS drawing output, typed option updates, and sorted keys delivered to a registry-pinned property observer; both reference engines link their static libraries into the same C harness.
