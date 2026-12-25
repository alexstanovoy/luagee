#!/usr/bin/env bash
# The merge gate of this repository: every check a change must pass, in order, stopping at the first failure.
#
#   tools/gate.sh
#
# Steps: ignored-audit (every #[ignore]d test has a step that runs it), bench-tooling (unit tests for tools/bench),
# wasm-audit (the library uses no host clock, environment, threads, randomness or files outside the `fs` loader),
# fuzz-check (the fuzz targets compile), clippy (all targets and features, -D warnings), test (profile test-release:
# unit tests, the conformance and hostile corpora, the borrowed suites, the sandbox's bounds; the conformance corpus,
# the suites, the benchmarks, and the cross-engine fuel-parity drift harness compiled ahead of time by luagee_aot,
# recording $GATE_LOGS/fuel-drift.tsv), wasm (luagee, luagee_mlua and the runtime
# of compiled programs build for wasm32-unknown-unknown without features, warning-free), capi-test (builds luagee_capi
# cdylib+staticlib, checks exported symbols, compiles and runs c_smoke.c dynamically and statically under
# -fno-exceptions and -fexceptions), fuzz-smoke (every fuzz target at once, GATE_FUZZ_SECONDS each, seeded from the
# corpora; the differential target against the reference LuaJIT that tools/ref/build.sh builds from pinned sources),
# wasm-corpus (the corpora, the borrowed suites and the fuzz corpora under wasmtime for wasm32-wasip1 on one thread, see
# tools/wasm.sh: it fetches its pinned, checksummed wasmtime and the Rust target when missing), wasm-aot (the programs
# compiled ahead of time, for the same target), deny, then fmt (last: it changes no code).
# A step that does not run fails the gate; nothing is skipped quietly.
# Environment:
#   GATE_STEP_LOG=FILE   append the seconds each step took to FILE (tab separated)
#   GATE_LOGS=DIR        where each step's output goes (default: temp/gate under the repository)
#   GATE_FUZZ_SECONDS=N  how long each fuzz target runs in fuzz-smoke (default 20)
# Prints GATE-OK when every step ran and passed, GATE-FAIL <step> (with the tail of its output) otherwise.
set -uo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$here" || exit 2
logs=${GATE_LOGS:-$here/temp/gate}
mkdir -p "$logs"

step() { # name command...
    local name=$1
    shift
    echo "== $name"
    local began=$SECONDS
    "$@" > "$logs/$name.log" 2>&1
    local rc=$?
    [ -z "${GATE_STEP_LOG:-}" ] || printf '%s\t%s\t%s\t%s\t%s\n' "$(date +%FT%T)" "$(basename -- "$here")" "$name" "$((SECONDS - began))" "$rc" >> "$GATE_STEP_LOG"
    if [ $rc -ne 0 ]; then
        tail -n 40 "$logs/$name.log"
        echo "GATE-FAIL $name (full output: $logs/$name.log)"
        exit 1
    fi
    grep -E '^test result' "$logs/$name.log" | awk '{p += $4; f += $6; i += $8} END {if (NR) print "   " p " passed, " f " failed, " i " ignored"}'
}

fuel_drift_summary() {
    local report=$1
    if [ ! -s "$report" ]; then
        echo "GATE-FAIL fuel-drift (missing report: $report)"
        exit 1
    fi
    python3 -I - "$report" <<'PY'
import csv
import sys

with open(sys.argv[1], newline="") as handle:
    rows = list(csv.DictReader(handle, delimiter="\t"))
for cls in ("in_contract", "observes_gc"):
    subset = [row for row in rows if row["contract"] == cls]
    if not subset:
        continue
    exact = sum(1 for row in subset if row["exact_match"] == "true")
    drifts = sorted(float(row["max_rel_drift_pct"]) for row in subset)
    mid = len(drifts) // 2
    median = drifts[mid] if len(drifts) % 2 else (drifts[mid - 1] + drifts[mid]) / 2.0
    worst = max(subset, key=lambda row: (float(row["max_rel_drift_pct"]), int(row["max_abs_delta"])))
    print(
        f"   fuel-drift[{cls}]: n={len(subset)} exact={exact} "
        f"median={median:.2f}% max={float(worst['max_rel_drift_pct']):.2f}% ({worst['program']})"
    )
PY
}

step ignored-audit tools/ignored_audit.sh
step bench-tooling python3 -I -m unittest discover -s tools/bench -p 'test_*.py'
step wasm-audit tools/wasm_audit.sh
step fuzz-check fuzz/fuzz.sh check
step clippy cargo clippy --workspace --all-targets --all-features -- -D warnings
rm -f "$logs/fuel-drift.tsv"
step test env LUAGEE_FUEL_DRIFT_REPORT="$logs/fuel-drift.tsv" cargo test --workspace --profile test-release --all-features
fuel_drift_summary "$logs/fuel-drift.tsv"
# A build, not a check: some lints (a shift past 32 bits) fire only in code generation.
step wasm env RUSTFLAGS="-D warnings" cargo build --release -p luagee -p luagee_mlua -p luagee_aot --no-default-features --target wasm32-unknown-unknown
step capi-test tools/capi_test.sh
step fuzz-smoke fuzz/fuzz.sh smoke "${GATE_FUZZ_SECONDS:-20}"
step wasm-corpus tools/wasm.sh corpus
step wasm-aot tools/wasm.sh aot
step deny cargo deny check
step fmt cargo fmt --check
echo "GATE-OK"
