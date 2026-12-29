//! Compiles constant patterns to Rust from `luagee_core::pattern::AnalyzedPattern`.
//!
//! Each item lowers directly from the shared analyzed form into specialized Rust code with the exact same
//! settled-repetition decisions, step accounting, and recursion limit (`Limits::pattern_depth`) as runtime pattern
//! execution.

use std::fmt::Write;

use luagee_core::pattern::{AnalyzedOp, AnalyzedPattern, ByteSet, STRAIGHT_STEP_UNITS, op_units};

use super::super::flow::Many;
use super::super::hir::{Expr, Kind, Name, VarId};
use super::super::plan::Repr;
use super::super::ty::{self, BUILTIN, FUNC, NIL, NUM, STR, TABLE, Ty};
use super::{Emit, Val, Values, bytes};
use crate::rt::{Value, lib};

/// Rust expression testing whether `byte` belongs to `set`.
fn set_test(set: ByteSet, byte: &str) -> String {
    if set == ByteSet::ALL || set == ByteSet::NONE {
        return (set == ByteSet::ALL).to_string();
    }
    if let Some(one) = set.single() {
        return format!("{byte} == {one}");
    }
    if let Some(one) = set.not().single() {
        return format!("{byte} != {one}");
    }
    for (candidate, not) in [(set, ""), (set.not(), "!")] {
        let ranges = candidate.ranges();
        if ranges.len() <= 3 {
            let ranges: Vec<String> = ranges
                .iter()
                .map(|(low, high)| format!("{low}..={high}"))
                .collect();
            return format!("{not}matches!({byte}, {})", ranges.join(" | "));
        }
    }
    format!("ByteSet({:?}).has({byte})", set.0)
}

/// Code that counts steps when the compiled program tracks fuel.
fn steps(counts: bool, count: &str) -> String {
    if counts {
        format!("trial.steps({count})?;\n")
    } else {
        String::new()
    }
}

/// Code that scans a run of bytes in `set` starting at `i` (bounded by remaining fuel when `counts` is true).
fn emit_scan(code: &mut String, set: ByteSet, counts: bool) {
    if counts {
        writeln!(code, "let limit = trial.scan_limit(s.len() - i);").ok();
        match set.not().single() {
            _ if set == ByteSet::ALL => code.push_str("i += limit;\n"),
            Some(end) => {
                writeln!(
                    code,
                    "i += find_byte(&s[i..i + limit], {end}).unwrap_or(limit);"
                )
                .ok();
            }
            None => {
                let test = set_test(set, "b");
                writeln!(
                    code,
                    "for &b in &s[i..i + limit] {{ if !({test}) {{ break; }} i += 1; }}"
                )
                .ok();
            }
        }
    } else {
        match set.not().single() {
            _ if set == ByteSet::ALL => code.push_str("i = s.len();\n"),
            Some(end) => {
                writeln!(
                    code,
                    "i += find_byte(&s[i..], {end}).unwrap_or(s.len() - i);"
                )
                .ok();
            }
            None => {
                let test = set_test(set, "b");
                writeln!(
                    code,
                    "for &b in &s[i..] {{ if !({test}) {{ break; }} i += 1; }}"
                )
                .ok();
            }
        }
    }
}

/// Continuation function name for `(at, budget)` inside compiled pattern `name`.
fn cont_name(name: &str, at: usize, budget: usize, counts: bool) -> String {
    if counts {
        format!("{name}_{at}_{budget}")
    } else {
        format!("{name}_{at}")
    }
}

