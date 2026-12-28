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
mkdir -p "$logs" && logs=$(cd -- "$logs" && pwd -P) || exit 2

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
        echo "fuel-drift: missing or empty report: $report" >&2
        return 1
    fi
    python3 -I - "$report" <<'PY'
import re
import sys

EXPECTED_HEADER = (
    "program\trow_kind\tcontract\t"
    "interp_seed_a\tinterp_seed_b\tinterp_seed_delta\t"
    "interp_gc_stress\tinterp_gc_stress_delta\t"
    "aot_closed\taot_closed_seed_b\taot_closed_delta\taot_closed_ratio\t"
    "aot_open\taot_open_seed_b\taot_open_delta\taot_open_ratio\t"
    "aot_open_gc_stress\taot_open_gc_stress_delta\t"
    "aot_left_unmasked\taot_left_unmasked_delta\t"
    "aot_left_never\taot_left_never_delta\t"
    "aot_left\taot_left_seed_b\taot_left_delta\taot_left_ratio\t"
    "max_checkpoint_delta\tmax_abs_delta\tmax_rel_drift_pct\texact_match"
)
EXPECTED_COLS = len(EXPECTED_HEADER.split("\t"))
UINT_RE = re.compile(r"^[0-9]+$")
INT_RE = re.compile(r"^-?[0-9]+$")
RATIO_RE = re.compile(r"^[0-9]+\.[0-9]{4}$")
PCT_RE = re.compile(r"^[0-9]+\.[0-9]{2}$")

# Per-column format spec for columns 3..29: (regex, allow_dash).
DATA_CELL_SPECS = (
    (3, UINT_RE, False),   # interp_seed_a
    (4, UINT_RE, False),   # interp_seed_b
    (5, INT_RE, False),    # interp_seed_delta
    (6, UINT_RE, True),    # interp_gc_stress
    (7, INT_RE, True),     # interp_gc_stress_delta
    (8, UINT_RE, True),    # aot_closed
    (9, UINT_RE, True),    # aot_closed_seed_b
    (10, INT_RE, True),    # aot_closed_delta
    (11, RATIO_RE, True),  # aot_closed_ratio
    (12, UINT_RE, False),  # aot_open
    (13, UINT_RE, False),  # aot_open_seed_b
    (14, INT_RE, False),   # aot_open_delta
    (15, RATIO_RE, False), # aot_open_ratio
    (16, UINT_RE, True),   # aot_open_gc_stress
    (17, INT_RE, True),    # aot_open_gc_stress_delta
    (18, UINT_RE, True),   # aot_left_unmasked
    (19, INT_RE, True),    # aot_left_unmasked_delta
    (20, UINT_RE, True),   # aot_left_never
    (21, INT_RE, True),    # aot_left_never_delta
    (22, UINT_RE, True),   # aot_left
    (23, UINT_RE, True),   # aot_left_seed_b
    (24, INT_RE, True),    # aot_left_delta
    (25, RATIO_RE, True),  # aot_left_ratio
    (26, UINT_RE, True),   # max_checkpoint_delta
    (27, UINT_RE, False),  # max_abs_delta
    (28, PCT_RE, False),   # max_rel_drift_pct
)


def fail(msg: str) -> None:
    print(f"fuel-drift: {msg}", file=sys.stderr)
    sys.exit(1)


def check_cell(value: str, pattern: re.Pattern[str], allow_dash: bool, ctx: str) -> None:
    if allow_dash and value == "-":
        return
    if not pattern.fullmatch(value):
        fail(f"{ctx}: invalid value {value!r}")


def parse_kv(fields: list[str], line_no: int) -> dict[str, str]:
    out: dict[str, str] = {}
    for field in fields:
        if "=" not in field:
            fail(f"line {line_no}: malformed key=value token {field!r}")
        k, v = field.split("=", 1)
        if not k or not v or k in out:
            fail(f"line {line_no}: invalid or duplicate key {k!r}")
        out[k] = v
    return out


def fmt_pct(value: str) -> str:
    return value if value == "-" else f"{value}%"


with open(sys.argv[1], encoding="utf-8") as handle:
    raw_lines = handle.read().splitlines()

if not raw_lines:
    fail("empty report")
if raw_lines[0] != EXPECTED_HEADER:
    fail(f"unexpected TSV header: {raw_lines[0]!r}")

