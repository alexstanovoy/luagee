#!/usr/bin/env bash
# Mutation testing for the luagee workspace (luagee + luagee_capi) via cargo-mutants, using .cargo/mutants.toml.
#
#   tools/mutants.sh check [ARGS...]         validate .cargo/mutants.toml and list mutants without running tests
#   tools/mutants.sh diff [BASE] [ARGS...]   run mutants only on lines changed since BASE (default: HEAD)
#   tools/mutants.sh critical [ARGS...]      run mutants on security/correctness-critical modules
#                                            (limits, host, vm/gc, heap, number/det)
#   tools/mutants.sh all [ARGS...]           run mutants across the entire workspace (or narrow with -p <crate>)
#
# Environment:
#   MUTANTS_JOBS=N      parallel cargo-mutants workers (default: min(4, max(1, nproc / 4)); overridden by --jobs/-j)
#   CARGO_TARGET_DIR    when set, per-worker scratch build trees (and their isolated target/ dirs) are placed under
#                       a per-run directory in $CARGO_TARGET_DIR/mutants-scratch (cleaned on exit) so parallel
#                       workers never clobber a shared target directory
#
# Uses cargo-mutants from PATH when installed; otherwise downloads a pinned, sha256-verified Linux x86_64 release
# archive into temp/tools/cargo-mutants/. Nothing runs before the archive checksum matches.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$here"
tools=$here/temp/tools/cargo-mutants

mutants_version=v27.1.0
mutants_archive=cargo-mutants-x86_64-unknown-linux-gnu.tar.gz
mutants_url=https://github.com/sourcefrog/cargo-mutants/releases/download/$mutants_version/$mutants_archive
mutants_sha256=dfe6dc37d0342c891d2829b5a695aa57c2d0edecef7e7d0399a30cc6e206411e

diff_file=
run_scratch=
cleanup() {
    [ -z "$diff_file" ] || rm -f -- "$diff_file"
    [ -z "$run_scratch" ] || rm -rf -- "$run_scratch"
}
trap cleanup EXIT

# Resolves cargo-mutants from PATH or fetches the pinned Linux x86_64 binary into temp/tools/cargo-mutants/.
# The versioned folder appears only after its archive checksum matches, so an existing folder holds a verified tool.
cargo_mutants_bin() {
    if command -v cargo-mutants >/dev/null 2>&1; then
        command -v cargo-mutants
        return 0
    fi
    local os arch
    os=$(uname -s)
    arch=$(uname -m)
    if [ "$os" != "Linux" ] || [ "$arch" != "x86_64" ]; then
        echo "mutants.sh: cargo-mutants is not in PATH and prebuilt downloads only support Linux x86_64 (found $os $arch); install it with 'cargo install --locked cargo-mutants'" >&2
        exit 1
    fi
    local kept=$tools/$mutants_version
    if [ ! -d "$kept" ]; then
        mkdir -p "$tools"
        local fresh
        fresh=$(mktemp -d "$tools/download.XXXXXX")
        if ! curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
            --output "$fresh/archive" "$mutants_url" >&2; then
            rm -rf -- "$fresh"
            exit 1
        fi
        if ! echo "$mutants_sha256  $fresh/archive" | sha256sum --check --quiet --status; then
            echo "mutants.sh: $mutants_url does not match its pinned sha256 $mutants_sha256; refusing it" >&2
            rm -rf -- "$fresh"
            exit 1
        fi
        mkdir "$fresh/tool"
        tar --extract --file "$fresh/archive" --directory "$fresh/tool" --no-same-owner
        mv -T -- "$fresh/tool" "$kept"
        rm -rf -- "$fresh"
    fi
    [ -x "$kept/cargo-mutants" ] || { echo "mutants.sh: $kept/cargo-mutants is missing" >&2; exit 1; }
    echo "$kept/cargo-mutants"
}

default_jobs() {
    local cpus quarter
    cpus=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)
    quarter=$(( cpus / 4 ))
    if [ "$quarter" -lt 1 ]; then
        echo 1
    elif [ "$quarter" -gt 4 ]; then
        echo 4
    else
        echo "$quarter"
    fi
}

# True when the caller already passed -j/--jobs before any `--` separator.
has_jobs_flag() {
    local arg
    for arg in "$@"; do
        case "$arg" in
            --) return 1 ;;
            -j|-j*|--jobs|--jobs=*) return 0 ;;
        esac
    done
    return 1
}

prepare_scratch() {
    # cargo-mutants isolates parallel workers by giving each one its own scratch tree with a local target/.
    # Inheriting CARGO_TARGET_DIR forces all workers to share one target directory, causing lock contention and
    # clobbered test binaries (stale "Fresh" builds and false missed mutants). Instead, route TMPDIR to a per-run
    # directory under $CARGO_TARGET_DIR/mutants-scratch (cleaned on exit) and unset CARGO_TARGET_DIR so each worker
    # builds in isolation under the caller's target root.
    if [ -n "${CARGO_TARGET_DIR:-}" ]; then
        local target_root=$CARGO_TARGET_DIR
        case "$target_root" in
            /*) ;;
            *) target_root=$here/$target_root ;;
        esac
        local scratch_root=$target_root/mutants-scratch
        mkdir -p "$scratch_root"
        run_scratch=$(mktemp -d "$scratch_root/run.XXXXXX")
        export TMPDIR=$run_scratch
        unset CARGO_TARGET_DIR
    fi
}

run_mutants() {
    local bin
    bin=$(cargo_mutants_bin)
    mkdir -p "$here/temp/mutants"
    prepare_scratch
    local jobs_args=()
    if ! has_jobs_flag "$@"; then
        local jobs=${MUTANTS_JOBS:-$(default_jobs)}
        jobs_args=(--jobs "$jobs")
    fi
    "$bin" mutants "${jobs_args[@]}" "$@"
}

cmd=${1:-}
if [ -z "$cmd" ]; then
    sed -n '2,17p' "$0"
    exit 2
fi
shift

case "$cmd" in
check)
    bin=$(cargo_mutants_bin)
    count=$("$bin" mutants --list "$@" | wc -l)
    if [ "$count" -eq 0 ]; then
        echo "mutants.sh: check failed: .cargo/mutants.toml produced 0 mutants" >&2
        exit 1
    fi
    echo "mutants.sh: config OK ($count mutants)"
    ;;
diff)
    base=HEAD
    if [ $# -gt 0 ] && [[ "$1" != -* ]]; then
        base=$1
        shift
    fi
    if ! git rev-parse --verify --quiet "$base" >/dev/null; then
        echo "mutants.sh: unknown git revision '$base'" >&2
        exit 1
    fi
    mkdir -p "$here/temp/mutants"
    diff_file=$(mktemp "$here/temp/mutants/diff.XXXXXX.patch")
    git diff "$base" > "$diff_file"
    if [ ! -s "$diff_file" ]; then
        echo "mutants.sh: empty diff against $base; nothing to test"
        exit 0
    fi
    run_mutants --in-diff "$diff_file" "$@"
    ;;
critical)
    run_mutants \
        -f crates/luagee/src/limits.rs \
        -f crates/luagee/src/host.rs \
        -f crates/luagee/src/vm/gc.rs \
        -f crates/luagee/src/heap.rs \
        -f 'crates/luagee/src/number/det/**' \
        "$@"
    ;;
all)
    run_mutants "$@"
    ;;
*)
    sed -n '2,17p' "$0"
    exit 2
    ;;
esac