/// Emits Rust matching `analyzed.ops()[from..]` at position `i`, pushing any needed `(op_idx, budget)` continuations
/// to `apart`.
fn emit_ops(
    analyzed: &AnalyzedPattern,
    counts: bool,
    from: usize,
    mut budget: usize,
    name: &str,
    apart: &mut Vec<(usize, usize)>,
) -> String {
    let mut code = String::new();
    let ops = analyzed.ops();
    let mut at = from;
    while let Some(&op) = ops.get(at) {
        at += 1;
        if counts {
            let cost = op_units(op);
            if cost > 0 {
                if cost > budget {
                    let extra = (cost - budget).div_ceil(STRAIGHT_STEP_UNITS);
                    code.push_str(&steps(true, &extra.to_string()));
                    budget += extra * STRAIGHT_STEP_UNITS;
                }
                budget -= cost;
            }
        }
        match op {
            AnalyzedOp::Literal { start, len } => {
                let lit = analyzed.literal(start, len);
                if len == 1 {
                    writeln!(
                        code,
                        "if i >= s.len() || s[i] != {} {{ return Ok(None); }}\ni += 1;",
                        lit[0]
                    )
                    .ok();
                } else {
                    writeln!(
                        code,
                        "if !s[i..].starts_with({}) {{ return Ok(None); }}\ni += {len};",
                        bytes(lit)
                    )
                    .ok();
                }
            }
            AnalyzedOp::Byte(set_id) => {
                let set = analyzed.byte_set(set_id);
                writeln!(
                    code,
                    "if i >= s.len() || !({}) {{ return Ok(None); }}\ni += 1;",
                    set_test(set, "s[i]")
                )
                .ok();
            }
            AnalyzedOp::Possessive {
                set: set_id,
                at_least_one,
            } => {
                let set = analyzed.byte_set(set_id);
                if at_least_one {
                    let test = set_test(set, "s[i]");
                    writeln!(
                        code,
                        "if i >= s.len() || !({test}) {{ return Ok(None); }}\ni += 1;"
                    )
                    .ok();
                }
                if counts {
                    writeln!(code, "let low = i;").ok();
                }
                emit_scan(&mut code, set, counts);
                code.push_str(&steps(counts, "i - low"));
            }
            AnalyzedOp::Greedy {
                set: set_id,
                at_least_one,
            } => {
                let set = analyzed.byte_set(set_id);
                if at_least_one {
                    let test = set_test(set, "s[i]");
                    writeln!(
                        code,
                        "if i >= s.len() || !({test}) {{ return Ok(None); }}\ni += 1;"
                    )
                    .ok();
                }
                writeln!(code, "let low = i;").ok();
                emit_scan(&mut code, set, counts);
                code.push_str(&steps(counts, "i - low"));
                let next_budget = if counts { STRAIGHT_STEP_UNITS } else { 0 };
                apart.push((at, next_budget));
                let target = cont_name(name, at, next_budget, counts);
                let step = steps(counts, "1");
                writeln!(
                    code,
                    "loop {{\n{step}trial.enter()?;\nlet found = {target}(s, i, trial);\ntrial.leave();\nif let Some(end) = found? {{ return Ok(Some(end)); }}\nif i == low {{ return Ok(None); }}\ni -= 1;\n}}"
                )
                .ok();
                return code;
            }
            AnalyzedOp::Lazy(set_id) => {
                let set = analyzed.byte_set(set_id);
                let test = set_test(set, "s[i]");
                let next_budget = if counts { STRAIGHT_STEP_UNITS } else { 0 };
                apart.push((at, next_budget));
                let target = cont_name(name, at, next_budget, counts);
                let step = steps(counts, "1");
                writeln!(
                    code,
                    "loop {{\n{step}trial.enter()?;\nlet found = {target}(s, i, trial);\ntrial.leave();\nif let Some(end) = found? {{ return Ok(Some(end)); }}\nif i >= s.len() || !({test}) {{ return Ok(None); }}\ni += 1;\n}}"
                )
                .ok();
                return code;
            }
            AnalyzedOp::OptionalSettled(set_id) => {
                let set = analyzed.byte_set(set_id);
                let test = set_test(set, "s[i]");
                writeln!(code, "if i < s.len() && ({test}) {{ i += 1; }}").ok();
            }
            AnalyzedOp::Optional(set_id) => {
                let set = analyzed.byte_set(set_id);
                let test = set_test(set, "s[i]");
                let taken_budget = if counts { STRAIGHT_STEP_UNITS } else { 0 };
                let skip_budget = if counts { budget } else { 0 };
                apart.push((at, taken_budget));
                apart.push((at, skip_budget));
                let taken = cont_name(name, at, taken_budget, counts);
                let skip = cont_name(name, at, skip_budget, counts);
                let step = steps(counts, "1");
                writeln!(
                    code,
                    "if i < s.len() && ({test}) {{\n{step}trial.enter()?;\nlet found = {taken}(s, i + 1, trial);\ntrial.leave();\nif let Some(end) = found? {{ return Ok(Some(end)); }}\n}}\nreturn {skip}(s, i, trial);"
                )
                .ok();
                return code;
            }
            AnalyzedOp::Open(k) => _ = writeln!(code, "trial.captures[{k}].0 = i;"),
            AnalyzedOp::Close(k) => _ = writeln!(code, "trial.captures[{k}].1 = i;"),
            AnalyzedOp::Position(k) => _ = writeln!(code, "trial.captures[{k}] = (i, POSITION);"),
            AnalyzedOp::Balance(open, close) => {
                if counts {
                    writeln!(
                        code,
                        "let (end, scanned) = balance_bounded(s, i, {open}, {close}, trial.remaining());\ntrial.steps(scanned)?;\nlet Some(end) = end else {{ return Ok(None); }};\ni = end;"
                    )
                    .ok();
                } else {
                    writeln!(
                        code,
                        "let Some(end) = balance(s, i, {open}, {close}) else {{ return Ok(None); }};\ni = end;"
                    )
                    .ok();
                }
            }
            AnalyzedOp::Frontier(set_id) => {
                let set = analyzed.byte_set(set_id);
                let (before, here) = (set_test(set, "before"), set_test(set, "here"));
                writeln!(
                    code,
                    "let before = if i == 0 {{ 0 }} else {{ s[i - 1] }};\nlet here = s.get(i).copied().unwrap_or(0);\nif ({before}) || !({here}) {{ return Ok(None); }}"
                )
                .ok();
            }
            AnalyzedOp::Backref(k) => {
                if counts {
                    writeln!(
                        code,
                        "let (from, to) = trial.captures[{k}];\nlet len = to - from;\nif i + len > s.len() {{ return Ok(None); }}\ntrial.steps(1 + (len >> 4))?;\nif s[i..i + len] != s[from..to] {{ return Ok(None); }}\ni += len;"
                    )
                    .ok();
                } else {
                    writeln!(
                        code,
                        "let (from, to) = trial.captures[{k}];\nlet len = to - from;\nif i + len > s.len() || s[i..i + len] != s[from..to] {{ return Ok(None); }}\ni += len;"
                    )
                    .ok();
                }
            }
            AnalyzedOp::End => code.push_str("if i != s.len() { return Ok(None); }\n"),
        }
    }
    code.push_str("Ok(Some(i))\n");
    code
}