prog_counts = {"in_contract": 0, "observes_gc": 0}
cp_counts = {"in_contract": 0, "observes_gc": 0}
exact_prog_counts = {"in_contract": 0, "observes_gc": 0}
exact_cp_counts = {"in_contract": 0, "observes_gc": 0}
summaries: dict[str, dict[str, str]] = {}
footer: dict[str, str] | None = None
in_footer = False

for line_no, line in enumerate(raw_lines[1:], start=2):
    if not line:
        fail(f"line {line_no}: unexpected blank line")
    if line.startswith("# "):
        in_footer = True
        if footer is not None:
            fail(f"line {line_no}: unexpected content after # footer")
        parts = line.split("\t")
        if parts[0] == "# summary":
            if len(parts) < 3:
                fail(f"line {line_no}: truncated # summary line")
            cls = parts[1]
            if cls not in prog_counts or cls in summaries:
                fail(f"line {line_no}: invalid or duplicate summary class {cls!r}")
            summaries[cls] = parse_kv(parts[2:], line_no)
        elif parts[0] == "# footer":
            footer = parse_kv(parts[1:], line_no)
        else:
            fail(f"line {line_no}: unknown comment directive {parts[0]!r}")
        continue

    if in_footer:
        fail(f"line {line_no}: data row appeared after footer comments")
    fields = line.split("\t")
    if len(fields) != EXPECTED_COLS:
        fail(f"line {line_no}: expected {EXPECTED_COLS} columns, got {len(fields)}")
    program, row_kind, contract = fields[0], fields[1], fields[2]
    exact_match = fields[-1]
    if not program:
        fail(f"line {line_no}: empty program name")
    if contract not in prog_counts:
        fail(f"line {line_no}: unknown contract class {contract!r}")
    if exact_match not in ("true", "false"):
        fail(f"line {line_no}: invalid exact_match value {exact_match!r}")
    for col_idx, pattern, allow_dash in DATA_CELL_SPECS:
        check_cell(fields[col_idx], pattern, allow_dash, f"line {line_no} col {col_idx}")
    if row_kind == "program":
        prog_counts[contract] += 1
        if exact_match == "true":
            exact_prog_counts[contract] += 1
    elif row_kind == "checkpoint":
        cp_counts[contract] += 1
        if exact_match == "true":
            exact_cp_counts[contract] += 1
    else:
        fail(f"line {line_no}: unknown row_kind {row_kind!r}")

if footer is None:
    fail("missing # footer line (report may be truncated)")

SUMMARY_UINT_KEYS = (
    "programs",
    "exact",
    "interp_seed_drift",
    "aot_seed_drift",
    "cross_engine_exact",
    "checkpoints",
    "checkpoints_exact",
    "cross_engine_checkpoints_exact",
    "cross_engine_checkpoint_max_delta",
    "gc_stress_checkpoint_max_delta",
    "max_checkpoint_delta",
)
SUMMARY_PCT_KEYS = (
    "cross_engine_median_pct",
    "cross_engine_max_pct",
    "median_max_drift_pct",
    "max_drift_pct",
)
SUMMARY_OPT_PCT_KEYS = (
    "gc_stress_median_pct",
    "gc_stress_max_pct",
    "closed_median_pct",
    "closed_max_pct",
    "open_median_pct",
    "open_max_pct",
    "left_unmasked_median_pct",
    "left_unmasked_max_pct",
    "left_never_median_pct",
    "left_never_max_pct",
    "left_median_pct",
    "left_max_pct",
    "interp_gc_median_pct",
    "interp_gc_max_pct",
    "aot_gc_median_pct",
    "aot_gc_max_pct",
)
SUMMARY_NAME_KEYS = ("cross_engine_worst", "gc_stress_worst", "worst")

