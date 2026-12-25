//! Deterministic fuel-drift computation, table/TSV rendering, summary statistics, and strict-parity assertions.
//!
//! All ratios and relative drift percentages use exact integer fixed-point arithmetic (`u128`) so reports are
//! platform-independent and satisfy the workspace `clippy::float_arithmetic` lint.

use std::fmt::Write as _;

/// Parts-per-million scale (`1_000_000` == 100.00%).
const PPM_SCALE: u128 = 1_000_000;
/// Fixed-point ratio scale (`10_000` == `1.0000`).
const RATIO_SCALE: u128 = 10_000;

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

/// Fuel consumed up to a mid-execution host callback (`budget - vm.fuel_left()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointObservation {
    pub tag: String,
    pub interp_seed_a: u64,
    pub interp_seed_b: u64,
    pub aot_closed_seed_a: u64,
    pub aot_closed_seed_b: u64,
    pub aot_open_seed_a: u64,
    pub aot_open_seed_b: u64,
}

impl CheckpointObservation {
    #[must_use]
    pub fn is_exact_match(&self) -> bool {
        let base = self.interp_seed_a;
        self.interp_seed_b == base
            && self.aot_closed_seed_a == base
            && self.aot_closed_seed_b == base
            && self.aot_open_seed_a == base
            && self.aot_open_seed_b == base
    }

    #[must_use]
    pub fn max_abs_delta(&self) -> u64 {
        let base = self.interp_seed_a;
        [
            self.interp_seed_b,
            self.aot_closed_seed_a,
            self.aot_closed_seed_b,
            self.aot_open_seed_a,
            self.aot_open_seed_b,
        ]
        .into_iter()
        .map(|value| value.abs_diff(base))
        .max()
        .unwrap_or(0)
    }
}

