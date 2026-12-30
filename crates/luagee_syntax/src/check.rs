//! Single-pass static validation of a parsed Lua chunk, sharing the exact lowering, scope, limit, register,
//! constant, and inline-cache rules of `luagee`'s bytecode compiler through `crate::lower::Lower`.
//!
//! One intentional exception exists for bytecode jump-offset limits (`"control structure too long"`): the
//! bytecode compiler rejects single branches or loops whose 24-bit `OP_JUMP` offset (or 32-bit `OP_FORPREP` /
//! loop-back offset) overflows—reachable only when both `Limits::module_size` and `Limits::memory` are raised
//! above their defaults (from roughly 5.6 MiB of source)—whereas this zero-bytecode validator does not emit
//! instructions or track bytecode offsets.

use std::collections::BTreeMap;

use luagee_core::work::{NoWork, Work, WorkSink};
use luagee_core::{Fuel, Limit, Limits};

use crate::ast::Name;
use crate::lexer::SyntaxError;
use crate::lower::{Backend, ConstValue, Inst, Lower, LowerResult, MAX_RK_CONSTANT, Operand, Var};
pub use crate::lower::{MAX_LOCALS, MAX_REGISTERS};
use crate::parser::{LimitEvent, ParseError, ParsedChunk, StackGuard, parse_recording};

/// Inline-cache site capacity matching `luagee::compiler` (`u16` site indices: `0..65_536`).
const MAX_SITES: u32 = u16::MAX as u32 + 1;

/// Result of parsing and statically validating a chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    /// Source starts with `0x1b` (bytecode, disallowed in sandbox).
    Bytecode,
    /// Syntax or semantic validation error with line and LuaJIT-compatible wording.
    Syntax(SyntaxError),
    /// Hard resource limit hit during parsing (memory or fuel).
    Limit(Limit),
    /// Native stack floor reached during recursive parsing or validation.
    StackOverflow,
}

impl From<ParseError> for CheckError {
    fn from(error: ParseError) -> Self {
        match error {
            ParseError::Syntax(syntax) => CheckError::Syntax(syntax),
            ParseError::Limit(limit) => CheckError::Limit(limit),
            ParseError::StackOverflow => CheckError::StackOverflow,
        }
    }
}

impl From<SyntaxError> for CheckError {
    fn from(syntax: SyntaxError) -> Self {
        CheckError::Syntax(syntax)
    }
}

impl CheckError {
    /// Formats a syntax or bytecode error with the chunk's short name, matching `luagee`'s exact message strings.
    /// Returns `None` for `CheckError::Limit` or `CheckError::StackOverflow`.
    #[must_use]
    pub fn format_for_chunk(&self, chunk: &str) -> Option<(u32, String)> {
        match self {
            CheckError::Bytecode => Some((
                0,
                format!("{chunk}: cannot load bytecode: only source text is accepted"),
            )),
            CheckError::Syntax(error) => Some((
                error.line,
                format!("{chunk}:{}: {}", error.line, error.message),
            )),
            CheckError::Limit(_) | CheckError::StackOverflow => None,
        }
    }
}

/// Parses and validates `source` in a single pass under `limits` and `fuel`, returning the AST, capture metadata,
/// and ordered compile-time limit frontier on success. Token, upvalue-capture, and `goto`-propagation work are
/// charged directly against `fuel`.
pub fn parse_and_check(
    source: &[u8],
    limits: &Limits,
    fuel: &mut Fuel,
) -> Result<ParsedChunk, CheckError> {
    check_recording(source, limits, fuel, None, true)
}

/// Parses and validates `source` with optional native stack-floor protection at every recursive
/// parser and semantic checker entry, without recording compile-time limit frontiers.
pub fn parse_and_check_with_stack_guard(
    source: &[u8],
    limits: &Limits,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
) -> Result<ParsedChunk, CheckError> {
    check_recording(source, limits, fuel, stack_guard, false)
}

fn check_recording(
    source: &[u8],
    limits: &Limits,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
    records: bool,
) -> Result<ParsedChunk, CheckError> {
    if source.first() == Some(&0x1b) {
        return Err(CheckError::Bytecode);
    }
    let mut chunk = parse_recording(
        source,
        limits.syntax_depth,
        limits.string_length,
        limits.memory,
        fuel,
        NoWork,
        stack_guard,
        records,
    )?;
    let events = validate_inner(
        &chunk,
        limits.syntax_depth,
        limits.function_upvalues,
        fuel,
        stack_guard,
        chunk.max_depth,
        records,
    )?;
    if records {
        chunk.limit_events.extend(events);
    }
    Ok(chunk)
}

