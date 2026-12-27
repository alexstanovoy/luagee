//! Deterministic fuel-drift computation, table/TSV rendering, summary statistics, and strict-parity assertions.
//!
//! All ratios and relative drift percentages use exact integer fixed-point arithmetic (`u128`) so reports are
//! platform-independent and satisfy the workspace `clippy::float_arithmetic` lint.

use std::fmt::Write as _;

/// Parts-per-million scale (`1_000_000` == 100.00%).
const PPM_SCALE: u128 = 1_000_000;
/// Fixed-point ratio scale (`10_000` == `1.0000`).
const RATIO_SCALE: u128 = 10_000;

/// Exact TSV header emitted by `DriftReport::to_tsv` and verified by `tools/gate.sh`.
pub const TSV_HEADER: &str = concat!(
    "program\trow_kind\tcontract\t",
    "interp_seed_a\tinterp_seed_b\tinterp_seed_delta\t",
    "interp_gc_stress\tinterp_gc_stress_delta\t",
    "aot_closed\taot_closed_seed_b\taot_closed_delta\taot_closed_ratio\t",
    "aot_open\taot_open_seed_b\taot_open_delta\taot_open_ratio\t",
    "aot_open_gc_stress\taot_open_gc_stress_delta\t",
    "aot_left_unmasked\taot_left_unmasked_delta\t",
    "aot_left_never\taot_left_never_delta\t",
    "aot_left\taot_left_seed_b\taot_left_delta\taot_left_ratio\t",
    "max_checkpoint_delta\tmax_abs_delta\tmax_rel_drift_pct\texact_match",
);

/// Parity contract classification for a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContractClass {
    /// Program does not observe garbage collection and is subject to bit-identical fuel parity.
    InContract,
    /// Program observes GC (`__gc` finalizers, weak tables, or explicit `collectgarbage`) and is tracked outside the
    /// strict parity contract.
    ObservesGc,
}

impl ContractClass {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ContractClass::InContract => "in_contract",
            ContractClass::ObservesGc => "observes_gc",
        }
    }
}

/// Optional measurement columns that may be omitted only when explicitly allowlisted via `ModeOmission`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionalMode {
    InterpGcStress,
    AotClosedSeedA,
    AotClosedSeedB,
    AotOpenGcStress,
    AotLeftUnmasked,
    AotLeftNever,
    AotLeftSeedA,
    AotLeftSeedB,
}

impl OptionalMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            OptionalMode::InterpGcStress => "interp_gc_stress",
            OptionalMode::AotClosedSeedA => "aot_closed",
            OptionalMode::AotClosedSeedB => "aot_closed_seed_b",
            OptionalMode::AotOpenGcStress => "aot_open_gc_stress",
            OptionalMode::AotLeftUnmasked => "aot_left_unmasked",
            OptionalMode::AotLeftNever => "aot_left_never",
            OptionalMode::AotLeftSeedA => "aot_left",
            OptionalMode::AotLeftSeedB => "aot_left_seed_b",
        }
    }
}

/// Explicit, auditable reason why a program omits a specific subset of optional columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeOmission {
    /// Program uses dynamic `load`/`loadstring` and cannot compile with `--closed`.
    OpenOnly,
    /// Multi-million-fuel benchmark skipped under GC stress to keep harness runtime bounded.
    BenchmarkGcStress,
    /// Rust-hosted probe: `luagee_aot::host::Lua` does not yet expose `leave_every` deopt injection.
    /// Known gap to close before strict parity mode becomes mandatory.
    HostedNoLeaveControl,
}

impl ModeOmission {
    #[must_use]
    pub const fn covers(self, mode: OptionalMode) -> bool {
        match self {
            ModeOmission::OpenOnly => {
                matches!(
                    mode,
                    OptionalMode::AotClosedSeedA | OptionalMode::AotClosedSeedB
                )
            }
            ModeOmission::BenchmarkGcStress => {
                matches!(
                    mode,
                    OptionalMode::InterpGcStress | OptionalMode::AotOpenGcStress
                )
            }
            ModeOmission::HostedNoLeaveControl => matches!(
                mode,
                OptionalMode::AotLeftUnmasked
                    | OptionalMode::AotLeftNever
                    | OptionalMode::AotLeftSeedA
                    | OptionalMode::AotLeftSeedB
            ),
        }
    }
}

/// Category of a fuel reading on a program row, used to separate cross-engine parity from GC-stress and hash-seed drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingKind {
    Baseline,
    InterpSeed,
    CrossEngine,
    GcStress,
}

/// A single named fuel reading on a program row, iterated uniformly by telemetry checks, delta math, and strict mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub label: &'static str,
    pub value: Option<u64>,
    pub optional: Option<OptionalMode>,
    pub kind: ReadingKind,
}

/// Fuel consumed up to a mid-execution host callback (`budget - vm.fuel_left()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointObservation {
    pub tag: String,
    pub interp_seed_a: u64,
    pub interp_seed_b: u64,
    pub interp_gc_stress: u64,
    pub aot_closed_seed_a: u64,
    pub aot_closed_seed_b: u64,
    pub aot_open_seed_a: u64,
    pub aot_open_seed_b: u64,
    pub aot_open_gc_stress: u64,
}

