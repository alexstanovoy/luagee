#!/usr/bin/env bash
# The library asks the host for nothing a wasm host may lack, and nothing that would make it nondeterministic: no
# clock, environment, threads, process, network or host randomness (std::time, std::env, std::thread, ...), and no
# files outside the `fs` feature's folder loader (crates/luagee_core/src/loader/folder.rs). Every std path the
# library names must be on the list below, which grows only by a reviewed edit. Fails naming each line that breaks
# the rule.
#
#   tools/wasm_audit.sh
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
allowed='any|f64|borrow|boxed|cell|char|cmp|collections|convert|error|fmt|hash|iter|marker|mem|num|ops|option|result|slice|str|string|sync|vec'
files_only='fs|io|os|path'
bad=0
report() { echo "wasm_audit: $1"; bad=1; }

audit_strict_crate() {
    local crate=$1 fs_file=${2:-}
    local dir="$here/crates/$crate/src"
    if [ ! -d "$dir" ]; then
        report "$crate: expected source directory is missing ($dir)"
        return 1
    fi
    (
        cd "$dir"
        # Test modules (`tests.rs`, `tests_*.rs`) are no part of the library.
        while IFS= read -r file; do
            extra=
            [ -n "$fs_file" ] && [ "$file" = "$fs_file" ] && extra="|$files_only"
            while IFS= read -r hit; do
                report "$crate/$file:$hit: std::${hit##*std::} is outside what the library may use"
            done < <(grep -noE '\b(std|core|alloc)::[a-z_0-9]+' "$file" | grep -vE ":(std|core|alloc)::($allowed$extra)$" || true)
            while IFS= read -r hit; do
                report "$crate/$file:$hit: only Arc and atomics are permitted from std::sync in $crate"
            done < <(grep -noE '\b(std|core|alloc)::sync::[A-Za-z_0-9]+' "$file" | grep -vE '::sync::(Arc|atomic)$' || true)
            while IFS= read -r hit; do
                report "$crate/$file:${hit%%:*}: a grouped std import hides its paths from this audit: name each path"
            done < <(grep -nE '\b(std|core|alloc)::\{' "$file" || true)
            while IFS= read -r hit; do
                report "$crate/$file:${hit%%:*}: ${hit#*:} (a host clock, host randomness, a seeded-by-the-OS hash map, or thread state)"
            done < <(grep -noE '\b(HashMap|HashSet|RandomState|DefaultHasher|Instant|SystemTime|thread_local|getrandom)\b' "$file" || true)
        done < <(git ls-files --cached --others --exclude-standard '*.rs' | grep -vE '(^|/)tests(_[^/]+)?\.rs$')
        exit "$bad"
    ) || bad=1
}

audit_strict_crate luagee_core loader/folder.rs
audit_strict_crate luagee_syntax
audit_strict_crate luagee

if [ ! -d "$here/crates/luagee_mlua/src" ]; then
    report "luagee_mlua: expected source directory is missing ($here/crates/luagee_mlua/src)"
else
    cd "$here/crates/luagee_mlua/src"
    while IFS= read -r file; do
        while IFS= read -r hit; do
            report "luagee_mlua/$file:$hit: std::${hit##*std::} is outside what the library may use"
        done < <(grep -noE '\b(std|core|alloc)::[a-z_0-9]+' "$file" | grep -vE ":(std|core|alloc)::($allowed)$" || true)
        while IFS= read -r hit; do
            report "luagee_mlua/$file:$hit: only Arc, Mutex, RwLock, TryLockError, and atomics are permitted from std::sync in luagee_mlua"
        done < <(grep -noE '\b(std|core|alloc)::sync::[A-Za-z_0-9]+' "$file" | grep -vE '::sync::(Arc|Mutex|RwLock|RwLockReadGuard|RwLockWriteGuard|TryLockError|atomic)$' || true)
        while IFS= read -r hit; do
            report "luagee_mlua/$file:${hit%%:*}: a grouped std import hides its paths from this audit: name each path"
        done < <(grep -nE '\b(std|core|alloc)::\{' "$file" || true)
        while IFS= read -r hit; do
            report "luagee_mlua/$file:${hit%%:*}: ${hit#*:} (a host clock, host randomness, a seeded-by-the-OS hash map, or thread state)"
        done < <(grep -noE '\b(HashMap|HashSet|RandomState|DefaultHasher|Instant|SystemTime|thread_local|getrandom)\b' "$file" || true)
    done < <(git ls-files --cached --others --exclude-standard '*.rs' | grep -vE '(^|/)tests(_[^/]+)?\.rs$')
fi
[ "$bad" = 0 ] && echo "wasm_audit: the library uses no host clock, environment, threads or randomness"
exit "$bad"