/// Validates all compile-time semantic rules and limits on an already-parsed chunk, charging upvalue-capture and
/// `goto`-propagation fuel against `fuel`.
pub fn validate(
    chunk: &ParsedChunk,
    max_depth: u32,
    max_upvalues: u8,
    fuel: &mut Fuel,
) -> Result<(), CheckError> {
    validate_with_stack_guard(chunk, max_depth, max_upvalues, fuel, None)
}

/// Validates a parsed chunk with optional native stack-floor protection.
pub fn validate_with_stack_guard(
    chunk: &ParsedChunk,
    max_depth: u32,
    max_upvalues: u8,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
) -> Result<(), CheckError> {
    validate_inner(chunk, max_depth, max_upvalues, fuel, stack_guard, 0, false).map(|_| ())
}

fn validate_inner(
    chunk: &ParsedChunk,
    max_depth: u32,
    max_upvalues: u8,
    fuel: &mut Fuel,
    stack_guard: StackGuard,
    initial_syntax_depth: u32,
    records: bool,
) -> Result<Vec<LimitEvent>, CheckError> {
    let saved_fuel = *fuel;
    for exact_consts in [false, true] {
        if exact_consts {
            *fuel = saved_fuel;
        }
        let backend = CheckBackend {
            fuel,
            stack_guard,
            records,
            max_syntax_depth_seen: initial_syntax_depth,
            max_upvalues_seen: 0,
            limit_events: Vec::new(),
            fns: Vec::new(),
            exact_consts,
            const_overflowed: false,
        };
        let mut lower = Lower::new(backend, &chunk.captured, max_depth, max_upvalues);
        let outcome = lower.lower_chunk(&chunk.block, chunk.end_line);
        let backend = lower.into_backend();
        if backend.const_overflowed {
            continue;
        }
        return outcome.map(|()| backend.limit_events).map_err(Into::into);
    }
    unreachable!("exact constant pass never overflows")
}

// --- zero-bytecode checking backend --------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct CheckConst {
    index: u32,
    is_string: bool,
}

#[derive(Default)]
struct ConstPool {
    numbers: BTreeMap<u64, u32>,
    strings: BTreeMap<Box<[u8]>, u32>,
    nil: Option<u32>,
    booleans: [Option<u32>; 2],
    count: u32,
}

impl ConstPool {
    fn intern(&mut self, value: ConstValue<'_>) -> LowerResult<CheckConst> {
        let is_string = matches!(value, ConstValue::String(_));
        let canonical = |n: f64| {
            if n.is_nan() {
                0x7ff8_0000_0000_0000
            } else {
                n.to_bits()
            }
        };
        let existing = match value {
            ConstValue::Nil => self.nil,
            ConstValue::Bool(b) => self.booleans[usize::from(b)],
            ConstValue::Number(n) => self.numbers.get(&canonical(n)).copied(),
            ConstValue::String(s) => self.strings.get(s).copied(),
        };
        if let Some(index) = existing {
            return Ok(CheckConst { index, is_string });
        }
        let index = self.count;
        self.count = self
            .count
            .checked_add(1)
            .ok_or(ParseError::Limit(Limit::Memory))?;
        match value {
            ConstValue::Nil => self.nil = Some(index),
            ConstValue::Bool(b) => self.booleans[usize::from(b)] = Some(index),
            ConstValue::Number(n) => {
                self.numbers.insert(canonical(n), index);
            }
            ConstValue::String(s) => {
                self.strings.insert(s.into(), index);
            }
        }
        Ok(CheckConst { index, is_string })
    }
}

struct CheckFn {
    const_refs: u32,
    sites: u32,
    pool: Option<ConstPool>,
}

struct CheckBackend<'f> {
    fuel: &'f mut Fuel,
    stack_guard: StackGuard,
    records: bool,
    max_syntax_depth_seen: u32,
    max_upvalues_seen: u8,
    limit_events: Vec<LimitEvent>,
    fns: Vec<CheckFn>,
    exact_consts: bool,
    const_overflowed: bool,
}

impl CheckBackend<'_> {
    #[inline(always)]
    fn try_alloc_site(&mut self, k: CheckConst) -> bool {
        let f = self.fns.last_mut().expect("active function");
        if !k.is_string || k.index > u32::from(u16::MAX) || f.sites >= MAX_SITES {
            return false;
        }
        f.sites += 1;
        true
    }
}