for cls in ("in_contract", "observes_gc"):
    if cls not in summaries:
        fail(f"missing # summary line for {cls}")
    if prog_counts[cls] == 0:
        fail(f"no program rows for contract class {cls}")
    s = summaries[cls]
    for req in SUMMARY_UINT_KEYS:
        if req not in s:
            fail(f"summary[{cls}] missing required field {req!r}")
        check_cell(s[req], UINT_RE, False, f"summary[{cls}].{req}")
    for req in SUMMARY_PCT_KEYS:
        if req not in s:
            fail(f"summary[{cls}] missing required field {req!r}")
        check_cell(s[req], PCT_RE, False, f"summary[{cls}].{req}")
    for req in SUMMARY_OPT_PCT_KEYS:
        if req not in s:
            fail(f"summary[{cls}] missing required field {req!r}")
        check_cell(s[req], PCT_RE, True, f"summary[{cls}].{req}")
    for req in SUMMARY_NAME_KEYS:
        if req not in s:
            fail(f"summary[{cls}] missing required field {req!r}")
    if int(s["programs"]) != prog_counts[cls]:
        fail(f"summary[{cls}] programs={s['programs']} != counted {prog_counts[cls]}")
    if int(s["exact"]) != exact_prog_counts[cls]:
        fail(f"summary[{cls}] exact={s['exact']} != counted {exact_prog_counts[cls]}")
    if int(s["checkpoints"]) != cp_counts[cls]:
        fail(f"summary[{cls}] checkpoints={s['checkpoints']} != counted {cp_counts[cls]}")
    if int(s["checkpoints_exact"]) != exact_cp_counts[cls]:
        fail(
            f"summary[{cls}] checkpoints_exact={s['checkpoints_exact']} != counted {exact_cp_counts[cls]}"
        )

for req in ("program_rows", "checkpoint_rows", "total_data_rows"):
    if req not in footer:
        fail(f"footer missing required field {req!r}")
    check_cell(footer[req], UINT_RE, False, f"footer.{req}")

total_progs = sum(prog_counts.values())
total_cps = sum(cp_counts.values())
if total_cps == 0:
    fail("no checkpoint rows recorded in report")
if int(footer["program_rows"]) != total_progs:
    fail(f"footer program_rows={footer['program_rows']} != counted {total_progs}")
if int(footer["checkpoint_rows"]) != total_cps:
    fail(f"footer checkpoint_rows={footer['checkpoint_rows']} != counted {total_cps}")
if int(footer["total_data_rows"]) != total_progs + total_cps:
    fail(
        f"footer total_data_rows={footer['total_data_rows']} != counted {total_progs + total_cps}"
    )

for cls in ("in_contract", "observes_gc"):
    s = summaries[cls]
    cp_note = ""
    if int(s["checkpoints"]) > 0:
        cp_note = (
            f" | checkpoints={s['checkpoints']} "
            f"(exact={s['checkpoints_exact']}, "
            f"cross_engine_exact={s['cross_engine_checkpoints_exact']}, "
            f"cross_engine_max_delta={s['cross_engine_checkpoint_max_delta']}, "
            f"gc_stress_max_delta={s['gc_stress_checkpoint_max_delta']})"
        )
    print(
        f"   fuel-drift[{cls}]: n={s['programs']} exact={s['exact']} "
        f"cross_engine(exact={s['cross_engine_exact']}, med={fmt_pct(s['cross_engine_median_pct'])}, "
        f"max={fmt_pct(s['cross_engine_max_pct'])}, worst={s['cross_engine_worst']}) | "
        f"gc_stress(med={fmt_pct(s['gc_stress_median_pct'])}, "
        f"max={fmt_pct(s['gc_stress_max_pct'])}, worst={s['gc_stress_worst']}){cp_note}"
    )
    print(
        f"      per-mode[{cls}]: "
        f"closed={fmt_pct(s['closed_median_pct'])}/{fmt_pct(s['closed_max_pct'])} "
        f"open={fmt_pct(s['open_median_pct'])}/{fmt_pct(s['open_max_pct'])} "
        f"left_build={fmt_pct(s['left_unmasked_median_pct'])}/{fmt_pct(s['left_unmasked_max_pct'])} "
        f"left_never={fmt_pct(s['left_never_median_pct'])}/{fmt_pct(s['left_never_max_pct'])} "
        f"left={fmt_pct(s['left_median_pct'])}/{fmt_pct(s['left_max_pct'])} "
        f"interp_gc={fmt_pct(s['interp_gc_median_pct'])}/{fmt_pct(s['interp_gc_max_pct'])} "
        f"aot_gc={fmt_pct(s['aot_gc_median_pct'])}/{fmt_pct(s['aot_gc_max_pct'])}"
    )

