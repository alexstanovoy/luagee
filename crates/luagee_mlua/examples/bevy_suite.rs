//! Runs the vendored MIT-licensed `bevy_mod_scripting` Lua ECS test suite on `wasm32-wasip1`
//! (and native) under `tools/wasm.sh corpus`, asserting bit-identical golden SHA-256 determinism.

#![forbid(unsafe_code)]

#[path = "../tests/bevy_mod_scripting.rs"]
mod bevy_mod_scripting;

fn main() {
    bevy_mod_scripting::contracts();
}
