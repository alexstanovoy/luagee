#!/usr/bin/env bash
# Builds all external Lua runtime runners from docs/benchmarks.md into temp/engines/
# (completely outside the root Cargo workspace so zero dependencies enter luagee's crates).
#
#   tools/bench/engines/build.sh
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
root=$(cd -- "$here/../../.." && pwd -P)
src_dir="$root/temp/engines-src"
build_dir="$root/temp/engines-build"
target_dir="$root/temp/engines-target"
out_dir="$root/temp/engines"

mkdir -p "$src_dir" "$build_dir" "$out_dir"

# 1. Pinned reference interpreters (LuaJIT 2.1 + PUC-Rio Lua 5.1.5)
"$root/tools/ref/build.sh"

# 2. Crates.io Rust Lua VMs + mlua (Luau 0.748)
cargo build --release --manifest-path "$here/Cargo.toml" --target-dir "$target_dir"
for bin in luau_runner luars_runner remedy_lua_runner dellingr_runner omnilua_runner \
           rilua_runner moonseed_runner piccolo_runner lunita_runner slew_runner; do
    cp "$target_dir/release/$bin" "$out_dir/$bin"
done

# 3. moo 1.4.0 (11b41dd, C++ fixed-point Luau fork)
if [ ! -d "$src_dir/moo/.git" ]; then
    git clone --filter=blob:none https://github.com/mas-bandwidth/moo.git "$src_dir/moo"
    git -C "$src_dir/moo" checkout 11b41dd
fi
cmake -S "$src_dir/moo" -B "$src_dir/moo/build" \
    -DCMAKE_BUILD_TYPE=Release -DLUAU_BUILD_TESTS=OFF -DLUAU_BUILD_CLI=ON \
    -DCMAKE_CXX_FLAGS="-O3 -ffp-contract=off" -DCMAKE_C_FLAGS="-O3 -ffp-contract=off"
cmake --build "$src_dir/moo/build" --target Luau.VM Luau.Compiler Luau.Ast Luau.Common -j"${CARGO_BUILD_JOBS:-4}"
g++ -std=c++17 -O3 -ffp-contract=off -Wall -Wextra \
    -I"$src_dir/moo/VM/include" -I"$src_dir/moo/Compiler/include" \
    -I"$src_dir/moo/Ast/include" -I"$src_dir/moo/Common/include" \
    -I"$src_dir/moo/extern/fixed/include" \
    "$here/moo_runner.cpp" \
    "$src_dir/moo/build/libLuau.Compiler.a" \
    "$src_dir/moo/build/libLuau.Ast.a" \
    "$src_dir/moo/build/libLuau.VM.a" \
    "$src_dir/moo/build/libLuau.Bytecode.a" \
    "$src_dir/moo/build/libLuau.Common.a" \
    "$src_dir/moo/build/libMoo.Fixed.a" \
    -lm -o "$out_dir/moo_runner"

# 4. rustia 0.2 (04e148c, deterministic Rust Luau interpreter)
if [ ! -d "$src_dir/rustia/.git" ]; then
    git clone --filter=blob:none https://github.com/slowchop/rustia.git "$src_dir/rustia"
    git -C "$src_dir/rustia" checkout 04e148c
fi
mkdir -p "$build_dir/rustia/src"
cat > "$build_dir/rustia/Cargo.toml" <<'TOML'
[workspace]
resolver = "3"

[package]
name = "rustia-runner"
version = "0.1.0"
edition = "2024"
publish = false

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1

[dependencies]
rustia = { path = "../../engines-src/rustia/crates/rustia" }
TOML
cp "$here/rustia_runner.rs" "$build_dir/rustia/src/main.rs"
cargo build --release --manifest-path "$build_dir/rustia/Cargo.toml" --target-dir "$target_dir"
cp "$target_dir/release/rustia-runner" "$out_dir/rustia_runner"

# 5. Zenroom 5.38.1 (275325b, C Lua 5.4 with LUA_32BITS=1)
if [ ! -d "$src_dir/zenroom/.git" ]; then
    git clone --filter=blob:none https://github.com/dyne/Zenroom.git "$src_dir/zenroom"
    git -C "$src_dir/zenroom" checkout 275325b
fi
if ! command -v xxd >/dev/null 2>&1; then
    mkdir -p "$root/temp/bin"
    cat > "$root/temp/bin/xxd" <<'PY'
#!/usr/bin/env python3
import re, sys
assert sys.argv[1] == "-i"
path = sys.argv[2]
data = open(path, "rb").read()
ident = re.sub(r"[^A-Za-z0-9_]", "_", path)
print(f"unsigned char {ident}[] = {{")
for i in range(0, len(data), 12):
    print("  " + ", ".join(f"0x{b:02x}" for b in data[i:i+12]) + ",")
print("};")
print(f"unsigned int {ident}_len = {len(data)};")
PY
    chmod +x "$root/temp/bin/xxd"
    export PATH="$root/temp/bin:$PATH"
fi
make -C "$src_dir/zenroom" linux-lib RELEASE=1
gcc -std=c11 -O3 -Wall -Wextra \
    -I"$src_dir/zenroom/src" -I"$src_dir/zenroom/lib/lua54/src" \
    "$here/zenroom_runner.c" \
    -L"$src_dir/zenroom" -Wl,-rpath,"$src_dir/zenroom" -lzenroom -lm \
    -o "$out_dir/zenroom_runner"

echo "Built all external engine runners in $out_dir"
