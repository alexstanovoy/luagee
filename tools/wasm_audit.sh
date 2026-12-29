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

audit_hidden_std_imports() {
    local crate=$1 file=$2 check_sync_group=$3
    local hit
    while IFS= read -r hit; do
        report "$crate/$file:${hit%%:*}: a grouped std import hides its paths from this audit: name each path"
    done < <(grep -nE '\b(std|core|alloc)::\{' "$file" || true)
    if [ "$check_sync_group" = 1 ]; then
        while IFS= read -r hit; do
            report "$crate/$file:${hit%%:*}: a grouped std::sync/thread import hides its items from this audit: name each path"
        done < <(grep -nE '\b(std|core|alloc)::(sync|thread)::\{' "$file" || true)
    else
        while IFS= read -r hit; do
            report "$crate/$file:${hit%%:*}: a grouped std::thread import hides its items from this audit: name each path"
        done < <(grep -nE '\b(std|core|alloc)::thread::\{' "$file" || true)
    fi
    while IFS= read -r hit; do
        report "$crate/$file:${hit%%:*}: a bare or aliased std/sync/thread/collections import hides its paths from this audit: name each path"
    done < <(grep -nE '\buse[[:space:]]+(::)?(std|core|alloc)(::(sync|thread|collections))?[[:space:]]*(;|as\b)' "$file" || true)
    while IFS= read -r hit; do
        report "$crate/$file:${hit%%:*}: a glob std import hides its paths from this audit: name each path"
    done < <(grep -nE '\b(std|core|alloc)(::[a-z_0-9]+)*::\*' "$file" || true)
}

# In allowlisted `luagee_aot_rt` files, every non-comment `HashMap` reference must either call
# `with_hasher`/`with_capacity_and_hasher` or name an explicit 3rd hasher parameter (not `_`).
audit_explicit_hashmap_file() {
    local file=$1
    awk '
        function is_ident(ch) {
            return ch ~ /[A-Za-z0-9_]/
        }
        function check_occ(s, pos,    rest, len, i, ch, prev, angle, paren, bracket, brace, commas, arg3) {
            rest = substr(s, pos + 7)
            sub(/^[[:space:]]+/, "", rest)
            if (rest ~ /^::(with_hasher|with_capacity_and_hasher)([^A-Za-z0-9_]|$)/) {
                return 1
            }
            if (rest ~ /^::</) {
                rest = substr(rest, 4)
            } else if (rest ~ /^</) {
                rest = substr(rest, 2)
            } else {
                return 0
            }
            angle = 1; paren = 0; bracket = 0; brace = 0; commas = 0; arg3 = ""
            len = length(rest)
            prev = ""
            for (i = 1; i <= len; i++) {
                ch = substr(rest, i, 1)
                if (ch == "<") {
                    angle++
                } else if (ch == ">" && prev != "-") {
                    angle--
                    if (angle == 0) {
                        gsub(/^[[:space:]]+|[[:space:]]+$/, "", arg3)
                        return (commas == 2 && arg3 != "" && arg3 != "_")
                    }
                } else if (ch == "(") {
                    paren++
                } else if (ch == ")" && paren > 0) {
                    paren--
                } else if (ch == "[") {
                    bracket++
                } else if (ch == "]" && bracket > 0) {
                    bracket--
                } else if (ch == "{") {
                    brace++
                } else if (ch == "}" && brace > 0) {
                    brace--
                } else if (ch == "," && angle == 1 && paren == 0 && bracket == 0 && brace == 0) {
                    commas++
                    prev = ch
                    continue
                }
                if (commas == 2 && angle >= 1) {
                    arg3 = arg3 ch
                }
                prev = ch
            }
            return 0
        }
        /^[[:space:]]*\/\// { next }
        {
            line = $0
            n = length(line)
            for (p = 1; p + 6 <= n; p++) {
                if (substr(line, p, 7) == "HashMap") {
                    before = (p == 1) ? "" : substr(line, p - 1, 1)
                    after = (p + 7 > n) ? "" : substr(line, p + 7, 1)
                    if (!is_ident(before) && !is_ident(after)) {
                        if (!check_occ(line, p)) {
                            print NR ":" line
                            break
                        }
                    }
                }
            }
        }
    ' "$file"
}

audit_strict_crate() {
    local crate=$1 fs_file=${2:-} check_sync_group=${3:-1}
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
            audit_hidden_std_imports "$crate" "$file" "$check_sync_group"
            while IFS= read -r hit; do
                report "$crate/$file:${hit%%:*}: ${hit#*:} (a host clock, host randomness, a seeded-by-the-OS hash map, or thread state)"
            done < <(grep -noE '\b(HashMap|HashSet|RandomState|DefaultHasher|Instant|SystemTime|thread_local|getrandom)\b' "$file" || true)
        done < <(git ls-files --cached --others --exclude-standard '*.rs' | grep -vE '(^|/)tests(_[^/]+)?\.rs$')
        exit "$bad"
    ) || bad=1
}