impl CheckpointObservation {
    /// Single source of truth for every reading recorded at this checkpoint (baseline first).
    #[must_use]
    pub const fn readings(&self) -> [(&'static str, u64); 8] {
        [
            ("interp_seed_a", self.interp_seed_a),
            ("interp_seed_b", self.interp_seed_b),
            ("interp_gc_stress", self.interp_gc_stress),
            ("aot_closed", self.aot_closed_seed_a),
            ("aot_closed_seed_b", self.aot_closed_seed_b),
            ("aot_open", self.aot_open_seed_a),
            ("aot_open_seed_b", self.aot_open_seed_b),
            ("aot_open_gc_stress", self.aot_open_gc_stress),
        ]
    }

    #[must_use]
    pub fn comparison_readings(&self) -> [(&'static str, u64); 7] {
        let [_, r1, r2, r3, r4, r5, r6, r7] = self.readings();
        [r1, r2, r3, r4, r5, r6, r7]
    }

    /// Unstressed AOT checkpoint readings compared against `interp_seed_a`.
    #[must_use]
    pub const fn cross_engine_readings(&self) -> [(&'static str, u64); 4] {
        [
            ("aot_closed", self.aot_closed_seed_a),
            ("aot_closed_seed_b", self.aot_closed_seed_b),
            ("aot_open", self.aot_open_seed_a),
            ("aot_open_seed_b", self.aot_open_seed_b),
        ]
    }

    /// GC-stress checkpoint readings compared against `interp_seed_a`.
    #[must_use]
    pub const fn gc_stress_readings(&self) -> [(&'static str, u64); 2] {
        [
            ("interp_gc_stress", self.interp_gc_stress),
            ("aot_open_gc_stress", self.aot_open_gc_stress),
        ]
    }

    #[must_use]
    pub fn is_exact_match(&self) -> bool {
        self.max_abs_delta() == 0
    }

    #[must_use]
    pub fn is_cross_engine_exact(&self) -> bool {
        self.cross_engine_max_abs_delta() == 0
    }

    #[must_use]
    pub fn cross_engine_max_abs_delta(&self) -> u64 {
        let base = self.interp_seed_a;
        self.cross_engine_readings()
            .into_iter()
            .map(|(_, value)| value.abs_diff(base))
            .max()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn gc_stress_max_abs_delta(&self) -> u64 {
        let base = self.interp_seed_a;
        self.gc_stress_readings()
            .into_iter()
            .map(|(_, value)| value.abs_diff(base))
            .max()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn max_abs_delta(&self) -> u64 {
        let base = self.interp_seed_a;
        self.comparison_readings()
            .into_iter()
            .map(|(_, value)| value.abs_diff(base))
            .max()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn max_rel_drift_ppm(&self) -> u64 {
        let base = self.interp_seed_a;
        self.comparison_readings()
            .into_iter()
            .map(|(_, value)| ModeDelta::compute(base, value).rel_drift_ppm)
            .max()
            .unwrap_or(0)
    }
}

/// Measured fuel consumption of a single program across engines, compilation modes, hash seeds, and GC stress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramMeasurement {
    pub name: String,
    pub contract: ContractClass,
    pub interp_seed_a: u64,
    pub interp_seed_b: u64,
    /// Interpreter with `GcStress::Incremental`; `None` only when `ModeOmission::BenchmarkGcStress` is declared.
    pub interp_gc_stress: Option<u64>,
    /// Closed AOT (`--fuel --closed`) with default and second hash seeds; `None` only for `ModeOmission::OpenOnly`.
    pub aot_closed_seed_a: Option<u64>,
    pub aot_closed_seed_b: Option<u64>,
    /// Open AOT (`--fuel --open`) with default and second hash seeds (unmasked: `LUAGEE_AOT_LEAVE` unset).
    pub aot_open_seed_a: u64,
    pub aot_open_seed_b: u64,
    /// Open AOT under `LUAGEE_AOT_STRESS=1` (or host `GcStress::Incremental`); `None` only for benchmarks.
    pub aot_open_gc_stress: Option<u64>,
    /// `exits_everywhere: true` build with `LUAGEE_AOT_LEAVE` unset (isolates build change without masks or leaving).
    pub aot_left_unmasked: Option<u64>,
    /// Same `exits_everywhere` build with `LUAGEE_AOT_LEAVE=u32::MAX` (isolates `is_compared()` masks, zero leaving).
    pub aot_left_never: Option<u64>,
    /// Same `exits_everywhere` build with `LUAGEE_AOT_LEAVE=1`, default and second hash seeds (isolates deopt leaving).
    pub aot_left_seed_a: Option<u64>,
    pub aot_left_seed_b: Option<u64>,
    /// Typed allowlist explaining any legitimately omitted optional columns; strict mode rejects any other `None`.
    pub allowed_omissions: Vec<ModeOmission>,
    /// Mid-segment `vm.fuel_left()` observations for host-callback probes.
    pub checkpoints: Vec<CheckpointObservation>,
}

/// Signed delta, fixed-point ratio (`value / base` scaled by `10_000`), and relative drift in ppm against `base`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeDelta {
    pub value: u64,
    pub signed_delta: i128,
    pub abs_delta: u64,
    pub ratio_ten_thousandths: u128,
    pub rel_drift_ppm: u64,
}

impl ModeDelta {
    #[must_use]
    pub fn compute(base: u64, value: u64) -> ModeDelta {
        assert!(base > 0, "baseline fuel must be positive");
        let signed_delta = i128::from(value) - i128::from(base);
        let abs_delta = value.abs_diff(base);
        let base_wide = u128::from(base);
        let ratio_ten_thousandths = (u128::from(value) * RATIO_SCALE + base_wide / 2) / base_wide;
        let rel_drift_ppm = ((u128::from(abs_delta) * PPM_SCALE + base_wide / 2) / base_wide)
            .min(u128::from(u64::MAX)) as u64;
        ModeDelta {
            value,
            signed_delta,
            abs_delta,
            ratio_ten_thousandths,
            rel_drift_ppm,
        }
    }

    #[must_use]
    pub fn ratio_string(self) -> String {
        format_ratio(self.ratio_ten_thousandths)
    }
}

impl ProgramMeasurement {
    /// Single source of truth for every fuel column recorded on this row (baseline `interp_seed_a` first).
    #[must_use]
    pub const fn readings(&self) -> [Reading; 12] {
        [
            Reading {
                label: "interp_seed_a",
                value: Some(self.interp_seed_a),
                optional: None,
                kind: ReadingKind::Baseline,
            },
            Reading {
                label: "interp_seed_b",
                value: Some(self.interp_seed_b),
                optional: None,
                kind: ReadingKind::InterpSeed,
            },
            Reading {
                label: "interp_gc_stress",
                value: self.interp_gc_stress,
                optional: Some(OptionalMode::InterpGcStress),
                kind: ReadingKind::GcStress,
            },
            Reading {
                label: "aot_closed",
                value: self.aot_closed_seed_a,
                optional: Some(OptionalMode::AotClosedSeedA),
                kind: ReadingKind::CrossEngine,
            },
            Reading {
                label: "aot_closed_seed_b",
                value: self.aot_closed_seed_b,
                optional: Some(OptionalMode::AotClosedSeedB),
                kind: ReadingKind::CrossEngine,
            },
            Reading {
                label: "aot_open",
                value: Some(self.aot_open_seed_a),
                optional: None,
                kind: ReadingKind::CrossEngine,
            },
            Reading {
                label: "aot_open_seed_b",
                value: Some(self.aot_open_seed_b),
                optional: None,
                kind: ReadingKind::CrossEngine,
            },
            Reading {
                label: "aot_open_gc_stress",
                value: self.aot_open_gc_stress,
                optional: Some(OptionalMode::AotOpenGcStress),
                kind: ReadingKind::GcStress,
            },
            Reading {
                label: "aot_left_unmasked",
                value: self.aot_left_unmasked,
                optional: Some(OptionalMode::AotLeftUnmasked),
                kind: ReadingKind::CrossEngine,
            },
            Reading {
                label: "aot_left_never",
                value: self.aot_left_never,
                optional: Some(OptionalMode::AotLeftNever),
                kind: ReadingKind::CrossEngine,
            },
            Reading {
                label: "aot_left",
                value: self.aot_left_seed_a,
                optional: Some(OptionalMode::AotLeftSeedA),
                kind: ReadingKind::CrossEngine,
            },
            Reading {
                label: "aot_left_seed_b",
                value: self.aot_left_seed_b,
                optional: Some(OptionalMode::AotLeftSeedB),
                kind: ReadingKind::CrossEngine,
            },
        ]
    }

    /// Every comparison reading checked against `interp_seed_a`.
    #[must_use]
    pub const fn comparison_readings(&self) -> [Reading; 11] {
        let [_, r1, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11] = self.readings();
        [r1, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11]
    }

    /// Checks baseline telemetry invariants: every recorded engine/mode spent finite positive fuel.
    pub fn assert_positive_telemetry(&self) {
        for reading in self.readings() {
            if let Some(value) = reading.value {
                assert!(
                    value > 0,
                    "{}: {} reported 0 fuel",
                    self.name,
                    reading.label
                );
            }
        }
        for checkpoint in &self.checkpoints {
            for (label, value) in checkpoint.readings() {
                assert!(
                    value > 0,
                    "{}: checkpoint `{}` ({label}) reported 0 fuel",
                    self.name,
                    checkpoint.tag
                );
            }
        }
    }

    #[must_use]
    pub fn is_omission_allowed(&self, mode: OptionalMode) -> bool {
        self.allowed_omissions
            .iter()
            .any(|omission| omission.covers(mode))
    }

    /// Returns any `None` optional mode columns not covered by `self.allowed_omissions`.
    #[must_use]
    pub fn missing_unallowed_modes(&self) -> Vec<OptionalMode> {
        self.comparison_readings()
            .into_iter()
            .filter_map(|reading| match (reading.value, reading.optional) {
                (None, Some(mode)) if !self.is_omission_allowed(mode) => Some(mode),
                _ => None,
            })
            .collect()
    }

    #[must_use]
    pub fn interp_seed_delta(&self) -> i128 {
        i128::from(self.interp_seed_b) - i128::from(self.interp_seed_a)
    }

    #[must_use]
    pub fn opt_delta(&self, value: Option<u64>) -> Option<ModeDelta> {
        value.map(|v| ModeDelta::compute(self.interp_seed_a, v))
    }

    #[must_use]
    pub fn aot_closed_delta(&self) -> Option<ModeDelta> {
        self.opt_delta(self.aot_closed_seed_a)
    }

    #[must_use]
    pub fn aot_open_delta(&self) -> ModeDelta {
        ModeDelta::compute(self.interp_seed_a, self.aot_open_seed_a)
    }

    #[must_use]
    pub fn aot_left_unmasked_delta(&self) -> Option<ModeDelta> {
        self.opt_delta(self.aot_left_unmasked)
    }

    #[must_use]
    pub fn aot_left_never_delta(&self) -> Option<ModeDelta> {
        self.opt_delta(self.aot_left_never)
    }

    #[must_use]
    pub fn aot_left_delta(&self) -> Option<ModeDelta> {
        self.opt_delta(self.aot_left_seed_a)
    }

    #[must_use]
    pub fn interp_gc_stress_delta(&self) -> Option<ModeDelta> {
        self.opt_delta(self.interp_gc_stress)
    }

    #[must_use]
    pub fn aot_open_gc_stress_delta(&self) -> Option<ModeDelta> {
        self.opt_delta(self.aot_open_gc_stress)
    }

    /// Every measured total-fuel reading compared against `interp_seed_a`.
    fn all_deltas(&self) -> Vec<ModeDelta> {
        let base = self.interp_seed_a;
        self.comparison_readings()
            .into_iter()
            .filter_map(|reading| reading.value.map(|value| ModeDelta::compute(base, value)))
            .collect()
    }

    fn deltas_by_kind(&self, kind: ReadingKind) -> Vec<ModeDelta> {
        let base = self.interp_seed_a;
        self.comparison_readings()
            .into_iter()
            .filter(|reading| reading.kind == kind)
            .filter_map(|reading| reading.value.map(|value| ModeDelta::compute(base, value)))
            .collect()
    }

    #[must_use]
    pub fn cross_engine_max_abs_delta(&self) -> u64 {
        self.deltas_by_kind(ReadingKind::CrossEngine)
            .into_iter()
            .map(|delta| delta.abs_delta)
            .max()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn cross_engine_max_rel_drift_ppm(&self) -> u64 {
        self.deltas_by_kind(ReadingKind::CrossEngine)
            .into_iter()
            .map(|delta| delta.rel_drift_ppm)
            .max()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn gc_stress_max_abs_delta(&self) -> Option<u64> {
        self.deltas_by_kind(ReadingKind::GcStress)
            .into_iter()
            .map(|delta| delta.abs_delta)
            .max()
    }

    #[must_use]
    pub fn gc_stress_max_rel_drift_ppm(&self) -> Option<u64> {
        self.deltas_by_kind(ReadingKind::GcStress)
            .into_iter()
            .map(|delta| delta.rel_drift_ppm)
            .max()
    }

    #[must_use]
    pub fn cross_engine_max_checkpoint_delta(&self) -> Option<u64> {
        (!self.checkpoints.is_empty()).then(|| {
            self.checkpoints
                .iter()
                .map(CheckpointObservation::cross_engine_max_abs_delta)
                .max()
                .unwrap_or(0)
        })
    }

    #[must_use]
    pub fn gc_stress_max_checkpoint_delta(&self) -> Option<u64> {
        (!self.checkpoints.is_empty()).then(|| {
            self.checkpoints
                .iter()
                .map(CheckpointObservation::gc_stress_max_abs_delta)
                .max()
                .unwrap_or(0)
        })
    }

    #[must_use]
    pub fn is_cross_engine_exact(&self) -> bool {
        let missing_cross_engine = self.comparison_readings().into_iter().any(|reading| {
            reading.kind == ReadingKind::CrossEngine
                && reading.value.is_none()
                && reading
                    .optional
                    .is_some_and(|mode| !self.is_omission_allowed(mode))
        });
        !missing_cross_engine
            && self.cross_engine_max_abs_delta() == 0
            && self
                .checkpoints
                .iter()
                .all(CheckpointObservation::is_cross_engine_exact)
    }

    #[must_use]
    pub fn max_checkpoint_delta(&self) -> Option<u64> {
        (!self.checkpoints.is_empty()).then(|| {
            self.checkpoints
                .iter()
                .map(CheckpointObservation::max_abs_delta)
                .max()
                .unwrap_or(0)
        })
    }

    #[must_use]
    pub fn max_abs_delta(&self) -> u64 {
        self.all_deltas()
            .into_iter()
            .map(|delta| delta.abs_delta)
            .max()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn max_rel_drift_ppm(&self) -> u64 {
        self.all_deltas()
            .into_iter()
            .map(|delta| delta.rel_drift_ppm)
            .max()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn has_interp_seed_drift(&self) -> bool {
        self.interp_seed_a != self.interp_seed_b
            || self
                .checkpoints
                .iter()
                .any(|cp| cp.interp_seed_a != cp.interp_seed_b)
    }

    #[must_use]
    pub fn has_aot_seed_drift(&self) -> bool {
        self.aot_closed_seed_a != self.aot_closed_seed_b
            || self.aot_open_seed_a != self.aot_open_seed_b
            || self.aot_left_seed_a != self.aot_left_seed_b
            || self.checkpoints.iter().any(|cp| {
                cp.aot_closed_seed_a != cp.aot_closed_seed_b
                    || cp.aot_open_seed_a != cp.aot_open_seed_b
            })
    }

    /// True only when no required/unallowlisted modes are missing and every reading and checkpoint equals `interp_seed_a`.
    #[must_use]
    pub fn is_exact_match(&self) -> bool {
        self.missing_unallowed_modes().is_empty()
            && self.max_abs_delta() == 0
            && self
                .checkpoints
                .iter()
                .all(CheckpointObservation::is_exact_match)
    }
}

/// Aggregate drift statistics for one contract class (`in_contract` or `observes_gc`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassSummary {
    pub contract: ContractClass,
    pub total: usize,
    pub exact_matches: usize,
    pub interp_seed_drifts: usize,
    pub aot_seed_drifts: usize,
    /// Cross-engine drift across all unstressed AOT modes vs `interp_seed_a`.
    pub cross_engine_exact: usize,
    pub cross_engine_median_rel_drift_ppm: u64,
    pub cross_engine_max_rel_drift_ppm: u64,
    pub cross_engine_worst_program: Option<String>,
    /// GC-stress drift (`interp_gc_stress` and `aot_open_gc_stress` vs `interp_seed_a`).
    pub gc_stress_median_rel_drift_ppm: Option<u64>,
    pub gc_stress_max_rel_drift_ppm: Option<u64>,
    pub gc_stress_worst_program: Option<String>,
    /// Combined drift across all comparison columns (cross-engine, seed, and GC stress).
    pub median_rel_drift_ppm: u64,
    pub max_rel_drift_ppm: u64,
    pub max_drift_program: Option<String>,
    pub checkpoints_total: usize,
    pub checkpoints_exact: usize,
    pub cross_engine_checkpoints_exact: usize,
    pub cross_engine_max_checkpoint_delta: u64,
    pub gc_stress_max_checkpoint_delta: u64,
    pub max_checkpoint_delta: u64,
    pub median_closed_ppm: Option<u64>,
    pub max_closed_ppm: Option<u64>,
    pub median_open_ppm: Option<u64>,
    pub max_open_ppm: Option<u64>,
    pub median_left_unmasked_ppm: Option<u64>,
    pub max_left_unmasked_ppm: Option<u64>,
    pub median_left_never_ppm: Option<u64>,
    pub max_left_never_ppm: Option<u64>,
    pub median_left_ppm: Option<u64>,
    pub max_left_ppm: Option<u64>,
    pub median_interp_gc_stress_ppm: Option<u64>,
    pub max_interp_gc_stress_ppm: Option<u64>,
    pub median_aot_open_gc_stress_ppm: Option<u64>,
    pub max_aot_open_gc_stress_ppm: Option<u64>,
}

/// Complete, deterministically ordered drift report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriftReport {
    pub rows: Vec<ProgramMeasurement>,
    pub in_contract: ClassSummary,
    pub observes_gc: ClassSummary,
}

impl DriftReport {
    #[must_use]
    pub fn build(mut rows: Vec<ProgramMeasurement>) -> DriftReport {
        rows.sort_by(|a, b| {
            a.contract
                .cmp(&b.contract)
                .then_with(|| a.name.cmp(&b.name))
        });
        for row in &rows {
            row.assert_positive_telemetry();
        }
        let in_contract = summarize(&rows, ContractClass::InContract);
        let observes_gc = summarize(&rows, ContractClass::ObservesGc);
        DriftReport {
            rows,
            in_contract,
            observes_gc,
        }
    }

    /// Deterministic TSV representation suitable for cross-commit diffing and fail-closed gate validation.
    ///
    /// Includes one `program` row per measured program, one `checkpoint` row (`<program>#<tag>`) per host-callback
    /// checkpoint, exact Rust-computed `# summary` lines for both contract classes, and a `# footer` row-count line.
    #[must_use]
    pub fn to_tsv(&self) -> String {
        let mut out = String::new();
        writeln!(out, "{TSV_HEADER}").expect("in-memory write");
        let mut checkpoint_rows = 0usize;

        for row in &self.rows {
            let interp_gc = opt_u64(row.interp_gc_stress);
            let interp_gc_delta = opt_signed_delta(row.interp_gc_stress_delta());
            let closed_a = opt_u64(row.aot_closed_seed_a);
            let closed_b = opt_u64(row.aot_closed_seed_b);
            let (closed_delta, closed_ratio) = opt_mode_delta(row.aot_closed_delta());
            let open_delta = row.aot_open_delta();
            let open_gc = opt_u64(row.aot_open_gc_stress);
            let open_gc_delta = opt_signed_delta(row.aot_open_gc_stress_delta());
            let left_unmasked = opt_u64(row.aot_left_unmasked);
            let left_unmasked_delta = opt_signed_delta(row.aot_left_unmasked_delta());
            let left_never = opt_u64(row.aot_left_never);
            let left_never_delta = opt_signed_delta(row.aot_left_never_delta());
            let left_a = opt_u64(row.aot_left_seed_a);
            let left_b = opt_u64(row.aot_left_seed_b);
            let (left_delta, left_ratio) = opt_mode_delta(row.aot_left_delta());
            let max_cp = opt_u64(row.max_checkpoint_delta());
            writeln!(
                out,
                "{}\tprogram\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                row.name,
                row.contract.as_str(),
                row.interp_seed_a,
                row.interp_seed_b,
                row.interp_seed_delta(),
                interp_gc,
                interp_gc_delta,
                closed_a,
                closed_b,
                closed_delta,
                closed_ratio,
                row.aot_open_seed_a,
                row.aot_open_seed_b,
                open_delta.signed_delta,
                open_delta.ratio_string(),
                open_gc,
                open_gc_delta,
                left_unmasked,
                left_unmasked_delta,
                left_never,
                left_never_delta,
                left_a,
                left_b,
                left_delta,
                left_ratio,
                max_cp,
                row.max_abs_delta(),
                format_pct_plain(row.max_rel_drift_ppm()),
                row.is_exact_match(),
            )
            .expect("in-memory write");
        }

        for row in &self.rows {
            for cp in &row.checkpoints {
                checkpoint_rows += 1;
                let base = cp.interp_seed_a;
                let interp_seed_delta = i128::from(cp.interp_seed_b) - i128::from(base);
                let interp_gc_delta = i128::from(cp.interp_gc_stress) - i128::from(base);
                let closed_delta = ModeDelta::compute(base, cp.aot_closed_seed_a);
                let open_delta = ModeDelta::compute(base, cp.aot_open_seed_a);
                let open_gc_delta = i128::from(cp.aot_open_gc_stress) - i128::from(base);
                writeln!(
                    out,
                    "{}#{}\tcheckpoint\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t-\t-\t-\t-\t-\t-\t-\t-\t-\t{}\t{}\t{}",
                    row.name,
                    cp.tag,
                    row.contract.as_str(),
                    cp.interp_seed_a,
                    cp.interp_seed_b,
                    interp_seed_delta,
                    cp.interp_gc_stress,
                    interp_gc_delta,
                    cp.aot_closed_seed_a,
                    cp.aot_closed_seed_b,
                    closed_delta.signed_delta,
                    closed_delta.ratio_string(),
                    cp.aot_open_seed_a,
                    cp.aot_open_seed_b,
                    open_delta.signed_delta,
                    open_delta.ratio_string(),
                    cp.aot_open_gc_stress,
                    open_gc_delta,
                    cp.max_abs_delta(),
                    format_pct_plain(cp.max_rel_drift_ppm()),
                    cp.is_exact_match(),
                )
                .expect("in-memory write");
            }
        }

        write_tsv_summary_line(&mut out, &self.in_contract);
        write_tsv_summary_line(&mut out, &self.observes_gc);
        let program_rows = self.rows.len();
        writeln!(
            out,
            "# footer\tprogram_rows={program_rows}\tcheckpoint_rows={checkpoint_rows}\ttotal_data_rows={}",
            program_rows + checkpoint_rows,
        )
        .expect("in-memory write");
        out
    }

    /// Human-readable ASCII table plus concise aggregate summary for CI logs.
    #[must_use]
    pub fn to_human_summary(&self) -> String {
        let mut out = String::new();
        writeln!(out, "=== Cross-Engine Fuel Parity & Drift Report ===").expect("in-memory write");
        writeln!(
            out,
            "{:<38} {:<11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>9}",
            "program",
            "contract",
            "interp_a",
            "interp_gc",
            "aot_closed",
            "aot_open",
            "open_gc",
            "l_unmask",
            "l_never",
            "aot_left",
            "max_drift"
        )
        .expect("in-memory write");
        for row in &self.rows {
            writeln!(
                out,
                "{:<38} {:<11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>9}",
                row.name,
                row.contract.as_str(),
                row.interp_seed_a,
                opt_u64(row.interp_gc_stress),
                opt_u64(row.aot_closed_seed_a),
                row.aot_open_seed_a,
                opt_u64(row.aot_open_gc_stress),
                opt_u64(row.aot_left_unmasked),
                opt_u64(row.aot_left_never),
                opt_u64(row.aot_left_seed_a),
                format_pct(row.max_rel_drift_ppm()),
            )
            .expect("in-memory write");
        }
        for row in &self.rows {
            if !row.checkpoints.is_empty() {
                writeln!(
                    out,
                    "\nHost callback `fuel_left` checkpoints ({}):",
                    row.name
                )
                .expect("in-memory write");
                writeln!(
                    out,
                    "  {:<18} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
                    "checkpoint",
                    "interp_a",
                    "interp_b",
                    "interp_gc",
                    "closed_a",
                    "open_a",
                    "open_gc",
                    "max_delta"
                )
                .expect("in-memory write");
                for cp in &row.checkpoints {
                    writeln!(
                        out,
                        "  {:<18} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
                        cp.tag,
                        cp.interp_seed_a,
                        cp.interp_seed_b,
                        cp.interp_gc_stress,
                        cp.aot_closed_seed_a,
                        cp.aot_open_seed_a,
                        cp.aot_open_gc_stress,
                        cp.max_abs_delta(),
                    )
                    .expect("in-memory write");
                }
            }
        }
        writeln!(out).expect("in-memory write");
        write_class_summary(&mut out, &self.in_contract);
        write_class_summary(&mut out, &self.observes_gc);
        out
    }

    /// Strict parity assertion: fails if any `in_contract` program has an unallowlisted missing measurement or
    /// non-zero fuel drift across seeds, modes, left-everywhere controls, GC stress, or host-callback checkpoints.
    /// `observes_gc` programs are reported but excluded from the strict contract.
    pub fn check_strict(&self) -> Result<(), String> {
        let mut violations = Vec::new();
        for row in &self.rows {
            if row.contract != ContractClass::InContract {
                continue;
            }
            if row.is_exact_match() {
                continue;
            }
            let mut details = Vec::new();
            for reading in row.comparison_readings() {
                match (reading.value, reading.optional) {
                    (None, Some(mode)) if !row.is_omission_allowed(mode) => {
                        details.push(format!("missing {} (not allowlisted)", mode.label()));
                    }
                    (Some(value), _) if value != row.interp_seed_a => {
                        details.push(format!(
                            "{}={value} (delta={:+})",
                            reading.label,
                            i128::from(value) - i128::from(row.interp_seed_a),
                        ));
                    }
                    _ => {}
                }
            }
            let bad_checkpoints: Vec<String> = row
                .checkpoints
                .iter()
                .filter(|cp| !cp.is_exact_match())
                .map(|cp| format!("{}(max_delta={})", cp.tag, cp.max_abs_delta()))
                .collect();
            if !bad_checkpoints.is_empty() {
                details.push(format!("checkpoints=[{}]", bad_checkpoints.join(", ")));
            }
            violations.push(format!(
                "  {} (interp_a={}): {}",
                row.name,
                row.interp_seed_a,
                details.join(", ")
            ));
        }
        if violations.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "strict fuel parity failed: {}/{} in_contract programs failed strict parity:\n{}",
                violations.len(),
                self.in_contract.total,
                violations.join("\n")
            ))
        }
    }
}

/// Parses `LUAGEE_FUEL_PARITY_STRICT` with explicit validation so typos fail fast.
/// Strict zero-drift parity is enabled by default (`None` / `""`).
pub fn parse_strict_toggle(value: Option<&str>) -> Result<bool, String> {
    match value.map(str::trim) {
        None | Some("" | "1" | "true" | "on") => Ok(true),
        Some("0" | "false" | "off") => Ok(false),
        Some(other) => Err(format!(
            "invalid LUAGEE_FUEL_PARITY_STRICT value {other:?} (expected 0/1/false/true/off/on)"
        )),
    }
}

fn mode_stats<'a>(
    subset: &[&'a ProgramMeasurement],
    extract: impl Fn(&'a ProgramMeasurement) -> Option<ModeDelta>,
) -> (Option<u64>, Option<u64>) {
    let mut ppms: Vec<u64> = subset
        .iter()
        .filter_map(|row| extract(row).map(|delta| delta.rel_drift_ppm))
        .collect();
    let max = ppms.iter().copied().max();
    let median = median_u64(&mut ppms);
    (median, max)
}

fn summarize(rows: &[ProgramMeasurement], contract: ContractClass) -> ClassSummary {
    let subset: Vec<&ProgramMeasurement> =
        rows.iter().filter(|row| row.contract == contract).collect();
    let total = subset.len();
    let exact_matches = subset.iter().filter(|row| row.is_exact_match()).count();
    let interp_seed_drifts = subset
        .iter()
        .filter(|row| row.has_interp_seed_drift())
        .count();
    let aot_seed_drifts = subset.iter().filter(|row| row.has_aot_seed_drift()).count();

    let cross_engine_exact = subset
        .iter()
        .filter(|row| row.is_cross_engine_exact())
        .count();
    let mut cross_engine_ppms: Vec<u64> = subset
        .iter()
        .map(|row| row.cross_engine_max_rel_drift_ppm())
        .collect();
    let cross_engine_median_rel_drift_ppm = median_u64(&mut cross_engine_ppms).unwrap_or(0);
    let cross_engine_worst = subset.iter().max_by(|a, b| {
        a.cross_engine_max_rel_drift_ppm()
            .cmp(&b.cross_engine_max_rel_drift_ppm())
            .then_with(|| {
                a.cross_engine_max_abs_delta()
                    .cmp(&b.cross_engine_max_abs_delta())
            })
            .then_with(|| b.name.cmp(&a.name))
    });
    let cross_engine_max_rel_drift_ppm =
        cross_engine_worst.map_or(0, |row| row.cross_engine_max_rel_drift_ppm());
    let cross_engine_worst_program = cross_engine_worst.map(|row| row.name.clone());

    let mut gc_stress_ppms: Vec<u64> = subset
        .iter()
        .filter_map(|row| row.gc_stress_max_rel_drift_ppm())
        .collect();
    let gc_stress_median_rel_drift_ppm = median_u64(&mut gc_stress_ppms);
    let gc_stress_worst = subset
        .iter()
        .filter_map(|row| {
            Some((
                row,
                row.gc_stress_max_rel_drift_ppm()?,
                row.gc_stress_max_abs_delta()?,
            ))
        })
        .max_by(|(row_a, ppm_a, abs_a), (row_b, ppm_b, abs_b)| {
            ppm_a
                .cmp(ppm_b)
                .then_with(|| abs_a.cmp(abs_b))
                .then_with(|| row_b.name.cmp(&row_a.name))
        });
    let gc_stress_max_rel_drift_ppm = gc_stress_worst.map(|(_, ppm, _)| ppm);
    let gc_stress_worst_program = gc_stress_worst.map(|(row, _, _)| row.name.clone());

    let mut all_ppms: Vec<u64> = subset.iter().map(|row| row.max_rel_drift_ppm()).collect();
    let median_rel_drift_ppm = median_u64(&mut all_ppms).unwrap_or(0);
    let worst = subset.iter().max_by(|a, b| {
        a.max_rel_drift_ppm()
            .cmp(&b.max_rel_drift_ppm())
            .then_with(|| a.max_abs_delta().cmp(&b.max_abs_delta()))
            .then_with(|| b.name.cmp(&a.name))
    });
    let max_rel_drift_ppm = worst.map_or(0, |row| row.max_rel_drift_ppm());
    let max_drift_program = worst.map(|row| row.name.clone());

    let checkpoints_total: usize = subset.iter().map(|row| row.checkpoints.len()).sum();
    let checkpoints_exact: usize = subset
        .iter()
        .flat_map(|row| row.checkpoints.iter())
        .filter(|cp| cp.is_exact_match())
        .count();
    let cross_engine_checkpoints_exact: usize = subset
        .iter()
        .flat_map(|row| row.checkpoints.iter())
        .filter(|cp| cp.is_cross_engine_exact())
        .count();
    let cross_engine_max_checkpoint_delta = subset
        .iter()
        .filter_map(|row| row.cross_engine_max_checkpoint_delta())
        .max()
        .unwrap_or(0);
    let gc_stress_max_checkpoint_delta = subset
        .iter()
        .filter_map(|row| row.gc_stress_max_checkpoint_delta())
        .max()
        .unwrap_or(0);
    let max_checkpoint_delta = subset
        .iter()
        .filter_map(|row| row.max_checkpoint_delta())
        .max()
        .unwrap_or(0);

    let (median_closed_ppm, max_closed_ppm) = mode_stats(&subset, |r| r.aot_closed_delta());
    let (median_open_ppm, max_open_ppm) = mode_stats(&subset, |r| Some(r.aot_open_delta()));
    let (median_left_unmasked_ppm, max_left_unmasked_ppm) =
        mode_stats(&subset, |r| r.aot_left_unmasked_delta());
    let (median_left_never_ppm, max_left_never_ppm) =
        mode_stats(&subset, |r| r.aot_left_never_delta());
    let (median_left_ppm, max_left_ppm) = mode_stats(&subset, |r| r.aot_left_delta());
    let (median_interp_gc_stress_ppm, max_interp_gc_stress_ppm) =
        mode_stats(&subset, |r| r.interp_gc_stress_delta());
    let (median_aot_open_gc_stress_ppm, max_aot_open_gc_stress_ppm) =
        mode_stats(&subset, |r| r.aot_open_gc_stress_delta());

    ClassSummary {
        contract,
        total,
        exact_matches,
        interp_seed_drifts,
        aot_seed_drifts,
        cross_engine_exact,
        cross_engine_median_rel_drift_ppm,
        cross_engine_max_rel_drift_ppm,
        cross_engine_worst_program,
        gc_stress_median_rel_drift_ppm,
        gc_stress_max_rel_drift_ppm,
        gc_stress_worst_program,
        median_rel_drift_ppm,
        max_rel_drift_ppm,
        max_drift_program,
        checkpoints_total,
        checkpoints_exact,
        cross_engine_checkpoints_exact,
        cross_engine_max_checkpoint_delta,
        gc_stress_max_checkpoint_delta,
        max_checkpoint_delta,
        median_closed_ppm,
        max_closed_ppm,
        median_open_ppm,
        max_open_ppm,
        median_left_unmasked_ppm,
        max_left_unmasked_ppm,
        median_left_never_ppm,
        max_left_never_ppm,
        median_left_ppm,
        max_left_ppm,
        median_interp_gc_stress_ppm,
        max_interp_gc_stress_ppm,
        median_aot_open_gc_stress_ppm,
        max_aot_open_gc_stress_ppm,
    }
}

fn write_tsv_summary_line(out: &mut String, summary: &ClassSummary) {
    let cross_worst = summary.cross_engine_worst_program.as_deref().unwrap_or("-");
    let gc_worst = summary.gc_stress_worst_program.as_deref().unwrap_or("-");
    let worst = summary.max_drift_program.as_deref().unwrap_or("-");
    writeln!(
        out,
        "# summary\t{}\tprograms={}\texact={}\tinterp_seed_drift={}\taot_seed_drift={}\t\
         cross_engine_exact={}\tcross_engine_median_pct={}\tcross_engine_max_pct={}\tcross_engine_worst={}\t\
         gc_stress_median_pct={}\tgc_stress_max_pct={}\tgc_stress_worst={}\t\
         median_max_drift_pct={}\tmax_drift_pct={}\tworst={}\t\
         checkpoints={}\tcheckpoints_exact={}\tcross_engine_checkpoints_exact={}\t\
         cross_engine_checkpoint_max_delta={}\tgc_stress_checkpoint_max_delta={}\tmax_checkpoint_delta={}\t\
         closed_median_pct={}\tclosed_max_pct={}\topen_median_pct={}\topen_max_pct={}\t\
         left_unmasked_median_pct={}\tleft_unmasked_max_pct={}\t\
         left_never_median_pct={}\tleft_never_max_pct={}\t\
         left_median_pct={}\tleft_max_pct={}\t\
         interp_gc_median_pct={}\tinterp_gc_max_pct={}\t\
         aot_gc_median_pct={}\taot_gc_max_pct={}",
        summary.contract.as_str(),
        summary.total,
        summary.exact_matches,
        summary.interp_seed_drifts,
        summary.aot_seed_drifts,
        summary.cross_engine_exact,
        format_pct_plain(summary.cross_engine_median_rel_drift_ppm),
        format_pct_plain(summary.cross_engine_max_rel_drift_ppm),
        cross_worst,
        opt_pct_plain(summary.gc_stress_median_rel_drift_ppm),
        opt_pct_plain(summary.gc_stress_max_rel_drift_ppm),
        gc_worst,
        format_pct_plain(summary.median_rel_drift_ppm),
        format_pct_plain(summary.max_rel_drift_ppm),
        worst,
        summary.checkpoints_total,
        summary.checkpoints_exact,
        summary.cross_engine_checkpoints_exact,
        summary.cross_engine_max_checkpoint_delta,
        summary.gc_stress_max_checkpoint_delta,
        summary.max_checkpoint_delta,
        opt_pct_plain(summary.median_closed_ppm),
        opt_pct_plain(summary.max_closed_ppm),
        opt_pct_plain(summary.median_open_ppm),
        opt_pct_plain(summary.max_open_ppm),
        opt_pct_plain(summary.median_left_unmasked_ppm),
        opt_pct_plain(summary.max_left_unmasked_ppm),
        opt_pct_plain(summary.median_left_never_ppm),
        opt_pct_plain(summary.max_left_never_ppm),
        opt_pct_plain(summary.median_left_ppm),
        opt_pct_plain(summary.max_left_ppm),
        opt_pct_plain(summary.median_interp_gc_stress_ppm),
        opt_pct_plain(summary.max_interp_gc_stress_ppm),
        opt_pct_plain(summary.median_aot_open_gc_stress_ppm),
        opt_pct_plain(summary.max_aot_open_gc_stress_ppm),
    )
    .expect("in-memory write");
}

fn write_class_summary(out: &mut String, summary: &ClassSummary) {
    let cross_worst = summary.cross_engine_worst_program.as_deref().unwrap_or("-");
    let gc_worst = summary.gc_stress_worst_program.as_deref().unwrap_or("-");
    let worst = summary.max_drift_program.as_deref().unwrap_or("-");
    writeln!(
        out,
        "summary[{}]: count={} exact={} interp_seed_drift={} aot_seed_drift={} \
         cross_engine(exact={}, med={}, max={}, worst={}) \
         gc_stress(med={}, max={}, worst={}) \
         overall(med={}, max={}, worst={}) \
         checkpoints={} (exact={}, cross_engine_exact={}, cross_engine_max_delta={}, gc_stress_max_delta={}, max_delta={})",
        summary.contract.as_str(),
        summary.total,
        summary.exact_matches,
        summary.interp_seed_drifts,
        summary.aot_seed_drifts,
        summary.cross_engine_exact,
        format_pct(summary.cross_engine_median_rel_drift_ppm),
        format_pct(summary.cross_engine_max_rel_drift_ppm),
        cross_worst,
        opt_pct(summary.gc_stress_median_rel_drift_ppm),
        opt_pct(summary.gc_stress_max_rel_drift_ppm),
        gc_worst,
        format_pct(summary.median_rel_drift_ppm),
        format_pct(summary.max_rel_drift_ppm),
        worst,
        summary.checkpoints_total,
        summary.checkpoints_exact,
        summary.cross_engine_checkpoints_exact,
        summary.cross_engine_max_checkpoint_delta,
        summary.gc_stress_max_checkpoint_delta,
        summary.max_checkpoint_delta,
    )
    .expect("in-memory write");
    writeln!(
        out,
        "  per-mode drift: closed(med={}, max={}) open(med={}, max={}) \
         left_build(med={}, max={}) left_never(med={}, max={}) left(med={}, max={}) \
         interp_gc(med={}, max={}) aot_gc(med={}, max={})",
        opt_pct(summary.median_closed_ppm),
        opt_pct(summary.max_closed_ppm),
        opt_pct(summary.median_open_ppm),
        opt_pct(summary.max_open_ppm),
        opt_pct(summary.median_left_unmasked_ppm),
        opt_pct(summary.max_left_unmasked_ppm),
        opt_pct(summary.median_left_never_ppm),
        opt_pct(summary.max_left_never_ppm),
        opt_pct(summary.median_left_ppm),
        opt_pct(summary.max_left_ppm),
        opt_pct(summary.median_interp_gc_stress_ppm),
        opt_pct(summary.max_interp_gc_stress_ppm),
        opt_pct(summary.median_aot_open_gc_stress_ppm),
        opt_pct(summary.max_aot_open_gc_stress_ppm),
    )
    .expect("in-memory write");
}

fn median_u64(values: &mut [u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        let sum = u128::from(values[mid - 1]) + u128::from(values[mid]);
        Some((sum / 2) as u64)
    }
}

fn opt_u64(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_owned(), |v| v.to_string())
}

fn opt_signed_delta(delta: Option<ModeDelta>) -> String {
    delta.map_or_else(|| "-".to_owned(), |d| d.signed_delta.to_string())
}

fn opt_mode_delta(delta: Option<ModeDelta>) -> (String, String) {
    match delta {
        Some(d) => (d.signed_delta.to_string(), d.ratio_string()),
        None => ("-".to_owned(), "-".to_owned()),
    }
}

fn format_ratio(ten_thousandths: u128) -> String {
    format!(
        "{}.{:04}",
        ten_thousandths / RATIO_SCALE,
        ten_thousandths % RATIO_SCALE
    )
}

/// Formats ppm (`1_000_000` == `100.00`) as `xx.xx` without trailing `%` (for TSV).
pub fn format_pct_plain(ppm: u64) -> String {
    let hundredths = (u128::from(ppm) + 50) / 100;
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

/// Formats ppm (`1_000_000` == `100.00%`) as `xx.xx%`.
pub fn format_pct(ppm: u64) -> String {
    format!("{}%", format_pct_plain(ppm))
}

fn opt_pct_plain(ppm: Option<u64>) -> String {
    ppm.map_or_else(|| "-".to_owned(), format_pct_plain)
}

fn opt_pct(ppm: Option<u64>) -> String {
    ppm.map_or_else(|| "-".to_owned(), format_pct)
}