ic = summaries["in_contract"]
if int(ic["programs"]) < 175:
    fail(f"in_contract coverage regression: expected >= 175 programs, got {ic['programs']}")
if (
    int(ic["exact"]) != int(ic["programs"])
    or int(ic["checkpoints_exact"]) != int(ic["checkpoints"])
    or int(ic["interp_seed_drift"]) != 0
    or int(ic["aot_seed_drift"]) != 0
):
    fail(
        f"in_contract fuel parity drift detected: exact={ic['exact']}/{ic['programs']}, "
        f"checkpoints_exact={ic['checkpoints_exact']}/{ic['checkpoints']}, "
        f"interp_seed_drift={ic['interp_seed_drift']}, aot_seed_drift={ic['aot_seed_drift']}"
    )
PY
}

dual_engine_guard() {
    local test_log=$1
    python3 -I - "$here" "$test_log" <<'PY'
from pathlib import Path
import sys

root = Path(sys.argv[1])
test_log = Path(sys.argv[2]).read_text(encoding="utf-8", errors="replace")
dual_dir = root / "crates/luagee/tests/dual_engine"
if not dual_dir.is_dir():
    print(f"dual-engine-guard: missing directory {dual_dir}", file=sys.stderr)
    sys.exit(1)

cases = []
for entry in sorted(dual_dir.iterdir()):
    if entry.is_dir():
        main = entry / "main.lua"
        if not main.is_file():
            print(f"dual-engine-guard: {entry} is missing main.lua", file=sys.stderr)
            sys.exit(1)
        cases.append(main)
    elif entry.suffix == ".lua":
        cases.append(entry)
    else:
        print(f"dual-engine-guard: unexpected non-Lua entry {entry}", file=sys.stderr)
        sys.exit(1)

if not cases:
    print("dual-engine-guard: no cases found in crates/luagee/tests/dual_engine/", file=sys.stderr)
    sys.exit(1)

required = (
    "test dual_engine_corpus_passes_on_interpreter_deterministically ... ok",
    "test dual_engine_corpus_and_test_directory_guard ... ok",
    "test dual_engine_pure_lua_parity_equal_limits_and_zero_fuel_drift ... ok",
    "test dual_engine_hosted_callbacks_equal_conditions ... ok",
)
for marker in required:
    if marker not in test_log:
        print(f"dual-engine-guard: missing passing test marker: {marker}", file=sys.stderr)
        sys.exit(1)

print(f"   dual-engine-guard: {len(cases)} dual-engine cases verified on both interpreter and AOT")
PY
}

step ignored-audit tools/ignored_audit.sh
step bench-tooling python3 -I -m unittest discover -s tools/bench -p 'test_*.py'
step wasm-audit tools/wasm_audit.sh
step fuzz-check fuzz/fuzz.sh check
step clippy cargo clippy --workspace --all-targets --all-features -- -D warnings
rm -f "$logs/fuel-drift.tsv"
step test env LUAGEE_FUEL_DRIFT_REPORT="$logs/fuel-drift.tsv" cargo test --workspace --profile test-release --all-features
fuel_drift_summary "$logs/fuel-drift.tsv" || {
    echo "GATE-FAIL fuel-drift (invalid or missing report: $logs/fuel-drift.tsv)"
    exit 1
}
dual_engine_guard "$logs/test.log" || {
    echo "GATE-FAIL dual-engine-guard"
    exit 1
}
# A build, not a check: some lints (a shift past 32 bits) fire only in code generation.
step wasm bash -c 'set -euo pipefail
    RUSTFLAGS="-D warnings" cargo build --release \
        -p luagee_core -p luagee_syntax -p luagee -p luagee_mlua -p luagee_aot_rt \
        --no-default-features --target wasm32-unknown-unknown
    RUSTFLAGS="-D warnings" cargo build --release \
        -p luagee_aot_rt --no-default-features --features open --target wasm32-unknown-unknown'
step capi-test tools/capi_test.sh
step fuzz-smoke fuzz/fuzz.sh smoke "${GATE_FUZZ_SECONDS:-20}"
step wasm-corpus tools/wasm.sh corpus
step wasm-aot tools/wasm.sh aot
step deny cargo deny check
step fmt cargo fmt --check
echo "GATE-OK"