/// Prints a compiled `Pattern<N>` implementation for `analyzed`.
fn print_pattern(analyzed: &AnalyzedPattern, counts: bool, name: &str, text: &[u8]) -> String {
    let n = analyzed.captures().len();
    let start = analyzed.first;
    let next_body = if analyzed.anchored || start.empty {
        "Some(at)".to_owned()
    } else {
        let mut base = if start.bytes == ByteSet::ALL {
            "(!s[at..].is_empty()).then_some(0)".to_owned()
        } else if start.bytes == ByteSet::NONE {
            "None::<usize>".to_owned()
        } else if let Some(byte) = start.bytes.single() {
            format!("find_byte(&s[at..], {byte})")
        } else {
            format!(
                "s[at..].iter().position(|b| {})",
                set_test(start.bytes, "*b")
            )
        };
        if start.at_end {
            base.push_str(".or_else(|| at_end.then_some(s.len() - at))");
        }
        format!("{base}.map(|n| at + n)")
    };
    let lower = name.to_lowercase();
    let mut apart = Vec::new();
    let initial_budget = if counts { STRAIGHT_STEP_UNITS } else { 0 };
    let run = emit_ops(analyzed, counts, 0, initial_budget, &lower, &mut apart);
    let parse_fuel = if counts {
        analyzed.parse_fuel as usize
    } else {
        0
    };
    let mut out = format!(
        "/// {}\nstruct {name};\nimpl Pattern<{n}> for {name} {{\nconst ANCHORED: bool = {};\nconst CAN_RECURSE: bool = {};\nconst PARSE_FUEL: usize = {parse_fuel};\n#[inline(always)]\nfn next(s: &[u8], at: usize, at_end: bool) -> Option<usize> {{\n{next_body}\n}}\n#[inline(always)]\nfn run(s: &[u8], at: usize, trial: &mut Trial<{n}>) -> Result<Option<usize>, PatternError> {{\nlet mut i = at;\n{run}}}\n}}\n",
        text.escape_ascii(),
        analyzed.anchored,
        analyzed.can_recurse,
    );
    let mut done = Vec::new();
    while let Some((at, budget)) = apart.pop() {
        if !done.contains(&(at, budget)) {
            done.push((at, budget));
            let rest = emit_ops(analyzed, counts, at, budget, &lower, &mut apart);
            let fn_name = cont_name(&lower, at, budget, counts);
            writeln!(
                out,
                "fn {fn_name}(s: &[u8], mut i: usize, trial: &mut Trial<{n}>) -> Result<Option<usize>, PatternError> {{\n{rest}}}"
            )
            .ok();
        }
    }
    out
}