/// Measured fuel consumption of a single program across engines, compilation modes, and hash seeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramMeasurement {
    pub name: String,
    pub contract: ContractClass,
    pub interp_seed_a: u64,
    pub interp_seed_b: u64,
    /// Closed AOT (`--fuel --closed`) with default and second hash seeds; `None` for open-only dynamic-load programs.
    pub aot_closed_seed_a: Option<u64>,
    pub aot_closed_seed_b: Option<u64>,
    /// Open AOT (`--fuel --open`) with default and second hash seeds (unmasked: `LUAGEE_AOT_LEAVE` unset).
    pub aot_open_seed_a: u64,
    pub aot_open_seed_b: u64,
    /// Left-everywhere AOT (`--fuel`, `exits_everywhere`, `LUAGEE_AOT_LEAVE=1`); `None` when not applicable (hosted).
    pub aot_left: Option<u64>,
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
    /// Checks baseline telemetry invariants: every recorded engine/mode spent finite positive fuel.
    pub fn assert_positive_telemetry(&self) {
        assert!(
            self.interp_seed_a > 0,
            "{}: interp_seed_a reported 0 fuel",
            self.name
        );
        assert!(
            self.interp_seed_b > 0,
            "{}: interp_seed_b reported 0 fuel",
            self.name
        );
        if let Some(v) = self.aot_closed_seed_a {
            assert!(v > 0, "{}: aot_closed_seed_a reported 0 fuel", self.name);
        }
        if let Some(v) = self.aot_closed_seed_b {
            assert!(v > 0, "{}: aot_closed_seed_b reported 0 fuel", self.name);
        }
        assert!(
            self.aot_open_seed_a > 0,
            "{}: aot_open_seed_a reported 0 fuel",
            self.name
        );
        assert!(
            self.aot_open_seed_b > 0,
            "{}: aot_open_seed_b reported 0 fuel",
            self.name
        );
        if let Some(v) = self.aot_left {
            assert!(v > 0, "{}: aot_left reported 0 fuel", self.name);
        }
        for checkpoint in &self.checkpoints {
            assert!(
                checkpoint.interp_seed_a > 0
                    && checkpoint.interp_seed_b > 0
                    && checkpoint.aot_closed_seed_a > 0
                    && checkpoint.aot_closed_seed_b > 0
                    && checkpoint.aot_open_seed_a > 0
                    && checkpoint.aot_open_seed_b > 0,
                "{}: checkpoint `{}` reported 0 fuel: {checkpoint:?}",
                self.name,
                checkpoint.tag
            );
        }
    }

    #[must_use]
    pub fn interp_seed_delta(&self) -> i128 {
        i128::from(self.interp_seed_b) - i128::from(self.interp_seed_a)
    }

    #[must_use]
    pub fn aot_closed_delta(&self) -> Option<ModeDelta> {
        self.aot_closed_seed_a
            .map(|value| ModeDelta::compute(self.interp_seed_a, value))
    }

    #[must_use]
    pub fn aot_open_delta(&self) -> ModeDelta {
        ModeDelta::compute(self.interp_seed_a, self.aot_open_seed_a)
    }

    #[must_use]
    pub fn aot_left_delta(&self) -> Option<ModeDelta> {
        self.aot_left
            .map(|value| ModeDelta::compute(self.interp_seed_a, value))
    }

    /// Every measured total-fuel reading compared against `interp_seed_a`.
    fn all_deltas(&self) -> Vec<ModeDelta> {
        let base = self.interp_seed_a;
        let mut out = Vec::with_capacity(6);
        out.push(ModeDelta::compute(base, self.interp_seed_b));
        if let Some(v) = self.aot_closed_seed_a {
            out.push(ModeDelta::compute(base, v));
        }
        if let Some(v) = self.aot_closed_seed_b {
            out.push(ModeDelta::compute(base, v));
        }
        out.push(ModeDelta::compute(base, self.aot_open_seed_a));
        out.push(ModeDelta::compute(base, self.aot_open_seed_b));
        if let Some(v) = self.aot_left {
            out.push(ModeDelta::compute(base, v));
        }
        out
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
            || self.checkpoints.iter().any(|cp| {
                cp.aot_closed_seed_a != cp.aot_closed_seed_b
                    || cp.aot_open_seed_a != cp.aot_open_seed_b
            })
    }

    /// True only when every total-fuel reading and every host checkpoint equals `interp_seed_a` with zero delta.
    #[must_use]
    pub fn is_exact_match(&self) -> bool {
        self.max_abs_delta() == 0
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
    pub median_rel_drift_ppm: u64,
    pub max_rel_drift_ppm: u64,
    pub max_drift_program: Option<String>,
    pub median_closed_ppm: Option<u64>,
    pub max_closed_ppm: Option<u64>,
    pub median_open_ppm: Option<u64>,
    pub max_open_ppm: Option<u64>,
    pub median_left_ppm: Option<u64>,
    pub max_left_ppm: Option<u64>,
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

    /// Deterministic TSV representation suitable for cross-commit diffing and spreadsheet import.
    #[must_use]
    pub fn to_tsv(&self) -> String {
        let mut out = String::from(
            "program\tcontract\tinterp_seed_a\tinterp_seed_b\tinterp_seed_delta\t\
             aot_closed\taot_closed_seed_b\taot_closed_delta\taot_closed_ratio\t\
             aot_open\taot_open_seed_b\taot_open_delta\taot_open_ratio\t\
             aot_left\taot_left_delta\taot_left_ratio\t\
             max_abs_delta\tmax_rel_drift_pct\texact_match\n",
        );
        for row in &self.rows {
            let closed_a = opt_u64(row.aot_closed_seed_a);
            let closed_b = opt_u64(row.aot_closed_seed_b);
            let (closed_delta, closed_ratio) = opt_mode_delta(row.aot_closed_delta());
            let open_delta = row.aot_open_delta();
            let left_val = opt_u64(row.aot_left);
            let (left_delta, left_ratio) = opt_mode_delta(row.aot_left_delta());
            writeln!(
                out,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                row.name,
                row.contract.as_str(),
                row.interp_seed_a,
                row.interp_seed_b,
                row.interp_seed_delta(),
                closed_a,
                closed_b,
                closed_delta,
                closed_ratio,
                row.aot_open_seed_a,
                row.aot_open_seed_b,
                open_delta.signed_delta,
                open_delta.ratio_string(),
                left_val,
                left_delta,
                left_ratio,
                row.max_abs_delta(),
                format_pct_plain(row.max_rel_drift_ppm()),
                row.is_exact_match(),
            )
            .expect("in-memory write");
        }
        out
    }

    /// Human-readable ASCII table plus concise aggregate summary for CI logs.
    #[must_use]
    pub fn to_human_summary(&self) -> String {
        let mut out = String::new();
        writeln!(out, "=== Cross-Engine Fuel Parity & Drift Report ===").expect("in-memory write");
        writeln!(
            out,
            "{:<38} {:<11} {:>12} {:>12} {:>12} {:>9} {:>12} {:>9} {:>12} {:>9} {:>9}",
            "program",
            "contract",
            "interp_a",
            "interp_b",
            "aot_closed",
            "c/i",
            "aot_open",
            "o/i",
            "aot_left",
            "l/i",
            "max_drift"
        )
        .expect("in-memory write");
        for row in &self.rows {
            let closed_val = opt_u64(row.aot_closed_seed_a);
            let closed_ratio = row
                .aot_closed_delta()
                .map_or_else(|| "-".to_owned(), |d| format!("{}x", d.ratio_string()));
            let open_ratio = format!("{}x", row.aot_open_delta().ratio_string());
            let left_val = opt_u64(row.aot_left);
            let left_ratio = row
                .aot_left_delta()
                .map_or_else(|| "-".to_owned(), |d| format!("{}x", d.ratio_string()));
            writeln!(
                out,
                "{:<38} {:<11} {:>12} {:>12} {:>12} {:>9} {:>12} {:>9} {:>12} {:>9} {:>9}",
                row.name,
                row.contract.as_str(),
                row.interp_seed_a,
                row.interp_seed_b,
                closed_val,
                closed_ratio,
                row.aot_open_seed_a,
                open_ratio,
                left_val,
                left_ratio,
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
                    "  {:<18} {:>10} {:>10} {:>10} {:>10} {:>10}",
                    "checkpoint", "interp_a", "interp_b", "closed_a", "open_a", "max_delta"
                )
                .expect("in-memory write");
                for cp in &row.checkpoints {
                    writeln!(
                        out,
                        "  {:<18} {:>10} {:>10} {:>10} {:>10} {:>10}",
                        cp.tag,
                        cp.interp_seed_a,
                        cp.interp_seed_b,
                        cp.aot_closed_seed_a,
                        cp.aot_open_seed_a,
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

    /// Strict parity assertion: fails if any `in_contract` program has non-zero fuel drift across seeds, modes, or
    /// host-callback checkpoints. `observes_gc` programs are reported but excluded from the strict contract.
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
            if row.interp_seed_b != row.interp_seed_a {
                details.push(format!(
                    "interp_seed_b={} (delta={:+})",
                    row.interp_seed_b,
                    row.interp_seed_delta()
                ));
            }
            if let Some(v) = row.aot_closed_seed_a.filter(|&v| v != row.interp_seed_a) {
                details.push(format!(
                    "aot_closed={} (delta={:+})",
                    v,
                    i128::from(v) - i128::from(row.interp_seed_a)
                ));
            }
            if let Some(v) = row.aot_closed_seed_b.filter(|&v| v != row.interp_seed_a) {
                details.push(format!(
                    "aot_closed_seed_b={} (delta={:+})",
                    v,
                    i128::from(v) - i128::from(row.interp_seed_a)
                ));
            }
            if row.aot_open_seed_a != row.interp_seed_a {
                details.push(format!(
                    "aot_open={} (delta={:+})",
                    row.aot_open_seed_a,
                    row.aot_open_delta().signed_delta
                ));
            }
            if row.aot_open_seed_b != row.interp_seed_a {
                details.push(format!(
                    "aot_open_seed_b={} (delta={:+})",
                    row.aot_open_seed_b,
                    i128::from(row.aot_open_seed_b) - i128::from(row.interp_seed_a)
                ));
            }
            if let Some(v) = row.aot_left.filter(|&v| v != row.interp_seed_a) {
                details.push(format!(
                    "aot_left={} (delta={:+})",
                    v,
                    i128::from(v) - i128::from(row.interp_seed_a)
                ));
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
                "strict fuel parity failed: {}/{} in_contract programs have non-zero fuel drift:\n{}",
                violations.len(),
                self.in_contract.total,
                violations.join("\n")
            ))
        }
    }
}

/// Parses `LUAGEE_FUEL_PARITY_STRICT` with explicit validation so typos fail fast.
pub fn parse_strict_toggle(value: Option<&str>) -> Result<bool, String> {
    match value.map(str::trim) {
        None | Some("" | "0" | "false" | "off") => Ok(false),
        Some("1" | "true" | "on") => Ok(true),
        Some(other) => Err(format!(
            "invalid LUAGEE_FUEL_PARITY_STRICT value {other:?} (expected 0/1/false/true/off/on)"
        )),
    }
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

    let mut closed_ppms: Vec<u64> = subset
        .iter()
        .filter_map(|row| row.aot_closed_delta().map(|d| d.rel_drift_ppm))
        .collect();
    let mut open_ppms: Vec<u64> = subset
        .iter()
        .map(|row| row.aot_open_delta().rel_drift_ppm)
        .collect();
    let mut left_ppms: Vec<u64> = subset
        .iter()
        .filter_map(|row| row.aot_left_delta().map(|d| d.rel_drift_ppm))
        .collect();

    ClassSummary {
        contract,
        total,
        exact_matches,
        interp_seed_drifts,
        aot_seed_drifts,
        median_rel_drift_ppm,
        max_rel_drift_ppm,
        max_drift_program,
        median_closed_ppm: median_u64(&mut closed_ppms),
        max_closed_ppm: closed_ppms.iter().copied().max(),
        median_open_ppm: median_u64(&mut open_ppms),
        max_open_ppm: open_ppms.iter().copied().max(),
        median_left_ppm: median_u64(&mut left_ppms),
        max_left_ppm: left_ppms.iter().copied().max(),
    }
}

fn write_class_summary(out: &mut String, summary: &ClassSummary) {
    let worst = summary.max_drift_program.as_deref().unwrap_or("-");
    writeln!(
        out,
        "summary[{}]: count={} exact={} interp_seed_drift={} aot_seed_drift={} \
         median_max_drift={} max_drift={} (worst={})",
        summary.contract.as_str(),
        summary.total,
        summary.exact_matches,
        summary.interp_seed_drifts,
        summary.aot_seed_drifts,
        format_pct(summary.median_rel_drift_ppm),
        format_pct(summary.max_rel_drift_ppm),
        worst,
    )
    .expect("in-memory write");
    writeln!(
        out,
        "  per-mode drift: closed(med={}, max={}) open(med={}, max={}) left(med={}, max={})",
        opt_pct(summary.median_closed_ppm),
        opt_pct(summary.max_closed_ppm),
        opt_pct(summary.median_open_ppm),
        opt_pct(summary.max_open_ppm),
        opt_pct(summary.median_left_ppm),
        opt_pct(summary.max_left_ppm),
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

fn opt_pct(ppm: Option<u64>) -> String {
    ppm.map_or_else(|| "-".to_owned(), format_pct)
}
