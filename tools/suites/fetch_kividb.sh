#!/usr/bin/env bash
# Downloads pinned, SHA-256-verified upstream `kividbio/kividb` Lua scripting and parallel-script test files
# into gitignored `temp/suites/kividb/` (never vendored into git or any Cargo package because `kividb` is AGPL-3.0).
#
#   tools/suites/fetch_kividb.sh
#
# Refuses any file whose SHA-256 does not match its pinned checksum. Prints the fetched root directory.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
suites=$here/temp/suites
kivi_dir=$suites/kividb

# kividbio/kividb master (2026-12-01, AGPL-3.0)
kivi_commit=32ab92952867d518b26f541fc110ebf201fb561d
kivi_base=https://raw.githubusercontent.com/kividbio/kividb/$kivi_commit

read -r -d '' manifest <<'EOF' || true
2d9823771d7b0479d2a410857e7fad6b06b616006322876b2dfacdc1ff6feeb2  tests/luascripting.rs
31748fc8c86e8c6d7528353f7a838aecf0b3e25c97c23f9e55af4f6d877b1705  tests/parallel_scripts.rs
EOF

verify_dir() {
    local dir=$1
    (cd "$dir" && printf '%s\n' "$manifest" | sha256sum --check --quiet --status)
}

if [ ! -d "$kivi_dir" ] || ! verify_dir "$kivi_dir"; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/kividb.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    while read -r expected rel; do
        [ -n "$expected" ] || continue
        mkdir -p "$fresh/$(dirname -- "$rel")"
        url=$kivi_base/$rel
        curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
            --output "$fresh/$rel" "$url" >&2
        if ! echo "$expected  $fresh/$rel" | sha256sum --check --quiet --status; then
            echo "fetch_kividb.sh: $url does not match pinned sha256 $expected; refusing it" >&2
            exit 1
        fi
    done <<< "$manifest"
    rm -rf -- "$kivi_dir"
    mv -T -- "$fresh" "$kivi_dir"
    trap - EXIT
fi

echo "$kivi_dir"