/// Lowered pieces of a `for ... in string.gmatch(s, "constant")` loop.
pub(super) struct GmatchLoop {
    pub subject: Val,
    pub next_call: String,
    pub vars: Vec<(Option<String>, Val)>,
    pub trailing: Vec<String>,
}

impl Emit<'_, '_> {
    /// The compiled form of a pattern: its type's name and its shared analysis. `None` if malformed so the runtime
    /// library's lazy matcher reports the error at match time.
    fn pattern(&mut self, text: &Name, anchors: bool) -> Option<(String, AnalyzedPattern)> {
        let key = (text.clone(), anchors);
        let known = self.patterns.iter().position(|(known, _)| *known == key);
        let parsed = AnalyzedPattern::parse(text, anchors)?;
        let i = known.unwrap_or(self.patterns.len());
        let name = format!("M{i}");
        if known.is_none() {
            self.patterns
                .push((key, print_pattern(&parsed, self.options.fuel, &name, text)));
        }
        Some((format!("{name}, {}", parsed.captures().len()), parsed))
    }

    /// `string.find`, `match` and `gsub` with a constant pattern.
    pub(super) fn string_call(
        &mut self,
        name: &str,
        args: &[Val],
        (open, most): (bool, usize),
        id: usize,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let text = args.get(1)?.ty.one_string()?.clone();
        match name {
            "find" | "match" => {
                let (done, body) = self
                    .aside(|p| p.search(name == "find", &text, args, (open, most), site, results));
                if let Some(done) = done {
                    self.check_c_depth(site);
                    self.text.body.push_str(&body);
                    return Some(done);
                }
                None
            }
            "gsub" => self.substitution(&text, args, id, site),
            _ => None,
        }
    }