impl WorkSink for CheckBackend<'_> {
    #[inline(always)]
    fn visit(&mut self, _: Work, _: usize) {}
}

impl Backend for CheckBackend<'_> {
    type CompiledFn = ();
    type Const = CheckConst;
    type RkConst = CheckConst;
    type LocalMeta = ();
    type Jump = ();
    type Label = ();
    type Template = ();

    #[inline(always)]
    fn spend_fuel(&mut self, amount: u64) -> LowerResult<()> {
        self.fuel.spend(amount).map_err(ParseError::Limit)
    }

    fn on_enter(&mut self, depth: u32, line: u32) -> LowerResult<()> {
        if let Some((floor, below)) = self.stack_guard {
            if below(floor) {
                return Err(ParseError::StackOverflow);
            }
        }
        let effective = depth.div_ceil(2);
        if effective > self.max_syntax_depth_seen {
            self.max_syntax_depth_seen = effective;
            if self.records {
                match self.limit_events.last_mut() {
                    Some(LimitEvent::SyntaxDepth {
                        depth: prev,
                        line: prev_line,
                    }) if *prev_line == line => *prev = effective,
                    _ => self.limit_events.push(LimitEvent::SyntaxDepth {
                        depth: effective,
                        line,
                    }),
                }
            }
        }
        Ok(())
    }

    fn on_upvalue_count(&mut self, count: u8, line: u32, defined: u32) {
        if count > self.max_upvalues_seen {
            self.max_upvalues_seen = count;
            if self.records {
                match self.limit_events.last_mut() {
                    Some(LimitEvent::Upvalues {
                        count: prev,
                        line: prev_line,
                        defined: prev_defined,
                    }) if *prev_line == line && *prev_defined == defined => *prev = count,
                    _ => self.limit_events.push(LimitEvent::Upvalues {
                        count,
                        line,
                        defined,
                    }),
                }
            }
        }
    }

    #[inline(always)]
    fn begin_function(&mut self, _: u32) {
        self.fns.push(CheckFn {
            const_refs: 0,
            sites: 0,
            pool: self.exact_consts.then(ConstPool::default),
        });
    }

    #[inline(always)]
    fn finish_function(
        &mut self,
        _: BTreeMap<Name, (u8, bool)>,
        _: u32,
        _: u8,
        _: bool,
        _: (u32, u32),
    ) -> LowerResult<()> {
        self.fns.pop();
        Ok(())
    }

    #[inline(always)]
    fn constant(&mut self, value: ConstValue<'_>) -> LowerResult<CheckConst> {
        let f = self.fns.last_mut().expect("active function");
        if let Some(pool) = &mut f.pool {
            return pool.intern(value);
        }
        // Fast path counts constant references (overestimating distinct constants), so the exact retry can
        // trigger well below 65,280 distinct constants.
        let index = f.const_refs;
        if index > MAX_RK_CONSTANT {
            self.const_overflowed = true;
            return Err(ParseError::Limit(Limit::Memory));
        }
        f.const_refs = index + 1;
        Ok(CheckConst {
            index,
            is_string: matches!(value, ConstValue::String(_)),
        })
    }

    #[inline(always)]
    fn const_to_rk(&mut self, k: CheckConst) -> Option<CheckConst> {
        (k.index <= MAX_RK_CONSTANT).then_some(k)
    }

    #[inline(always)]
    fn emit(&mut self, inst: Inst<CheckConst, CheckConst>) {
        match inst {
            Inst::LoadVar(_, Var::Global(k))
            | Inst::StoreVar(Var::Global(k), _)
            | Inst::GetTable(_, _, Operand::Const(k))
            | Inst::SetTable(_, Operand::Const(k), Operand::Reg(_)) => {
                self.try_alloc_site(k);
            }
            _ => {}
        }
    }

    #[inline(always)]
    fn emit_get_upval_field(&mut self, _: u8, _: u8, field: &[u8]) -> LowerResult<bool> {
        let k = self.constant(ConstValue::String(field))?;
        Ok(self.try_alloc_site(k))
    }

    #[inline(always)]
    fn emit_self_field(&mut self, _: u8, _: u8, k: CheckConst) -> bool {
        self.try_alloc_site(k)
    }

    #[inline(always)]
    fn register_table_template(&mut self, keys: &[&[u8]]) -> LowerResult<()> {
        for &key in keys {
            let _ = self.constant(ConstValue::String(key))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlimited_fuel() -> Fuel {
        Fuel {
            left: u64::MAX,
            limit: Limit::FuelPerCall,
        }
    }

    fn check_err(source: &str, limits: &Limits) -> (u32, String) {
        let mut fuel = unlimited_fuel();
        let err =
            parse_and_check(source.as_bytes(), limits, &mut fuel).expect_err("expected error");
        err.format_for_chunk("test").expect("syntax error")
    }

    #[test]
    fn validates_break_vararg_and_goto_rules() {
        let limits = Limits::DEFAULT;
        assert_eq!(
            check_err("break", &limits),
            (1, "test:1: no loop to break near 'break'".to_owned())
        );
        assert_eq!(
            check_err("local function f() return ... end", &limits),
            (
                1,
                "test:1: cannot use '...' outside a vararg function near '...'".to_owned()
            )
        );
        assert_eq!(
            check_err("::a:: ::a::", &limits),
            (1, "test:1: duplicate label 'a'".to_owned())
        );
        assert_eq!(
            check_err("goto missing", &limits),
            (1, "test:1: undefined label 'missing'".to_owned())
        );
        assert_eq!(
            check_err("do goto a; local x = 1; ::a:: return x end", &limits),
            (
                1,
                "test:1: <goto a> jumps into the scope of local 'x'".to_owned()
            )
        );
        // Trailing label at block end is outside locals (not in repeat-until).
        assert!(
            parse_and_check(
                b"do goto a; local x = 1; ::a:: end",
                &limits,
                &mut unlimited_fuel()
            )
            .is_ok()
        );
        assert_eq!(
            check_err("repeat goto a; local x = 1; ::a:: until x", &limits),
            (
                1,
                "test:1: <goto a> jumps into the scope of local 'x'".to_owned()
            )
        );
        // Bytecode rejection formats without `:0:`.
        assert_eq!(
            check_err("\x1bLuaQ", &limits),
            (
                0,
                "test: cannot load bytecode: only source text is accepted".to_owned()
            )
        );
    }

    #[test]
    fn validates_locals_upvalues_and_register_limits() {
        let limits = Limits::DEFAULT;
        let many_locals: Vec<String> = (1..=201).map(|i| format!("a{i}")).collect();
        let src = format!("local {} = 1", many_locals.join(", "));
        assert_eq!(
            check_err(&src, &limits),
            (
                1,
                "test:1: main function has more than 200 local variables".to_owned()
            )
        );

        let names: Vec<String> = (1..=61).map(|i| format!("u{i}")).collect();
        let uses: Vec<String> = (1..=61).map(|i| format!("u{i} = 2")).collect();
        let up_src = format!(
            "local {}\nlocal function f()\n{}\nend",
            names.join(", "),
            uses.join("\n")
        );
        assert_eq!(
            check_err(&up_src, &limits),
            (
                63,
                "test:63: function at line 2 has more than 60 upvalues".to_owned()
            )
        );

        // 255-target multi-assignment must fail with "function or expression too complex".
        let targets = format!("{}a = f()", "a,".repeat(254));
        assert_eq!(
            check_err(&targets, &limits),
            (1, "test:1: function or expression too complex".to_owned())
        );
    }

    #[test]
    fn reassigned_upvalue_field_access_uses_extra_register() {
        let limits = Limits::DEFAULT;
        let locals: Vec<String> = (1..=180).map(|i| format!("l{i}")).collect();
        let concats = "'a'..".repeat(68);
        let immutable = format!(
            "local t = {{ x = 'z' }}\n-- immutable\nlocal function f() local {}\nreturn {concats}t.x end\nreturn #f()",
            locals.join(",")
        );
        let reassigned = format!(
            "local t = {{ x = 'z' }}\nt = {{ x = 'z' }}\nlocal function f() local {}\nreturn {concats}t.x end\nreturn #f()",
            locals.join(",")
        );
        assert!(parse_and_check(immutable.as_bytes(), &limits, &mut unlimited_fuel()).is_ok());
        assert_eq!(
            check_err(&reassigned, &limits),
            (4, "test:4: function or expression too complex".to_owned())
        );
    }

    #[test]
    fn goto_propagation_and_capture_work_charge_caller_fuel() {
        let limits = Limits::DEFAULT;
        // 60 nested blocks with 200 gotos => 60 * 200 = 12,000 goto-propagation fuel plus tokens.
        let src = format!(
            "{}{}{} ::a::",
            "do ".repeat(60),
            "goto a ".repeat(200),
            "end ".repeat(60)
        );
        let mut ample = unlimited_fuel();
        parse_and_check(src.as_bytes(), &limits, &mut ample).expect("ample fuel succeeds");
        let spent = u64::MAX - ample.left;
        assert!(
            spent >= 12_000,
            "expected >= 12,000 fuel for 60*200 goto propagation, got {spent}"
        );
        let mut tight = Fuel {
            left: spent - 1,
            limit: Limit::FuelPerCall,
        };
        assert_eq!(
            parse_and_check(src.as_bytes(), &limits, &mut tight).err(),
            Some(CheckError::Limit(Limit::FuelPerCall))
        );

        // 20 locals captured through 40 nested functions => 20 * 40 * 4 = 3,200 capture fuel.
        let names: Vec<String> = (1..=20).map(|i| format!("u{i}")).collect();
        let uses: Vec<String> = (1..=20).map(|i| format!("_ = u{i}")).collect();
        let cap_src = format!(
            "local {}\n{}{}\n{}",
            names.join(","),
            "local function f() ".repeat(40),
            uses.join(" "),
            "end ".repeat(40)
        );
        let mut ample = unlimited_fuel();
        parse_and_check(cap_src.as_bytes(), &limits, &mut ample).expect("ample capture fuel");
        let cap_spent = u64::MAX - ample.left;
        assert!(
            cap_spent >= 3_200,
            "expected >= 3,200 capture fuel, got {cap_spent}"
        );
        let mut tight = Fuel {
            left: cap_spent - 1,
            limit: Limit::FuelPerCall,
        };
        assert_eq!(
            parse_and_check(cap_src.as_bytes(), &limits, &mut tight).err(),
            Some(CheckError::Limit(Limit::FuelPerCall))
        );
    }

    #[test]
    fn runtime_parses_record_no_limit_events_while_aot_parse_and_check_records_frontier() {
        let mut big = Vec::with_capacity((1 << 20) + 16);
        big.extend_from_slice(b"return [[\n");
        big.resize(big.len() + (1 << 20), b'\n');
        big.extend_from_slice(b"]]");

        let limits = Limits::DEFAULT
            .with_memory(2 << 20)
            .with_string_length(2 << 20);

        let mut fuel = unlimited_fuel();
        let parsed = crate::parse(
            &big,
            limits.syntax_depth,
            limits.string_length,
            limits.memory,
            &mut fuel,
        )
        .expect("parse succeeds");
        assert!(parsed.limit_events.is_empty());
        assert_eq!(parsed.limit_events.capacity(), 0);
        assert_eq!(parsed.max_string, 1 << 20);

        let mut fuel = unlimited_fuel();
        let parsed_work = crate::parse_with_work(
            &big,
            limits.syntax_depth,
            limits.string_length,
            limits.memory,
            &mut fuel,
            NoWork,
        )
        .expect("parse_with_work succeeds");
        assert!(parsed_work.limit_events.is_empty());
        assert_eq!(parsed_work.limit_events.capacity(), 0);
        assert_eq!(parsed_work.max_string, 1 << 20);

        let mut fuel = unlimited_fuel();
        let checked_rt = parse_and_check_with_stack_guard(&big, &limits, &mut fuel, None)
            .expect("parse_and_check_with_stack_guard succeeds");
        assert!(checked_rt.limit_events.is_empty());
        assert_eq!(checked_rt.limit_events.capacity(), 0);
        assert_eq!(checked_rt.max_string, 1 << 20);

        // Compile-time `parse_and_check` still records exact multiline string, depth, and upvalue frontiers.
        let sample = b"local a, b = 1, 2\nlocal s = [[\nhello\nworld\n]]\nlocal function f() return (a + b) end\nreturn s, f";
        let mut fuel = unlimited_fuel();
        let compiled =
            parse_and_check(sample, &Limits::DEFAULT, &mut fuel).expect("parse_and_check succeeds");
        assert!(
            compiled
                .limit_events
                .iter()
                .any(|e| matches!(e, LimitEvent::StringLen { len: 12, line: 5 })),
            "expected multiline string frontier event, got {:?}",
            compiled.limit_events
        );
        assert!(
            compiled
                .limit_events
                .iter()
                .any(|e| matches!(e, LimitEvent::SyntaxDepth { .. })),
            "expected syntax depth frontier event, got {:?}",
            compiled.limit_events
        );
        assert!(
            compiled
                .limit_events
                .iter()
                .any(|e| matches!(e, LimitEvent::Upvalues { count: 2, .. })),
            "expected upvalue frontier event, got {:?}",
            compiled.limit_events
        );
    }
}