audit_strict_crate luagee_core loader/folder.rs 1
audit_strict_crate luagee_syntax "" 1
# `luagee/src/vm/coroutine.rs` has an inline `#[cfg(test)]` grouped `std::sync` import.
audit_strict_crate luagee "" 0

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
        audit_hidden_std_imports luagee_mlua "$file" 1
        while IFS= read -r hit; do
            report "luagee_mlua/$file:${hit%%:*}: ${hit#*:} (a host clock, host randomness, a seeded-by-the-OS hash map, or thread state)"
        done < <(grep -noE '\b(HashMap|HashSet|RandomState|DefaultHasher|Instant|SystemTime|thread_local|getrandom)\b' "$file" || true)
    done < <(git ls-files --cached --others --exclude-standard '*.rs' | grep -vE '(^|/)tests(_[^/]+)?\.rs$')
fi

# Audit `luagee_aot_rt` with narrow, explicit allowlists ONLY for standalone executable process-runner code:
# - `rt/gen.rs`: standalone process entry point, env config, runtime stack thread, stdout/exit (`env|io|process|thread`)
# - `rt/dynamic/load.rs`: `fs`-gated standalone process `LUAGEE_AOT_PATH` folder loader (`env|path`)
# - `rt/mod.rs`: `send`-gated native non-wasm stack-floor thread-id check ONLY (`std::thread::current` / `ThreadId`)
# - `rt/facts.rs` and `rt/dynamic/compile.rs`: `std::collections::HashMap` ONLY with an explicit deterministic hasher
if [ ! -d "$here/crates/luagee_aot_rt/src" ]; then
    report "luagee_aot_rt: expected source directory is missing ($here/crates/luagee_aot_rt/src)"
else
    (
        cd "$here/crates/luagee_aot_rt/src"
        aot_allowed="$allowed|array|future|pin|ptr|rc|task"
        while IFS= read -r file; do
            extra=
            case "$file" in
                rt/gen.rs) extra='|env|io|process|thread' ;;
                rt/dynamic/load.rs) extra='|env|path' ;;
                rt/mod.rs) extra='|thread' ;;
            esac
            while IFS= read -r hit; do
                report "luagee_aot_rt/$file:$hit: std::${hit##*std::} is outside what luagee_aot_rt may use"
            done < <(grep -noE '\b(std|core|alloc)::[a-z_0-9]+' "$file" | grep -vE ":(std|core|alloc)::($aot_allowed$extra)$" || true)
            if [ "$file" = "rt/mod.rs" ]; then
                while IFS= read -r hit; do
                    report "luagee_aot_rt/$file:$hit: only std::thread::current and ThreadId are permitted in rt/mod.rs"
                done < <(grep -noE '\b(std|core|alloc)::thread::[A-Za-z_0-9]+' "$file" | grep -vE '::thread::(current|ThreadId)$' || true)
            fi
            while IFS= read -r hit; do
                report "luagee_aot_rt/$file:$hit: only Arc, Mutex, MutexGuard, PoisonError, and atomics are permitted from std::sync in luagee_aot_rt"
            done < <(grep -noE '\b(std|core|alloc)::sync::[A-Za-z_0-9]+' "$file" | grep -vE '::sync::(Arc|Mutex|MutexGuard|PoisonError|atomic)$' || true)
            audit_hidden_std_imports luagee_aot_rt "$file" 1
            while IFS= read -r hit; do
                report "luagee_aot_rt/$file:${hit%%:*}: ${hit#*:} (a host clock, host randomness, a seeded-by-the-OS hash map, or thread state)"
            done < <(grep -noE '\b(HashSet|RandomState|DefaultHasher|Instant|SystemTime|thread_local|getrandom)\b' "$file" || true)
            case "$file" in
                rt/facts.rs|rt/dynamic/compile.rs)
                    while IFS= read -r hit; do
                        report "luagee_aot_rt/$file:${hit%%:*}: ${hit#*:} (HashMap must use Map alias, an explicit 3rd hasher parameter, or with_hasher/with_capacity_and_hasher)"
                    done < <(audit_explicit_hashmap_file "$file" || true)
                    while IFS= read -r hit; do
                        report "luagee_aot_rt/$file:${hit%%:*}: ${hit#*:} uses default RandomState; pass an explicit deterministic hasher"
                    done < <(grep -noE '\bMap::(new|with_capacity)\b' "$file" || true)
                    ;;
                *)
                    while IFS= read -r hit; do
                        report "luagee_aot_rt/$file:${hit%%:*}: ${hit#*:} (use BTreeMap or an explicit deterministic hasher)"
                    done < <(grep -noE '\bHashMap\b' "$file" || true)
                    ;;
            esac
        done < <(git ls-files --cached --others --exclude-standard '*.rs' | grep -vE '(^|/)tests(_[^/]+)?\.rs$')
        exit "$bad"
    ) || bad=1
fi
[ "$bad" = 0 ] && echo "wasm_audit: the library uses no host clock, environment, threads or randomness"
exit "$bad"