    fn search(
        &mut self,
        find: bool,
        text: &Name,
        args: &[Val],
        (open, most): (bool, usize),
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let plain = match args.get(3) {
            _ if !find => false,
            Some(plain) if plain.ty.only(NIL | ty::FALSE) => false,
            Some(plain) if plain.ty.only(!(NIL | ty::FALSE)) => true,
            Some(_) => return None,
            None => false,
        };
        if find && (plain || luagee_core::pattern::is_plain(text)) {
            if open || args.len() > 4 {
                return None;
            }
            let s = self.string_arg(&args[0], 0, site);
            let from = match args.get(2) {
                Some(from) if !from.ty.only(NIL) => {
                    let from = self.argument(super::library::POSITION, Some(from), 2, site);
                    let off = self.temp();
                    self.text.vm = true;
                    self.line(&format!("let {off} = vm.offset({s}, {from});"));
                    off
                }
                _ => "0".to_owned(),
            };
            self.text.vm = true;
            if !plain {
                let scan = luagee_core::fuel::string_plain_scan(text.len());
                if scan > 0 {
                    self.burn(scan as u32);
                }
            }
            let fails = self.fails_at(site);
            let found = self.temp();
            self.line(&format!(
                "let {found} = vm.find_plain_bytes({s}, {}, {from}){fails};",
                bytes(text)
            ));
            let kept = 2usize.min(most.max(1));
            let len = text.len();
            let mut codes = vec![
                "Value::int(at as i64 + 1)".to_owned(),
                format!("Value::int(at as i64 + {len})"),
            ];
            codes.truncate(kept);
            let given = self.temp();
            let list = |codes: &[String]| {
                codes
                    .iter()
                    .map(|code| format!("{code}, "))
                    .collect::<String>()
            };
            self.line(&format!(
                "let {given} = match {found} {{\nSome(at) => ({}),\nNone => ({}),\n}};",
                list(&codes),
                "NIL, ".repeat(kept)
            ));
            let vals = (0..kept).map(|i| Val {
                code: format!("{given}.{i}"),
                repr: Repr::Value,
                ty: results.get(i),
            });
            return Some(Values::List(vals.collect()));
        }
        let (form, pattern) = self.pattern(text, true)?;
        let captures = pattern.captures();
        let whole = usize::from(!find && captures.is_empty());
        let count = captures.len() + whole + if find { 2 } else { 0 };
        if (open && count > 1) || args.len() > 4 {
            // How many values there are shows.
            return None;
        }
        let s = self.string_arg(&args[0], 0, site);
        let from = match args.get(2) {
            Some(from) if !from.ty.only(NIL) => {
                let from = self.argument(super::library::POSITION, Some(from), 2, site);
                let off = self.temp();
                self.text.vm = true;
                self.line(&format!("let {off} = vm.offset({s}, {from});"));
                off
            }
            _ => "0".to_owned(),
        };
        self.text.vm = true;
        if find && !plain {
            let scan = luagee_core::fuel::string_plain_scan(text.len());
            if scan > 0 {
                self.burn(scan as u32);
            }
        }
        let fails = self.fails_at(site);
        let found = self.temp();
        self.line(&format!(
            "let {found} = vm.find_in::<{form}>({s}, {from}){fails};"
        ));
        let kept = count.min(most.max(1));
        let mut codes = Vec::new();
        if find {
            codes.extend([
                "Value::int(f.start as i64 + 1)".to_owned(),
                "Value::int(f.end as i64)".to_owned(),
            ]);
        }
        if whole == 1 {
            codes.push(format!("vm.slice({s}, f.start, f.end)?"));
        }
        for (k, position) in captures.iter().enumerate() {
            codes.push(match position {
                true => format!("Value::int(f.captures[{k}].0 as i64 + 1)"),
                false => format!("vm.slice({s}, f.captures[{k}].0, f.captures[{k}].1)?"),
            });
        }
        let mut dropped_copies = Vec::new();
        if self.options.fuel && kept < codes.len() {
            let mut idx = if find { 2 } else { 0 };
            if whole == 1 {
                if idx >= kept {
                    dropped_copies.push("vm.pay_copy(f.end - f.start)?;".to_owned());
                }
                idx += 1;
            }
            for (k, position) in captures.iter().enumerate() {
                if !position && idx >= kept {
                    dropped_copies.push(format!(
                        "vm.pay_copy(f.captures[{k}].1 - f.captures[{k}].0)?;"
                    ));
                }
                idx += 1;
            }
        }
        codes.truncate(kept);
        self.text.throws |=
            codes.iter().any(|code| code.ends_with('?')) || !dropped_copies.is_empty();
        let given = self.temp();
        let list = |codes: &[String]| {
            codes
                .iter()
                .map(|code| format!("{code}, "))
                .collect::<String>()
        };
        let some_arm = if dropped_copies.is_empty() {
            format!("({})", list(&codes))
        } else {
            format!(
                "{{\nlet _res = ({});\n{}\n_res\n}}",
                list(&codes),
                dropped_copies.join("\n")
            )
        };
        self.line(&format!(
            "let {given} = match {found} {{\nSome(f) => {some_arm},\nNone => ({}),\n}};",
            "NIL, ".repeat(kept)
        ));
        let vals = (0..kept).map(|i| Val {
            code: format!("{given}.{i}"),
            repr: Repr::Value,
            ty: results.get(i),
        });
        Some(Values::List(vals.collect()))
    }

