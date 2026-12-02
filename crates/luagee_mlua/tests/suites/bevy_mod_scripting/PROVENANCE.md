# `bevy_mod_scripting` Lua test suite

- Source: https://github.com/makspll/bevy_mod_scripting, branch `main` at commit
  `002a7e4c91a1639ec2e28ce0d84bfa469d50b3cf` (2026-11-30).
- License: Dual-licensed under Apache-2.0 OR MIT (Copyright (c) 2022 Maksymilian Mozolewski);
  upstream `LICENSE-MIT` is vendored verbatim here as `LICENSE`.
- Checksums: `SHA256SUMS` lists the exact SHA-256 digest of `LICENSE` and all 50 vendored `.lua`
  test files copied byte-for-byte from upstream `assets/tests/`.

These 50 scripts cover the pure Lua 5.1 subset of `bevy_mod_scripting`'s integration tests:
- `Vec3` / `Quat` math and metamethod operators (`add`, `sub`, `mul`, `div`, `mod`, `unm`, `eq`)
- Reflected `Vec`, `HashMap`, `HashSet`, and struct field/method bindings (`push`, `pop`, `insert`,
  `remove`, `clear`, `len`, `set`, `hashmap`, `map_get`, `construct`, `new_constructor`, `vec_order`)
- ECS world operations (`get_component`, `has_component`, `insert_component`, `remove_component`,
  `get_resource`, `has_resource`, `remove_resource`, `despawn`, `despawn_recursive`, `get_parent`,
  `get_children`, `push_children`, `insert_children`)
- ECS queries (`query/*`) and dynamic component registration (`register_new_component/*`)
- Events, observers, script lifecycle, variadics, callback-to-dynamic-function, cross-script
  exports, and live script hot-reload (`register_new_event`, `trigger_event`, `add_observer`,
  `lifecycle`, `export`, `export_reload`, `callback_to_dynamic_function`, `variadics`, `globals`,
  `api_availability`).

`tests/bevy_mod_scripting.rs` (and `examples/bevy_suite.rs` under `wasm32-wasip1` in
`tools/wasm.sh corpus`) executes all 50 scripts unmodified against a pure-Rust, zero-dependency
deterministic mock-ECS host built over `luagee_mlua`, verifying bit-identical golden SHA-256 hashes
across hash seeds, `GcStress::Incremental`, cross-thread `Send` migration, and `wasm32-wasip1`.
