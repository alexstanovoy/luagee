#!/usr/bin/env bash
# Downloads pinned, SHA-256-verified Supreme Commander: Forged Alliance Forever (FAForever/fa) core Lua modules
# into gitignored `temp/suites/faf/` (never vendored into git or any Cargo package because FAForever/fa is
# game-derived / non-MIT).
#
#   tools/suites/fetch_faf.sh
#
# Refuses any file whose SHA-256 does not match its pinned checksum. Prints the fetched root directory.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
suites=$here/temp/suites
faf_dir=$suites/faf

# FAForever/fa develop (2026-12-01)
faf_commit=6574f57722c92f53ba1b9479c6a819251df590c3
faf_base=https://raw.githubusercontent.com/FAForever/fa/$faf_commit

# Pinned file manifest: "<sha256>  <relative-path>"
# - Unmodified pure Lua 5.1 modules: repr.lua, dkson.lua, SingleEvent.lua, MultiEvent.lua
# - Moho Lua 5.0 modules (table prealloc `{&H &A}`, `for k, v in tbl do`, implicit vararg `arg`):
#   class.lua, trashbag.lua, utils.lua, setutils.lua, Subject.lua, observable.lua
read -r -d '' manifest <<'EOF' || true
ce2fa656211882e832dc113f13202b1abbf3980cec8579be63bfae46c149e102  lua/system/class.lua
df7b6ffd9fb19b3b9d83510bce4790d2742b73ec412a856a47e6304a7e73fd92  lua/system/trashbag.lua
143c2dc5c0214bb8f222ff214f122069a7c90b998531ed22a858d6327b8faa2e  lua/system/utils.lua
8f5e95e2070edce6c5a2d19b30557d6722c38eeebdaa93ea6022f34935d58c99  lua/system/repr.lua
283e990180dca884a12d4ed97c8eb5a8588854c060f97941d0c2efedae9f39bd  lua/system/dkson.lua
9fde3d8cc05ea539e91124cef2633d57c4557192aa2311ac3cde2d91e3c08a6e  lua/system/SingleEvent.lua
8f3b6b0851514b2abba2c931e25c8f42ece9c4b9c0218d1825f11ef515ebfa75  lua/system/MultiEvent.lua
c9edd90c2b9c41a20b7187b7b26c661c02eab264a139fedac3abddea0eff0e52  lua/system/setutils.lua
6dabd74e704ccc0eeffe5675b906d75d0ae591e0a8fdb05ed5930cae1683eb4a  lua/shared/Subject.lua
c11f5332abd8b2f75bd6420d2fa0fbc40d188b3fb18a74df6cb14505e7fa786f  lua/shared/observable.lua
EOF

verify_dir() {
    local dir=$1
    (cd "$dir" && printf '%s\n' "$manifest" | sha256sum --check --quiet --status)
}

if [ ! -d "$faf_dir" ] || ! verify_dir "$faf_dir"; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/faf.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    while read -r expected rel; do
        [ -n "$expected" ] || continue
        mkdir -p "$fresh/$(dirname -- "$rel")"
        url=$faf_base/$rel
        curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
            --output "$fresh/$rel" "$url" >&2
        if ! echo "$expected  $fresh/$rel" | sha256sum --check --quiet --status; then
            echo "fetch_faf.sh: $url does not match pinned sha256 $expected; refusing it" >&2
            exit 1
        fi
    done <<< "$manifest"
    rm -rf -- "$faf_dir"
    mv -T -- "$fresh" "$faf_dir"
    trap - EXIT
fi

echo "$faf_dir"