    /// The code of a string argument.
    fn string_arg(&mut self, val: &Val, i: usize, site: &str) -> String {
        self.argument(super::library::TEXT, Some(val), i, site)
    }

    fn substitution(&mut self, text: &Name, args: &[Val], id: usize, site: &str) -> Option<Values> {
        if self.twin && self.plan.suspends(self.flow, id) {
            return None;
        }
        let by = args.get(2)?;
        if args.len() > 4
            || by.ty.is_bottom()
            || !(by.ty.only(STR | NUM) || by.ty.only(TABLE) || by.ty.only(FUNC))
        {
            return None;
        }
        let (form, pattern) = self.pattern(text, true)?;
        let s = self.string_arg(&args[0], 0, site);
        let kind = by.ty.clone();
        let by = match kind.only(STR | NUM) {
            true => self.string_arg(by, 2, site),
            false => self.value(by),
        };
        let most = match args.get(3) {
            Some(most) if !most.ty.only(NIL) => {
                let most = most.clone();
                self.argument(super::library::COUNT, Some(&most), 3, site)
            }
            _ => "i64::MAX".to_owned(),
        };
        self.text.vm = true;
        self.clear_tail(None);
        if self.is_collecting(id) {
            for (code, ty) in [(&s, Ty::STR), (&by, kind.clone())] {
                self.protect(&Val {
                    code: code.clone(),
                    repr: Repr::Value,
                    ty,
                });
            }
        }
        let one = match kind.one_string() {
            Some(by) => self.constant_replacement(by, &s, pattern.captures().len())?,
            None if kind.only(STR | NUM) => format!("vm.expand(out, {s}, {by}, f)"),
            None => {
                self.text.depth = true;
                self.line("vm.set_depth(d);");
                self.string_function(&kind, &s, &pattern, id)
                    .unwrap_or_else(|| format!("vm.ask(out, {s}, {by}, f)"))
            }
        };
        let fails = self.fails_at(site);
        let given = self.temp();
        self.line(&format!(
            "let {given} = vm.replace_in::<{form}>({s}, {most}, |vm, out, f| {one}){fails};"
        ));
        Some(Values::List(vec![
            Val {
                code: format!("{given}.0"),
                repr: Repr::Value,
                ty: Ty::STR,
            },
            Val {
                code: format!("{given}.1"),
                repr: Repr::Int,
                ty: Ty::int(0.0, 4_294_967_295.0),
            },
        ]))
    }

    /// Appends a constant replacement: its text, and the captures it names. None when it names one there is not.
    fn constant_replacement(&self, by: &[u8], s: &str, captures: usize) -> Option<String> {
        let mut code = String::from("{\n");
        let price = luagee_core::fuel::string_gsub_replacement(by.len());
        if self.options.fuel && price > 0 {
            writeln!(code, "vm.burn({price})?;").ok();
        }
        let mut text = Vec::new();
        let flush = |code: &mut String, text: &mut Vec<u8>| {
            if !text.is_empty() {
                writeln!(code, "vm.add(out, {})?;", bytes(text)).ok();
                text.clear();
            }
        };
        for piece in luagee_core::string::ReplacementIter::new(by) {
            match piece {
                luagee_core::string::ReplacementPiece::Literal(lit) => text.extend_from_slice(lit),
                luagee_core::string::ReplacementPiece::Byte(byte) => text.push(byte),
                luagee_core::string::ReplacementPiece::Capture(k) => {
                    flush(&mut code, &mut text);
                    let k = usize::from(k);
                    let span = match k {
                        0 => "(f.start, f.end)".to_owned(),
                        1 if captures == 0 => "(f.start, f.end)".to_owned(),
                        _ if k <= captures => format!("f.captures[{}]", k - 1),
                        _ => return None,
                    };
                    writeln!(code, "vm.append_capture(out, {s}, {span})?;").ok();
                }
            }
        }
        flush(&mut code, &mut text);
        code.push_str("Ok(())\n}");
        Some(code)
    }

    /// Appends what one of the library's own string functions gives.
    fn string_function(
        &self,
        by: &Ty,
        s: &str,
        pattern: &AnalyzedPattern,
        id: usize,
    ) -> Option<String> {
        if self.records(id) {
            return None;
        }
        let (library, name) = lib::describe(Value::func(by.single()?.checked_sub(BUILTIN)?))?;
        let map = match (library, name) {
            ("string", "upper") => "u8::to_ascii_uppercase",
            ("string", "lower") => "u8::to_ascii_lowercase",
            _ => return None,
        };
        let span = match pattern.captures().first() {
            None => "(f.start, f.end)",
            Some(false) => "f.captures[0]",
            Some(true) => return None,
        };
        if !self.options.fuel {
            return Some(format!("vm.append_mapped(out, {s}, {span}, {map})"));
        }
        let mut code = String::from("{\n");
        if pattern.captures().is_empty() {
            writeln!(code, "vm.pay_copy(f.end - f.start)?;").ok();
        } else {
            for (k, &is_pos) in pattern.captures().iter().enumerate() {
                if !is_pos {
                    writeln!(code, "vm.pay_copy(f.captures[{k}].1 - f.captures[{k}].0)?;").ok();
                }
            }
        }
        writeln!(code, "vm.append_mapped(out, {s}, {span}, {map})\n}}").ok();
        Some(code)
    }

    /// `for ... in string.gmatch(s, "constant")`: the string, the loop head, each loop variable's
    /// optional fuel-only copy statement and value, and any trailing uncaptured spans' copy statements.
    pub(super) fn gmatch_loop(&mut self, values: &[Expr], vars: &[VarId]) -> Option<GmatchLoop> {
        let [call] = values else {
            return None;
        };
        let (s, pattern) = self.gmatch_of(call)?;
        let (form, pattern) = self.pattern(&pattern, false)?;
        if let Kind::Call(callee, _) = &call.kind {
            self.effect(callee);
        }
        let site = match &call.kind {
            Kind::Call(f, _) => self.site_of(call.line, &[f]),
            Kind::Method(_, name, _) => self.site(call.line, &[super::expr::method_name(name)]),
            _ => self.site(call.line, &[]),
        };
        let s = self.expr(s);
        let code = self.string_arg(&s, 0, &site);
        self.text.vm = true;
        if self.options.fuel && matches!(call.kind, Kind::Method(..)) {
            self.burn(1);
        }
        let fails = self.fails_at(&site);
        let at = self.temp();
        self.line(&format!("let mut {at} = 0;"));
        let next_call = format!("vm.next_in::<{form}>({code}, &mut {at}){fails}");
        let mut vals = Vec::with_capacity(vars.len());
        let captures = pattern.captures();
        for (i, &var) in vars.iter().enumerate() {
            let placeless = self.is_placeless(var);
            let (pre, val_code, ty) = match captures.get(i) {
                None if i == 0 && captures.is_empty() => {
                    if placeless {
                        let pre = self
                            .options
                            .fuel
                            .then(|| "vm.pay_copy(f.end - f.start)?;".to_owned());
                        (pre, "NIL".to_owned(), Ty::STR)
                    } else {
                        (None, format!("vm.slice({code}, f.start, f.end)?"), Ty::STR)
                    }
                }
                None => (None, "NIL".to_owned(), Ty::NIL),
                Some(true) => (
                    None,
                    format!("Value::int(f.captures[{i}].0 as i64 + 1)"),
                    Ty::int(1.0, 4_294_967_295.0),
                ),
                Some(false) => {
                    if placeless {
                        let pre = self.options.fuel.then(|| {
                            format!("vm.pay_copy(f.captures[{i}].1 - f.captures[{i}].0)?;")
                        });
                        (pre, "NIL".to_owned(), Ty::STR)
                    } else {
                        (
                            None,
                            format!("vm.slice({code}, f.captures[{i}].0, f.captures[{i}].1)?"),
                            Ty::STR,
                        )
                    }
                }
            };
            vals.push((
                pre,
                Val {
                    code: val_code,
                    repr: Repr::Value,
                    ty,
                },
            ));
        }
        let mut trailing = Vec::new();
        if self.options.fuel {
            for (i, &position) in captures.iter().enumerate().skip(vars.len()) {
                if !position {
                    trailing.push(format!(
                        "vm.pay_copy(f.captures[{i}].1 - f.captures[{i}].0)?;"
                    ));
                }
            }
        }
        self.text.throws |= vals
            .iter()
            .any(|(pre, val)| pre.is_some() || val.code.ends_with('?'))
            || !trailing.is_empty();
        let subject = Val {
            code,
            repr: Repr::Value,
            ty: Ty::STR,
        };
        Some(GmatchLoop {
            subject,
            next_call,
            vars: vals,
            trailing,
        })
    }

    /// The string and constant pattern of a call of `string.gmatch`.
    fn gmatch_of<'e>(&self, call: &'e Expr) -> Option<(&'e Expr, Name)> {
        let gmatch = BUILTIN + lib::function("string", "gmatch")?.at() as u32;
        let (callee, s, pattern) = match &call.kind {
            Kind::Call(f, args) if args.len() == 2 => {
                (self.flow.types[f.id].clone(), &args[0], &args[1])
            }
            Kind::Method(o, _, args)
                if args.len() == 1 && self.ty(o).only(STR) && !self.index_calls(&Ty::STR) =>
            {
                (self.flow.callees.get(&call.id)?.clone(), &**o, &args[0])
            }
            _ => return None,
        };
        let known = callee.only(FUNC)
            && callee.single() == Some(gmatch)
            && self.is_free(pattern)
            && self.ty(s).only(STR | NUM);
        let pattern = self.ty(pattern).one_string()?.clone();
        known.then_some((s, pattern))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(pattern: &[u8]) -> String {
        AnalyzedPattern::parse(pattern, true)
            .map(|parsed| print_pattern(&parsed, false, "M0", pattern))
            .unwrap_or_default()
    }

    #[test]
    fn a_repetition_the_next_item_ends_is_tried_once() {
        assert!(!code(b"k(%d+)=(%d+)").contains("m0_"));
        assert!(!code(b"\"([^\"]*)\"").contains("m0_"));
    }

    #[test]
    fn a_repetition_that_may_take_what_follows_gives_it_back() {
        assert!(code(b"^%s*(.*%S)").contains("i -= 1;"));
        assert!(code(b"a.-b").contains("m0_"));
    }

    #[test]
    fn a_malformed_pattern_is_left_to_the_library() {
        for pattern in [&b"("[..], b")", b"%", b"[a", b"%f", b"%1", b"(%1)", b"%bx"] {
            assert!(
                AnalyzedPattern::parse(pattern, true).is_none(),
                "{}",
                pattern.escape_ascii()
            );
        }
    }

    #[test]
    fn a_set_keeps_its_first_bracket_and_reads_ranges() {
        let parsed = AnalyzedPattern::parse(b"[]a-c-]x", true).expect("valid set");
        assert_eq!(
            parsed.ops(),
            &[
                AnalyzedOp::Byte(0),
                AnalyzedOp::Literal { start: 0, len: 1 },
            ]
        );
        assert_eq!(parsed.byte_set(0), ByteSet::of(|b| b"]abc-".contains(&b)));
        assert_eq!(parsed.literals(), b"x");
    }
}
