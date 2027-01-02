//! Prints the program as one Rust module.
//!
//! Every step of an expression that touches the [`Vm`](crate::rt::Vm) is a `let` of its own, in Lua's order; pure
//! arithmetic nests. What a function needs (the state, the depth, whether it can fail) is known only once all bodies
//! are printed, so calls and signatures are printed as marks and filled in at the end: a function that cannot fail
//! returns its value itself, and one that touches no state takes none, which lets LLVM treat it as arithmetic.

mod access;
mod calls;
mod early;
mod effects;
mod exits;
mod expr;
mod library;
mod loops;
mod parts;
mod pattern;
mod unit;

use std::collections::BTreeSet;
use std::fmt::Write;
use std::ops::Range;

use super::facts::{self, Looks};
use super::flow::{ClassId, Flow, LocId};
use super::hir::{Block, Expr, FuncId, Kind, Name, Part, Stat, VarId};
use super::map::{HashMap, HashSet};
use super::plan::{Plan, Repr, Ret, Store};
use super::ty::{self, FALSE, HEAP, NIL, NUM, Num, STR, Ty};
use crate::rt::dynamic::own::{self, Code};
use crate::rt::{SHORT_MAX, Value, lib};
use exits::{ExitTables, Exits, Step};

/// Weighted frame size covered by a single tail-call stack unit (small and typical dispatchers cost 1 unit).
const TAIL_BASE_WEIGHT: u32 = 20;
/// Weighted frame size per additional native stack unit (`1/CALL` of a full call frame).
const FRAME_UNIT_WEIGHT: u32 = 32;

/// What the code of a function that may be suspended takes besides its variables, about.
const SUSPENDED: u32 = 64;

/// Whether code is a value written out that is never collected. A table or function made once has a fixed index too, but
/// goes when nothing holds it.
fn is_constant(code: &str) -> bool {
    let object = ["Value(0xfffc", "Value(0xfffd", "Value(0xfffe"]
        .iter()
        .any(|tag| code.starts_with(tag));
    !object && code.starts_with("Value(0x") || ["NIL", "FALSE", "TRUE"].contains(&code)
}

/// Parses a standalone `vm.burn(N)?;` line (without its trailing newline) and returns `N`.
fn parse_burn(line: &str) -> Option<u32> {
    line.strip_prefix("vm.burn(")?
        .strip_suffix(")?;")?
        .parse()
        .ok()
}

/// Options of the generated code.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Count fuel at every call and every round of a loop.
    pub fuel: bool,
    /// Keep the calls under way for the errors a host sees, also when the program itself never asks for them.
    pub trace: bool,
    /// Calls the program never gets to, by file and line: what one would load need not be known, and to get there is an
    /// error at run time.
    pub unreached: Vec<(String, u32)>,
    /// The limits of the program as a process, where whoever starts it does not say otherwise: its memory, its longest
    /// string, the math mode, and how much code it may load.
    pub limits: luagee_core::Limits,
    /// Refuse a program that loads code nobody knows when it is compiled, rather than have it bring what runs that.
    pub closed: bool,
    /// Compile a program as one of those though it is none.
    pub open: bool,
    /// The globals and fields that code nobody knows is likely to change, by their paths (`OnTick`, `Config.debug`):
    /// compiled code takes nothing about them for granted, so a change makes nothing slower.
    pub varies: Vec<String>,
    /// For tests: compiled code can be left after everything the runtime does for it, and is where LUAGEE_AOT_LEAVE says.
    #[doc(hidden)]
    pub exits_everywhere: bool,
    /// How many bytes of Rust a function may have before it is split; as many as rustc takes well if not given.
    pub longest: Option<usize>,
    /// Begins the names of the files a large program's functions go to, besides the one that names them; all is in that
    /// one if not given. rustc compiles a module as one unit however large it is, and some of what it does for each
    /// statement takes as long as the file is large: so large programs want both modules and files.
    pub files: Option<String>,
    /// The functions worth compiling in an open program: all that begin at these lines of these sources.
    /// The evaluator, which an open program has anyway, runs the others. All are compiled if none are given.
    pub hot: Option<BTreeSet<(String, u32)>>,
}

/// A program in Rust: its module, and the files of the modules in it, by their names. Those lie in the same folder.
#[derive(Default)]
pub struct Printed {
    pub text: String,
    pub files: Vec<(String, String)>,
}

/// A value the generated code holds: pure code for it, good until the statement ends.
#[derive(Clone, Debug)]
struct Val {
    code: String,
    repr: Repr,
    ty: Ty,
}

impl Val {
    /// Whether it is an integer an `i64` holds, whatever form it is in now.
    fn is_int(&self) -> bool {
        Repr::of(&self.ty) == Repr::Int
    }
}

/// The values of a list.
enum Values {
    List(Vec<Val>),
    /// `n` values at `stack[base..]`.
    Stack {
        base: String,
        n: String,
    },
    /// The same, but the function's own varargs: nothing may be written there.
    Varargs {
        base: String,
        n: String,
    },
}

/// A function's printed body and what running it takes.
#[derive(Default)]
struct Text {
    head: String,
    body: String,
    calls: Vec<FuncId>,
    vm: bool,
    depth: bool,
    throws: bool,
    /// It can fail with an error its caller must place.
    pending: bool,
    /// Where it calls a function on a cycle of calls, itself perhaps: what a stack overflow is blamed on.
    recursion: Option<String>,
    /// It has slots on the shadow stack to give back.
    framed: bool,
    /// How many shadow stack slots its frame reserves, and whether it takes varargs.
    slots: usize,
    vararg: bool,
    /// It calls itself in tail position: a loop.
    repeats: bool,
    /// It can be left.
    exits: bool,
    is_async: bool,
}

/// How many bytes of Rust a file of functions has before the next one begins.
const SHARD: usize = 1 << 20;

/// The longest code of a function that is unrolled into itself.
const UNROLLED: usize = 3000;
/// A function with one call is part of its caller, though strangers may call it too, up to so many bytes: it is there twice.
const SINGLE: usize = 6000;
/// Minimum generated body size (bytes) at which real-stack headroom charge adjustment is emitted
/// on function entry, keeping small hot functions free of overhead.
const STACK_BACKSTOP_MIN_BODY: usize = 1024;

/// Marks the final pass replaces.
const MARK: char = '\u{1}';
const END: char = '\u{2}';

/// Where a statement of a function's own block ends.
const CUT: char = '\u{4}';

/// Re-borrows the VM state from `cx` after an async suspension point.
const REBORROW_VM: &str = "cell = cx.cell();\nvm = cell.borrow_mut();";

pub struct Emit<'a, 'f> {
    flow: &'a Flow<'f>,
    plan: &'a Plan,
    options: &'a Options,
    strings: Vec<Name>,
    keys: HashMap<Name, usize>,
    /// Texts besides the constant strings, by their numbers after those.
    texts: Vec<Name>,
    text_of: HashMap<Vec<Name>, usize>,
    /// A chunk's text, a line, and where the operands' names begin and how many there are.
    sites: Vec<Site>,
    site_of: HashMap<Site, usize>,
    datas: Vec<Vec<String>>,
    /// Compiled patterns, by their text and whether a `^` anchors it.
    patterns: Vec<((Name, bool), String)>,
    // The function being printed.
    cur: FuncId,
    twin: bool,
    text: Text,
    temps: usize,
    /// Shadow stack slots in use, after function setup (`base_slots`), `me`'s slot if any, and peaks.
    slots: usize,
    base_slots: usize,
    self_slot: Option<usize>,
    peak: usize,
    most_slots: usize,
    /// Objects loops hold that no variable names.
    hidden: Vec<String>,
    /// The reads made before the loops being printed.
    early: Vec<(early::Path, Val)>,
    again: Option<Again>,
    scope: Vec<VarId>,
    /// Variables declared before a labelled block they are set in.
    hoisted: HashSet<VarId>,
    /// The numbers of the loops being printed, for `break`.
    loops: Vec<usize>,
    /// How to jump to each label from where it can be seen, and the loop a jump back ends a round of.
    jumps: HashMap<usize, (String, Option<usize>)>,
    /// The next block printed is a function's own.
    outermost: bool,
    /// Somebody may see what the collector took before the innermost loop is over, or the function.
    shown: bool,
    /// The functions in which a slot holds something for longer than its variable, as nobody could see that.
    lingering: BTreeSet<FuncId>,
    /// What the next call printed is for.
    wanted: Wanted,
    /// The call being printed is in tail position: its errors are its caller's caller's.
    in_tail: bool,
    /// The site of the protected call being printed, and whether calls inside it are traced.
    protecting: Option<(String, bool)>,
    /// Functions called through their value: they need entries that take any arguments.
    by_value: HashSet<FuncId>,
    /// Functions left to the evaluator: no compiled code is emitted for them.
    evaluated: HashSet<FuncId>,
    /// Those only strangers or the evaluator may call so.
    entered: HashSet<FuncId>,
    /// Of these, the ones compiled code has one call of, which is as quick as if it were the only one.
    single: HashSet<FuncId>,
    /// The finalizers that lead to no strangers: compiled code need not leave after them.
    finalizers: HashSet<FuncId>,
    /// What it takes for true of places besides what the walks of its functions have read.
    looks: Looks,
    /// Functions whose calls can be left out when nobody uses their results; and those that could, but for long texts.
    pure: [HashSet<FuncId>; 2],
    /// Where the function being printed can be left for the evaluator, and what it holds for that.
    leaving: Exits,
    /// Compact static exit-frame tables shared across all deoptimization sites.
    exit_tables: ExitTables,
    /// The operation being printed, when it is not what its expression comes to.
    step: Option<Step>,
    /// The last call after which the function was left if it must be.
    asked: Option<Step>,
    /// The functions as the evaluator has them.
    units: Vec<Code>,
    /// Whether this program can grow `c_depth` past leaf calls (coroutines, `xpcall`, loaders, host, `__tostring`, `__gc`, or open mode).
    can_nest_c_depth: bool,
    /// Whether this program may invoke `xpcall` (so throwing functions record their error-raise call depth).
    has_xpcall: bool,
}

/// A read whose place among the hash entries of a table the same statement writes to.
struct Again {
    read: usize,
    /// The value written, by its number.
    write: usize,
    /// The variable that keeps the place.
    place: String,
}

/// How a call's results are used.
#[derive(Clone, Copy)]
struct Wanted {
    /// They are the function's own results.
    tail: bool,
    /// Their number shows.
    open: bool,
    /// This many are used at most.
    most: usize,
}

impl Default for Wanted {
    fn default() -> Wanted {
        Wanted {
            tail: false,
            open: false,
            most: usize::MAX,
        }
    }
}

type Site = (usize, u32, usize, usize);

/// Prints a program.
pub fn program(flow: &Flow<'_>, plan: &Plan, options: &Options) -> Printed {
    program_checked(flow, plan, options).expect("valid emit options")
}

/// Prints a program after resolving and validating selective compilation options.
pub(super) fn program_checked(
    flow: &Flow<'_>,
    plan: &Plan,
    options: &Options,
) -> Result<Printed, Vec<super::Error>> {
    let evaluated = resolve_evaluated(flow, options)?;
    let mut emit = Emit::new(flow, plan, options);
    emit.evaluated = evaluated;
    emit.find_pure();
    for (f, info) in flow.infos.iter().enumerate() {
        if info.reached && info.callers.iter().any(|caller| !caller.direct) {
            emit.by_value.insert(f);
        }
    }
    emit.by_value
        .extend(flow.modules.iter().filter_map(|(name, &f)| {
            (flow.infos[f].reached && (flow.by_value || flow.has_preload(name))).then_some(f)
        }));
    if flow.strangers.is_some() {
        emit.note_entered();
    }
    let mut texts: HashMap<(FuncId, bool), Text> = HashMap::default();
    let reached: Vec<FuncId> = (0..flow.hir.funcs.len())
        .filter(|f| flow.infos[*f].reached)
        .collect();
    for &f in &reached {
        if emit.is_compiled(f) {
            texts.insert((f, false), emit.function(f, false));
            if plan.funcs[f].twin {
                texts.insert((f, true), emit.function(f, true));
            }
        } else if flow.strangers.is_some() {
            emit.units[f] = emit.lower(f).0;
        }
    }
    Ok(emit.finish(&reached, texts))
}

/// Resolves `options.hot` once into the set of reached non-main functions left to the evaluator.
fn resolve_evaluated(
    flow: &Flow<'_>,
    options: &Options,
) -> Result<HashSet<FuncId>, Vec<super::Error>> {
    let Some(hot) = options.hot.as_ref() else {
        return Ok(HashSet::default());
    };
    if flow.strangers.is_none() {
        return Err(vec![super::Error {
            file: flow.hir.chunks[flow.hir.funcs[flow.main].chunk]
                .shown
                .clone(),
            line: 0,
            message: "selective compilation (`hot`) requires open mode".to_owned(),
        }]);
    }
    let mut by_site: HashMap<(&[u8], u32), Vec<FuncId>> = HashMap::default();
    for (f, func) in flow.hir.funcs.iter().enumerate() {
        if f == flow.anyone {
            continue;
        }
        let name = &flow.hir.chunks[func.chunk].source;
        let name = name.strip_prefix(b"@").unwrap_or(name);
        by_site.entry((name, func.line)).or_default().push(f);
    }
    let mut compiled = HashSet::default();
    let mut missing = Vec::new();
    for (file, line) in hot {
        let matched = by_site.get(&(file.as_bytes(), *line)).or_else(|| {
            file.strip_prefix('@')
                .and_then(|stripped| by_site.get(&(stripped.as_bytes(), *line)))
        });
        match matched {
            Some(funcs) => compiled.extend(funcs.iter().copied()),
            None => missing.push(super::Error {
                file: file.clone(),
                line: *line,
                message: "hot list entry names no function".to_owned(),
            }),
        }
    }
    if !missing.is_empty() {
        return Err(missing);
    }
    let evaluated = (0..flow.hir.funcs.len())
        .filter(|&f| {
            f != flow.main && f != flow.anyone && flow.infos[f].reached && !compiled.contains(&f)
        })
        .collect();
    Ok(evaluated)
}

impl<'a, 'f> Emit<'a, 'f> {
    fn new(flow: &'a Flow<'f>, plan: &'a Plan, options: &'a Options) -> Self {
        Emit {
            flow,
            plan,
            options,
            evaluated: HashSet::default(),
            strings: Vec::new(),
            keys: HashMap::default(),
            texts: Vec::new(),
            text_of: HashMap::default(),
            sites: Vec::new(),
            site_of: HashMap::default(),
            datas: Vec::new(),
            patterns: Vec::new(),
            cur: 0,
            twin: false,
            text: Text::default(),
            temps: 0,
            slots: 0,
            base_slots: 0,
            self_slot: None,
            peak: 0,
            most_slots: 0,
            hidden: Vec::new(),
            early: Vec::new(),
            again: None,
            scope: Vec::new(),
            hoisted: HashSet::default(),
            loops: Vec::new(),
            jumps: HashMap::default(),
            outermost: false,
            shown: false,
            lingering: BTreeSet::new(),
            wanted: Wanted::default(),
            in_tail: false,
            protecting: None,
            by_value: std::iter::once(flow.main).collect(),
            entered: HashSet::default(),
            finalizers: HashSet::default(),
            single: HashSet::default(),
            looks: Looks::default(),
            pure: Default::default(),
            leaving: Exits::default(),
            exit_tables: ExitTables::default(),
            step: None,
            asked: None,
            units: vec![Code::default(); flow.hir.funcs.len()],
            can_nest_c_depth: can_nest_c_depth(flow),
            has_xpcall: has_xpcall(flow),
        }
    }

    /// Emits a `MAX_C_DEPTH` guard before an inlined non-resumable builtin under `--fuel` when `c_depth` can grow.
    pub(super) fn check_c_depth(&mut self, site: &str) {
        if self.options.fuel && self.can_nest_c_depth {
            let fails = self.fails_at(site);
            self.vm_line(&format!("vm.check_c_depth(){fails};"));
        }
    }

    /// What a place holds. The function being printed goes by that.
    fn place(&self, loc: LocId) -> &'a Ty {
        self.looks.note(loc, self.cur);
        &self.flow.locs[loc].ty
    }

    /// The place of a field; that there is none is something to go by as well.
    fn find_field(&self, c: ClassId, name: &[u8]) -> Option<LocId> {
        let found = self.flow.find_field(c, name);
        if found.is_none() {
            self.looks.note_absent(c, name, self.cur);
        }
        found
    }
}

impl Emit<'_, '_> {
    /// The functions strangers may call, or the evaluator where it takes over from those that call them.
    fn note_entered(&mut self) {
        let (flow, plan) = (self.flow, self.plan);
        // What the evaluator calls, in code that was left or never compiled, it calls through its value.
        let runs_evaluated = |f: FuncId| plan.funcs[f].exits || self.evaluated.contains(&f);
        self.entered.extend(flow.modules.values());
        let anyone_caller_exits = flow.infos[flow.anyone]
            .callers
            .iter()
            .any(|caller| runs_evaluated(caller.func));
        for (f, info) in flow.infos.iter().enumerate() {
            let evaluated = info.callers.iter().any(|caller| {
                if caller.func == flow.anyone {
                    anyone_caller_exits
                } else {
                    runs_evaluated(caller.func)
                }
            });
            if info.reached && (evaluated || flow.is_function_known(f)) {
                self.entered.insert(f);
            }
        }
        let quiet = |f: &FuncId| flow.infos[*f].reached && !plan.funcs[*f].exits;
        self.finalizers = flow.finalizers().into_iter().filter(quiet).collect();
        self.entered.extend(&self.finalizers);
        // Who calls one of these calls its value.
        self.entered.extend(&self.evaluated);
    }

    pub(super) fn is_compiled(&self, f: FuncId) -> bool {
        !self.evaluated.contains(&f)
    }

    fn has_entry(&self, f: FuncId) -> bool {
        self.by_value.contains(&f) || self.entered.contains(&f)
    }

    /// Finds the functions that would be part of their caller if nobody else could call them.
    fn find_single(&mut self, texts: &HashMap<(FuncId, bool), Text>) {
        let mut calls: HashMap<FuncId, usize> = HashMap::default();
        let called = texts.values().flat_map(|text| &text.calls);
        called.for_each(|f| *calls.entry(*f).or_default() += 1);
        let entered = self.entered.difference(&self.by_value);
        let single = entered.filter(|f| {
            let short = |text: &Text| !text.is_async && text.body.len() < SINGLE;
            !self.plan.funcs[**f].recursive
                && calls.get(f) == Some(&1)
                && texts.get(&(**f, false)).is_some_and(short)
        });
        self.single = single.copied().collect();
    }

    // --- functions ------------------------------------------------------------------------------------------

    fn function(&mut self, f: FuncId, twin: bool) -> Text {
        let (flow, plan) = (self.flow, self.plan);
        let func = &flow.hir.funcs[f];
        if flow.strangers.is_some() {
            (self.units[f], self.leaving) = self.lower(f);
        }
        (self.cur, self.twin, self.temps) = (f, twin, 0);
        self.slots = plan.funcs[f].root_of.len();
        self.self_slot = None;
        (self.peak, self.most_slots) = (self.slots, self.slots);
        self.text = Text {
            exits: self.exits(),
            is_async: twin,
            ..Text::default()
        };
        self.scope.clear();
        self.hidden.clear();
        self.early.clear();
        self.hoisted.clear();
        self.jumps.clear();
        let recursive = plan.funcs[f].recursive;
        // Parameters arrive typed; captured and changed ones move to their cells.
        let mut params = String::new();
        if self.needs_self(f) {
            params.push_str("me: Value, ");
        }
        for &param in &func.params {
            let repr = plan.vars[param].repr;
            write!(params, "mut p{param}: {}, ", rust(repr)).ok();
        }
        if func.vararg {
            params.push_str("va: Args, ");
        }
        if flow.infos[f].asks_caller {
            self.vm_line("let caller: Value = vm.x.caller;");
        }
        for (i, &up) in plan.funcs[f].ups.iter().enumerate() {
            let var = &plan.vars[up];
            let raw = match i {
                0..3 => format!("vm.funcs[me.at()].up[{i}]"),
                _ => format!("vm.funcs[me.at()].more[{}]", i - 3),
            };
            self.text.vm = true;
            let repr = if var.store == Store::Cell {
                Repr::Value
            } else {
                var.repr
            };
            let code = self.decode(&raw, repr, &var.ty);
            self.line(&format!("let x{up}: {} = {code};", rust(repr)));
        }
        let holds = |var: &&VarId| plan.vars[**var].repr == Repr::Value;
        if recursive && plan.funcs[f].allocates {
            let mut live: Vec<String> = func
                .params
                .iter()
                .filter(holds)
                .map(|p| format!("p{p}"))
                .collect();
            live.extend(
                plan.funcs[f]
                    .ups
                    .iter()
                    .filter(|up| self.is_object(**up))
                    .map(|p| format!("x{p}")),
            );
            live.extend(self.needs_self(f).then(|| "me".to_owned()));
            self.poll(live);
        }
        if plan.funcs[f].collects && self.needs_self(f) {
            // Whoever called it may hold it no longer.
            self.put_in_slot(&Val {
                code: "me".to_owned(),
                repr: Repr::Value,
                ty: Ty::BOTTOM,
            });
            self.self_slot = Some(self.slots - 1);
        }
        self.base_slots = self.slots;
        for &up in &plan.funcs[f].ups {
            self.scope.push(up);
            self.keep(up);
        }
        for &param in &func.params {
            self.enter_param(param);
        }
        self.text.body.push(CUT);
        self.outermost = true;
        self.shown = self.plan.lexical || self.exits();
        // Rust wants a value at the end even where control cannot get.
        self.block(&func.body);
        self.give(Values::List(Vec::new()));
        if self.text.repeats {
            if self.needs_self(f) && !self.needs_own_identity(f) {
                params = params.replacen("me: Value, ", "mut me: Value, ", 1);
            }
            self.text.body.insert_str(0, "'tail: loop {\n");
            self.line("}");
        }
        let mut text = std::mem::take(&mut self.text);
        let mut head = String::new();
        if self.checks_depth(f) {
            text.depth = true;
            text.throws = true;
        }
        let framed = self.most_slots > 0;
        if framed || plan.funcs[f].ret == Some(Ret::Stack) {
            text.vm = true;
            text.throws |= framed;
            match framed {
                true => writeln!(head, "let fp = vm.enter({})?;", self.most_slots).ok(),
                false => writeln!(head, "let fp = vm.top;").ok(),
            };
        }
        text.framed = framed;
        text.slots = self.most_slots;
        text.vararg = func.vararg;
        text.body.insert_str(0, &head);
        if self.checks_depth(f) && text.body.len() > STACK_BACKSTOP_MIN_BODY {
            text.vm = true;
        }
        text.head = params;
        text
    }

    /// Whether function `f` enforces `CALL_DEPTH` / `STACK_LIMIT` on entry: always for recursive
    /// functions, and for every Lua function under `--fuel` so non-recursive helpers overflow at
    /// the exact same depth and fuel as the interpreter.
    pub(super) fn checks_depth(&self, f: FuncId) -> bool {
        self.plan.funcs[f].recursive || self.options.fuel
    }

    /// Whether a function takes its own object because its body uses its captures, environment, name, or exit state.
    pub(super) fn needs_own_identity(&self, f: FuncId) -> bool {
        let func = &self.flow.hir.funcs[f];
        let by_name = func.own_name.is_some_and(|own| {
            self.plan.names_itself(self.flow, f, own)
                && self.plan.constant(&self.plan.vars[own].ty).is_none()
        });
        !self.plan.funcs[f].ups.is_empty()
            || by_name
            || self.has_own_globals(f)
            || self.flow.infos[f].names_itself
            || self.plan.funcs[f].exits && self.plan.funcs[f].index.is_none()
    }

    /// Whether a function takes its own object solely so weak tables see it while it runs.
    fn weak_self(&self, f: FuncId) -> bool {
        self.plan.lexical
            && self.plan.funcs[f].collects
            && !self.plan.is_pinned(&Ty::obj(ty::FUNCTION + f as ty::Obj))
            && self.plan.weak_funcs.contains(&f)
    }

    /// Whether a function takes its own object: for what it captured, its environment, its name, or weak-table liveness.
    fn needs_self(&self, f: FuncId) -> bool {
        self.needs_own_identity(f) || self.weak_self(f)
    }

    /// Whether a function's globals may be another table than the program's.
    fn has_own_globals(&self, f: FuncId) -> bool {
        let env = self.place(self.flow.infos[f].env);
        self.plan.constant(env).is_none()
    }

    fn enter_param(&mut self, param: VarId) {
        let plan = &self.plan.vars[param];
        self.declare(
            param,
            Val {
                code: format!("p{param}"),
                repr: plan.repr,
                ty: plan.ty.clone(),
            },
        );
    }

    // --- text -----------------------------------------------------------------------------------------------

    fn line(&mut self, code: &str) {
        self.text.body.push_str(code);
        self.text.body.push('\n');
    }

    fn vm_line(&mut self, code: &str) {
        self.text.vm = true;
        self.line(code);
    }

    fn vm_bind(&mut self, code: &str, repr: Repr, ty: Ty) -> Val {
        self.text.vm = true;
        self.bind(code, repr, ty)
    }

    fn vm_bind_value(&mut self, code: &str, ty: Ty) -> Val {
        self.text.vm = true;
        self.bind_value(code, ty)
    }

    fn with_tail<T>(&mut self, tail: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        let prev = std::mem::replace(&mut self.in_tail, tail);
        let out = f(self);
        self.in_tail = prev;
        out
    }

    fn tail_fails_at(&mut self, tail: bool, site: &str) -> String {
        self.with_tail(tail, |p| p.fails_at(site))
    }

    fn tail_check_c_depth(&mut self, tail: bool, site: &str) {
        self.with_tail(tail, |p| p.check_c_depth(site));
    }

    fn trace_builtin_call(&mut self, recorded: bool, library: &str, name: &str, site: &str) {
        if recorded {
            let builtin = lib::function(library, name).unwrap_or(crate::rt::NIL);
            self.line(&format!("vm.trace_call(Value({:#x}), {site});", builtin.0));
        }
    }

    fn trace_builtin_return(&mut self, recorded: bool) {
        if recorded {
            self.line("vm.trace_return();");
        }
    }

    fn emit_clear_slots(&mut self, slots: impl IntoIterator<Item = usize>) {
        for slot in slots {
            self.vm_line(&format!("vm.stack[fp + {slot}] = NIL;"));
        }
    }

    fn temp(&mut self) -> String {
        self.temps += 1;
        format!("t{}", self.temps)
    }

    /// Binds code to a new name.
    fn bind(&mut self, code: &str, repr: Repr, ty: Ty) -> Val {
        let name = self.temp();
        self.line(&format!("let {name}: {} = {code};", rust(repr)));
        Val {
            code: name,
            repr,
            ty,
        }
    }

    /// Binds a [`Value`] and takes the form its type allows. An integer is only made one where it is used as such.
    fn bind_value(&mut self, code: &str, ty: Ty) -> Val {
        let repr = match Repr::of(&ty) {
            Repr::Int => Repr::Value,
            repr => repr,
        };
        let code = self.decode(code, repr, &ty);
        self.bind(&code, repr, ty)
    }

    /// Prints into a side buffer; what was printed is returned.
    fn aside<T>(&mut self, print: impl FnOnce(&mut Self) -> T) -> (T, String) {
        let before = std::mem::take(&mut self.text.body);
        let result = print(self);
        (result, std::mem::replace(&mut self.text.body, before))
    }

    /// The place of an operation that can fail, and its operands' names.
    fn site(&mut self, line: u32, names: &[Vec<u8>]) -> String {
        format!("&S[{}]", self.site_number(line, names))
    }

    fn site_number(&mut self, line: u32, names: &[Vec<u8>]) -> usize {
        let site = self.whereabouts(line, names);
        *self.site_of.entry(site).or_insert_with(|| {
            self.sites.push(site);
            self.sites.len() - 1
        })
    }

    /// The numbers of the texts a place goes by: the chunk's name, and the first of so many operands' names.
    fn whereabouts(&mut self, line: u32, names: &[Vec<u8>]) -> Site {
        let chunk = Name::from(
            self.flow.hir.chunks[self.flow.hir.funcs[self.cur].chunk]
                .shown
                .as_bytes(),
        );
        let last = names
            .iter()
            .rposition(|n| !n.is_empty())
            .map_or(0, |i| i + 1);
        let names: Vec<Name> = names[..last].iter().map(|n| Name::from(&n[..])).collect();
        let count = names.len();
        (self.texts(vec![chunk]), line, self.texts(names), count)
    }

    /// The number of the first of some texts that follow each other.
    fn texts(&mut self, texts: Vec<Name>) -> usize {
        *self.text_of.entry(texts).or_insert_with_key(|texts| {
            self.texts.extend(texts.iter().cloned());
            self.texts.len() - texts.len()
        })
    }

    /// A constant string's value.
    fn key(&mut self, s: &[u8]) -> String {
        format!("Value({:#x})", self.key_value(s).0)
    }

    fn key_value(&mut self, s: &[u8]) -> Value {
        if s.len() <= SHORT_MAX {
            return Value::short(s);
        }
        if let Some(i) = crate::rt::NAMES.iter().position(|n| *n == s) {
            return Value::heap_str(i as u32, false);
        }
        let name: Name = s.into();
        let index = *self.keys.entry(name.clone()).or_insert_with(|| {
            self.strings.push(name);
            self.strings.len() - 1
        });
        let index = (crate::rt::NAMES.len() + index) as u32;
        Value::heap_str(index, s.len() > crate::rt::INTERNED)
    }

    /// `?` for a runtime operation that places its own errors.
    fn fails(&mut self) -> &'static str {
        self.text.throws = true;
        "?"
    }

    /// `?` for a library function's result: its errors are placed here, or by the caller of a tail call.
    fn fails_at(&mut self, site: &str) -> String {
        self.text.throws = true;
        self.text.vm = true;
        if self.in_tail {
            self.text.pending = true;
            return format!(".map_err(|e| vm.in_tail(e, {site}))?");
        }
        format!(".map_err(|e| vm.at(e, {site}))?")
    }

    // --- forms of values ------------------------------------------------------------------------------------

    fn decode(&self, code: &str, repr: Repr, ty: &Ty) -> String {
        match repr {
            Repr::Int if ty.num.is_exact() => format!("{code}.i()"),
            Repr::Int => format!("{code}.far()"),
            Repr::Float => format!("{code}.f()"),
            Repr::Bool => format!("({code} == TRUE)"),
            Repr::Value => code.to_owned(),
        }
    }

    fn encode(&self, code: &str, repr: Repr) -> String {
        match repr {
            Repr::Int => format!("Value::int({code})"),
            Repr::Float => format!("Value::num({code})"),
            Repr::Bool => format!("Value::bool({code})"),
            Repr::Value => code.to_owned(),
        }
    }

    /// A value in another form. A number that is a constant is written as one.
    fn to(&self, val: &Val, repr: Repr) -> String {
        if let (Some(value), true) = (
            self.plan.constant(&val.ty),
            repr != Repr::Value || val.repr != Repr::Value,
        ) {
            return literal(value, repr);
        }
        match (val.repr, repr) {
            (a, b) if a == b => val.code.clone(),
            (Repr::Int, Repr::Float) => format!("({} as f64)", val.code),
            (Repr::Float, Repr::Int) if val.ty.num.is_exact() => format!("num::int({})", val.code),
            (Repr::Float, Repr::Int) => format!("({} as i64)", val.code),
            (Repr::Value, _) => self.decode(&val.code, repr, &val.ty),
            (_, Repr::Value) => self.encode(&val.code, val.repr),
            // Code no execution reaches.
            (_, Repr::Bool) => "false".to_owned(),
            (_, Repr::Int) => "0".to_owned(),
            (_, Repr::Float) => "0.0".to_owned(),
        }
    }

    fn value(&self, val: &Val) -> String {
        self.to(val, Repr::Value)
    }

    fn constant(&self, value: Value, ty: &Ty) -> Val {
        let repr = Repr::of(ty);
        Val {
            code: literal(value, repr),
            repr,
            ty: ty.clone(),
        }
    }

    fn nil(&self) -> Val {
        self.constant(crate::rt::NIL, &Ty::NIL)
    }

    /// Whether a value is something the collector must be told of. Objects the code names are never collected.
    fn holds_object(&self, val: &Val) -> bool {
        val.repr == Repr::Value
            && (val.ty.has(HEAP) || val.ty.is_bottom())
            && !self.plan.is_pinned(&val.ty)
            && !is_constant(&val.code)
    }

    fn is_object(&self, var: VarId) -> bool {
        let plan = &self.plan.vars[var];
        plan.store == Store::Cell
            || (plan.store == Store::Local
                && plan.repr == Repr::Value
                && plan.ty.has(HEAP)
                && !self.plan.is_pinned(&plan.ty))
    }

    // --- collection -----------------------------------------------------------------------------------------

    /// Copies a variable that must outlive a collection to its shadow stack slot.
    fn keep(&mut self, var: VarId) {
        if let Some(slot) = self.plan.funcs[self.cur].root_of.get(&var) {
            self.vm_line(&format!("vm.stack[fp + {slot}] = x{var};"));
        }
    }

    /// Keeps a value no variable holds while the code after it runs; the slots are free again after the statement.
    fn protect(&mut self, val: &Val) {
        if self.holds_object(val) {
            self.put_in_slot(val);
            if self.minds_slots() && (val.ty.is_bottom() || val.ty.may_be_lost()) {
                // It stays for as long as the statement runs, also when whoever took it has let go of it.
                self.lingering.insert(self.cur);
            }
        }
    }

    fn put_in_slot(&mut self, val: &Val) {
        let slot = self.slots;
        self.slots += 1;
        self.peak = self.peak.max(self.slots);
        self.most_slots = self.most_slots.max(self.slots);
        self.vm_line(&format!("vm.stack[fp + {slot}] = {};", val.code));
    }

    fn poll(&mut self, live: Vec<String>) {
        let code = self.polling(&live.join(", "));
        self.vm_line(&code);
    }

    fn polling(&mut self, live: &str) -> String {
        // Without finalizers nothing of the program's runs meanwhile.
        let collect = if self.plan.lexical { "poll" } else { "tidy" };
        let fails = self.fails();
        format!("vm.{collect}(&[{live}]){fails};")
    }

    /// Whether evaluating an expression can collect.
    fn collects(&self, e: &Expr) -> bool {
        let mut found = self.plan.polls.contains(&e.id)
            && self.plan.funcs[self.cur].collects
            && self.is_collecting(e.id);
        e.children(&mut |child| found |= self.collects(child));
        found
    }

    fn is_collecting(&self, site: usize) -> bool {
        self.plan.polls.contains(&site)
    }

    /// Appends emitted statements to `self.text.body`, fusing a leading `vm.burn(...)` in `code` with a
    /// trailing `vm.burn(...)` in `self.text.body` when nothing separates them.
    fn push_body(&mut self, code: &str) {
        if self.options.fuel
            && let Some((first, rest)) = code.split_once('\n')
            && let Some(work) = parse_burn(first)
            && self.fuse_trailing_burn(work)
        {
            self.text.body.push_str(rest);
            return;
        }
        self.text.body.push_str(code);
    }

    /// If `self.text.body` ends with `vm.burn(before)?;` (optionally followed by `CUT` markers), replaces it
    /// in place with `vm.burn(before + work)?;` and returns `true`.
    fn fuse_trailing_burn(&mut self, work: u32) -> bool {
        let cuts = self
            .text
            .body
            .bytes()
            .rev()
            .take_while(|&b| b == CUT as u8)
            .count();
        let Some(trimmed) = self.text.body[..self.text.body.len() - cuts].strip_suffix('\n') else {
            return false;
        };
        let start = trimmed.rfind(['\n', CUT]).map_or(0, |at| at + 1);
        let Some(before) = parse_burn(&trimmed[start..]) else {
            return false;
        };
        let Some(fused) = before.checked_add(work) else {
            return false;
        };
        self.text.body.truncate(start);
        writeln!(self.text.body, "vm.burn({fused})?;").ok();
        for _ in 0..cuts {
            self.text.body.push(CUT);
        }
        true
    }

    /// Pays for code, if the program counts fuel.
    fn burn(&mut self, work: u32) {
        if self.options.fuel {
            let fails = self.fails();
            // What nothing separates is paid at once.
            if self.fuse_trailing_burn(work) {
                self.text.vm = true;
            } else {
                self.vm_line(&format!("vm.burn({work}){fails};"));
            }
        }
    }

    /// Pays for code when `work > 0` and the program counts fuel.
    fn burn_if(&mut self, work: u64) {
        if self.options.fuel && work > 0 {
            self.burn(work as u32);
        }
    }

    /// The end of a loop's round: a collection if enough was allocated.
    fn round(&mut self, id: usize) {
        if self.plan.polls.contains(&id) {
            let mut live: Vec<String> = self.hidden.clone();
            for &var in &self.scope {
                let plan = &self.plan.funcs[self.cur];
                let needed = plan.last.get(&var).is_some_and(|last| *last >= id);
                if needed
                    && self.is_object(var)
                    && !self.is_placeless(var)
                    && !plan.root_of.contains_key(&var)
                {
                    live.push(format!("x{var}"));
                }
            }
            self.poll(live);
        }
    }

    // --- statements -----------------------------------------------------------------------------------------

    /// Prints a block; false when control never leaves its end.
    fn block(&mut self, block: &Block) -> bool {
        let depth = self.scope.len();
        let falls = self.statements(&block.statements);
        self.scope.truncate(depth);
        falls
    }

    /// A statement list. One label is a labelled block that jumps forward leave, or a labelled loop that jumps back
    /// repeat; among several, a counter says which part comes next.
    fn statements(&mut self, statements: &[Stat]) -> bool {
        let outermost = std::mem::take(&mut self.outermost);
        let labels: Vec<(usize, usize)> = statements
            .iter()
            .filter_map(|s| {
                if let Stat::Label { label, id } = s {
                    Some((*label, *id))
                } else {
                    None
                }
            })
            .collect();
        let [(label, id)] = labels[..] else {
            return match labels.is_empty() {
                true => statements.iter().all(|statement| {
                    let falls = self.statement(statement);
                    self.text.body.extend(outermost.then_some(CUT));
                    falls
                }),
                false => self.segments(statements, &labels),
            };
        };
        let at = statements
            .iter()
            .position(|s| matches!(s, Stat::Label { .. }))
            .unwrap_or(0);
        let (before, after) = (&statements[..at], &statements[at + 1..]);
        let mut falls = true;
        if before.iter().any(|s| s.jumps_to(label)) {
            // A variable the rest can see is declared outside of the block that sets it.
            self.hoist_all(before);
            self.jumps
                .insert(label, (format!("break 'g{label};"), None));
            self.line(&format!("'g{label}: {{"));
            self.statements(before);
            self.line("}");
        } else {
            falls = self.statements(before);
        }
        if after.iter().any(|s| s.jumps_to(label)) {
            self.jumps
                .insert(label, (format!("continue 'g{label};"), Some(id)));
            self.line(&format!("'g{label}: loop {{"));
            falls = self.statements(after);
            if falls {
                self.line(&format!("break 'g{label};"));
            }
            self.line("}");
            return falls;
        }
        falls && self.statements(after)
    }

    fn segments(&mut self, statements: &[Stat], labels: &[(usize, usize)]) -> bool {
        let first = labels[0].0;
        self.hoist_all(statements);
        self.line(&format!("let mut at{first} = 0;\n'g{first}: loop {{"));
        let mut falls = true;
        for (i, part) in statements
            .split(|s| matches!(s, Stat::Label { .. }))
            .enumerate()
        {
            self.line(&format!("if at{first} == {i} {{"));
            for (j, &(label, id)) in labels.iter().enumerate() {
                let jump = format!("{{ at{first} = {}; continue 'g{first}; }}", j + 1);
                self.jumps.insert(label, (jump, (j < i).then_some(id)));
            }
            falls = self.statements(part);
            if falls {
                self.line(&format!("at{first} = {};", i + 1));
            }
            self.line("}");
        }
        self.line("break;\n}");
        falls
    }

    fn hoist_all(&mut self, statements: &[Stat]) {
        for statement in statements {
            if let Stat::Local { vars, .. } = statement {
                vars.iter().for_each(|var| self.hoist(*var));
            }
        }
    }

    fn hoist(&mut self, var: VarId) {
        let plan = &self.plan.vars[var];
        if self.hoisted.insert(var) && !matches!(plan.store, Store::Static(_)) {
            let repr = if plan.store == Store::Cell {
                Repr::Value
            } else {
                plan.repr
            };
            self.line(&format!("let mut x{var}: {} = {};", rust(repr), zero(repr)));
        }
    }

    fn statement(&mut self, statement: &Stat) -> bool {
        let slots = self.slots;
        let outer = std::mem::replace(&mut self.peak, slots);
        let shown = self.shown;
        if statement.is_loop() {
            // What is left over after a round is of interest within the loop only if somebody can look there.
            self.shown &= self.plan.shows(self.flow, statement);
        }
        let falls = self.print(statement);
        self.shown = shown;
        if falls && shown {
            self.forget(statement, slots..self.peak);
        }
        // A round begins with what the last one left there.
        if falls && !shown || statement.is_loop() {
            let mut vars = Vec::new();
            if self.minds_slots() {
                statement.declared(&mut vars);
            }
            self.linger(&vars);
        }
        self.peak = self.peak.max(outer);
        self.slots = slots;
        falls
    }

    /// Clears the slots of a statement's values and of the variables in its blocks: a program that can tell what is
    /// collected must not find that they are still there.
    fn forget(&mut self, statement: &Stat, values: Range<usize>) {
        let mut vars = Vec::new();
        statement.declared(&mut vars);
        let roots = &self.plan.funcs[self.cur].root_of;
        let slots: Vec<usize> = vars
            .iter()
            .filter_map(|var| roots.get(var).copied())
            .chain(values)
            .collect();
        self.emit_clear_slots(slots);
    }

    /// Whether it matters which functions leave something in a slot: strangers may make a table weak, in a program that
    /// has none itself.
    fn minds_slots(&self) -> bool {
        self.flow.loads_more() && !self.plan.lexical
    }

    /// Notes that some variables are gone, and their slots are not cleared.
    fn linger(&mut self, vars: &[VarId]) {
        let roots = &self.plan.funcs[self.cur].root_of;
        let holds = |var: &VarId| roots.contains_key(var) && self.plan.vars[*var].ty.may_be_lost();
        if self.minds_slots() && vars.iter().any(holds) {
            self.lingering.insert(self.cur);
        }
    }

    /// Before a tail call that replaces this frame: clears its shadow-stack slots and varargs, or notes that it does
    /// not so open programs move the function to the evaluator if weak tables appear.
    pub(super) fn clear_tail(&mut self, callee: Option<&str>) {
        if !self.in_tail {
            return;
        }
        if self.plan.lexical {
            if self.flow.hir.funcs[self.cur].vararg {
                self.text.vm = true;
            }
            let what = callee.unwrap_or("");
            write!(self.text.body, "{MARK}C{what}{END}").ok();
        } else if self.minds_slots() {
            let base = self.plan.funcs[self.cur].root_of.len();
            if self.slots > base || self.flow.hir.funcs[self.cur].vararg {
                self.lingering.insert(self.cur);
            } else {
                self.linger(&self.scope.clone());
            }
        }
    }

    fn print(&mut self, statement: &Stat) -> bool {
        match statement {
            Stat::Call(call) if self.is_pure(call) => {}
            Stat::Call(call) => {
                self.call_for_effect(call);
                return !self
                    .flow
                    .many
                    .get(&call.id)
                    .is_some_and(super::flow::Many::diverges);
            }
            Stat::Local { vars, values }
                if vars.iter().all(|v| self.plan.is_unread(self.flow, *v))
                    && values.iter().all(|v| self.is_pure(v)) =>
            {
                let cleared = values.iter().all(|value| matches!(value.kind, Kind::Nil));
                vars.iter().for_each(|var| self.replace(*var, cleared));
                self.scope.extend(vars);
            }
            Stat::Local { vars, values } if self.is_replaced_later(vars, values) => {
                let nil = self.nil();
                self.declare(vars[0], nil);
                let function = self.expr(&values[0]);
                self.store(vars[0], function);
            }
            Stat::Local { vars, values } => {
                let values = self.take(values, vars.len());
                for (&var, val) in vars.iter().zip(values) {
                    self.declare(var, val);
                }
            }
            Stat::Assign {
                targets,
                values,
                line,
            } => self.assign(targets, values, *line),
            Stat::Do(body) => {
                self.line("{");
                let falls = self.block(body);
                self.line("}");
                return falls;
            }
            Stat::While {
                condition,
                body,
                header_fuel,
                id,
            } => return self.while_loop(condition, body, *header_fuel, *id),
            Stat::Repeat {
                body,
                condition,
                cond_fuel,
                id,
            } => return self.repeat_loop(body, condition, *cond_fuel, *id),
            Stat::If { arms, otherwise } => return self.conditional(arms, otherwise.as_ref()),
            Stat::NumericFor {
                var,
                range,
                body,
                line,
                id,
            } => self.numeric_for(*var, range, body, *line, *id),
            Stat::GenericFor {
                vars,
                values,
                body,
                line,
                step,
                id,
            } => {
                self.generic_for(vars, values, body, *line, (*step, *id));
            }
            Stat::Return(values, _) => {
                self.return_values(values);
                return false;
            }
            Stat::Break => {
                let current = self.loops.last().copied().unwrap_or(0);
                self.line(&format!("break 'l{current};"));
                return false;
            }
            Stat::Goto(label) => {
                // It leaves blocks before their slots are cleared.
                self.linger(&self.scope.clone());
                let (jump, back) = self.jumps[label].clone();
                if let Some(id) = back {
                    self.round(id);
                }
                self.line(&jump);
                return false;
            }
            Stat::Label { .. } => unreachable!("labels split their block"),
            Stat::Burn(work) => self.burn_if(u64::from(*work)),
        }
        true
    }

    /// Whether a statement is a local function that something else may take the name of: it finds itself in the name's
    /// cell, which must be there before the function is.
    fn is_replaced_later(&self, vars: &[VarId], values: &[Expr]) -> bool {
        let ([var], [value]) = (vars, values) else {
            return false;
        };
        matches!(value.kind, Kind::Func(f) if self.plan.funcs[f].ups.contains(var))
    }

    /// Whether a variable needs no place: all know what it holds, or nobody asks.
    fn is_placeless(&self, var: VarId) -> bool {
        self.plan.vars[var].known || self.plan.is_unread(self.flow, var)
    }

    /// Another variable stands for one from here on: its slot is cleared, or it is noted that it is not.
    fn replace(&mut self, var: VarId, cleared: bool) {
        let Some(old) = self.flow.hir.vars[var].replaces else {
            return;
        };
        if !cleared {
            self.linger(&[old]);
        } else if let Some(slot) = self.plan.funcs[self.cur].root_of.get(&old) {
            self.vm_line(&format!("vm.stack[fp + {slot}] = NIL;"));
        }
    }

    /// Declares a variable with its first value.
    fn declare(&mut self, var: VarId, val: Val) {
        let plan = &self.plan.vars[var];
        self.scope.push(var);
        self.replace(var, self.shown || val.ty.only(NIL));
        if self.is_placeless(var) {
            return;
        }
        match plan.store {
            Store::Static(k) if plan.open && val.ty.only(NIL) => {
                // The evaluator looks for it there.
                self.vm_line(&format!("vm.s[{k}] = NIL;"));
            }
            Store::Static(_) => self.store(var, val),
            Store::Local => {
                let code = self.fit(&val, plan.repr);
                match self.hoisted.contains(&var) {
                    true => self.line(&format!("x{var} = {code};")),
                    false => self.line(&format!("let mut x{var}: {} = {code};", rust(plan.repr))),
                }
                self.keep(var);
            }
            Store::Cell => {
                let code = self.value(&val);
                let (set, ty) = if self.hoisted.contains(&var) {
                    ("", "")
                } else {
                    ("let mut ", ": Value")
                };
                self.vm_line(&format!("{set}x{var}{ty} = vm.new_cell({code});"));
                self.keep(var);
            }
        }
    }

    /// A value in the form its variable has; a nil no code reads becomes any value of that form.
    fn fit(&self, val: &Val, repr: Repr) -> String {
        if repr != Repr::Value && val.ty.only(NIL) {
            zero(repr).to_owned()
        } else {
            self.to(val, repr)
        }
    }

    /// Assigns a variable already declared.
    fn store(&mut self, var: VarId, val: Val) {
        let plan = &self.plan.vars[var];
        if self.is_placeless(var) {
            return;
        }
        let code = self.fit(&val, plan.repr);
        match plan.store {
            Store::Local => {
                self.line(&format!("x{var} = {code};"));
                self.keep(var);
            }
            Store::Static(k) => {
                let int = plan.repr == Repr::Int && !plan.open;
                let (bank, code) = if int {
                    ("n", code)
                } else {
                    ("s", self.encode(&code, plan.repr))
                };
                self.vm_line(&format!("vm.{bank}[{k}] = {code};"));
            }
            Store::Cell => {
                let code = self.encode(&code, plan.repr);
                self.vm_line(&format!("vm.cells[x{var}.at()] = {code};"));
            }
        }
    }

    /// Keeps a value from what the rest of its statement changes.
    fn hold(&mut self, val: &mut Val) {
        if self.plan.constant(&val.ty).is_none() && !val.code.starts_with('t') {
            *val = self.bind(&val.code.clone(), val.repr, val.ty.clone());
        }
    }

    /// Has the read of `t[k]` in `t[k] = (t[k] or 0) + 1` keep its place for the write, if it looks among hash entries.
    fn expect_again(&mut self, target: &Expr, value: &Expr) {
        self.again = None;
        let Kind::Index(_, key) = &target.kind else {
            return;
        };
        let ty = self.ty(key);
        let is_name = ty.only(STR | NIL) && ty.strings().is_some();
        if ty.has(NUM) || is_name {
            return;
        }
        if let Some(read) = self.reread(target, value) {
            let place = self.temp();
            self.line(&format!("let mut {place}: usize = usize::MAX;"));
            self.again = Some(Again {
                read,
                write: value.id,
                place,
            });
        }
    }

    fn assign(&mut self, targets: &[Expr], values: &[Expr], line: u32) {
        let sets = |var| {
            let mut targets = targets.iter();
            targets.any(|target| matches!(target.kind, Kind::Var(set) if set == var))
        };
        let mut places = Vec::new();
        for (i, target) in targets.iter().enumerate() {
            let place = match &target.kind {
                Kind::Index(o, k) => {
                    let (mut object, mut key) = (self.expr(o), self.expr(k));
                    for (e, val) in [(o, &mut object), (k, &mut key)] {
                        // It is what it is now, whatever is stored before.
                        let steady = matches!(e.kind, Kind::Var(var) if !sets(var));
                        if targets.len() > 1 && !steady {
                            self.hold(val);
                            self.note_value(e.id, 0, val);
                        }
                    }
                    let rest: Vec<&Expr> = targets[i + 1..].iter().chain(values).collect();
                    if rest.iter().any(|e| self.collects(e)) {
                        self.protect(&object);
                        self.protect(&key);
                    }
                    Some((object, key))
                }
                _ => None,
            };
            places.push(place);
        }
        if let ([target], [value]) = (targets, values) {
            self.expect_again(target, value);
        }
        let mut vals = self.take(values, targets.len());
        if targets.len() > 1 {
            // Every value is read before the first is stored.
            vals.iter_mut().for_each(|val| self.hold(val));
            let last = values.len().saturating_sub(1);
            for (i, val) in vals.iter().enumerate().filter(|_| !values.is_empty()) {
                self.note_value(values[i.min(last)].id, i.saturating_sub(last), val);
            }
        }
        // Metamethods the stores call are known by the last value's number.
        let id = values.last().map_or(usize::MAX, |v| v.id);
        // The last target is stored first: what the others need waits for as long as its metamethod runs.
        let waiting = match self.is_collecting(id) {
            true => targets.iter().rposition(|target| self.is_watched(target)),
            false => None,
        };
        for (place, val) in places.iter().zip(&vals).take(waiting.unwrap_or(0)) {
            if let Some((object, key)) = place {
                self.protect(object);
                self.protect(key);
            }
            self.protect(val);
        }
        for (i, ((target, place), val)) in targets.iter().zip(places).zip(vals).enumerate().rev() {
            self.step = Some(Step::Store(id, i));
            match (&target.kind, place) {
                (Kind::Var(var), _) => self.store(*var, val),
                (Kind::Global(name), _) => self.set_global(name, val, (line, id)),
                (Kind::Index(o, k), Some((object, key))) => {
                    // The interpreter names a table by its variable where `__newindex` leads to nothing that can be
                    // indexed, too, but not when it stores what it computed under a constant name.
                    let literal = |e: &Expr| {
                        matches!(
                            e.kind,
                            Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_)
                        )
                    };
                    let computed = targets.len() > 1 || !values.first().is_some_and(literal);
                    let names = match matches!(k.kind, Kind::Str(_)) && computed {
                        true => vec![&**o],
                        false => vec![&**o, &**o],
                    };
                    self.set_field(&object, &key, &val, (line, id), &names)
                }
                _ => unreachable!("the parser accepts no other target"),
            }
        }
        self.step = None;
    }

    /// Whether a store to a target may call `__newindex`.
    fn is_watched(&self, target: &Expr) -> bool {
        match &target.kind {
            Kind::Index(o, _) => self.may_handle(self.ty(o), b"__newindex"),
            Kind::Global(_) => self.may_handle(self.environment(), b"__newindex"),
            _ => false,
        }
    }

    // --- control --------------------------------------------------------------------------------------------

    fn conditional(&mut self, arms: &[(Expr, Block, u32)], otherwise: Option<&Block>) -> bool {
        let Some(((condition, body, else_diff), rest)) = arms.split_first() else {
            return otherwise.is_none_or(|body| self.block(body));
        };
        let tested = self.flow.types[condition.id].clone();
        let falsy = NIL | FALSE;
        if !tested.is_bottom() && tested.only(falsy) {
            self.effect(condition);
            self.burn_if(u64::from(*else_diff));
            return self.conditional(rest, otherwise);
        }
        let test = self.condition(condition);
        if !tested.is_bottom() && !tested.has(falsy) {
            self.line("{");
            let falls = self.block(body);
            self.line("}");
            return falls;
        }
        self.line(&format!("if {test} {{"));
        let mut falls = self.block(body);
        let (rest_falls, printed) = self.aside(|p| {
            p.burn_if(u64::from(*else_diff));
            p.conditional(rest, otherwise)
        });
        falls |= rest_falls;
        if printed.is_empty() {
            self.line("}");
        } else {
            self.line("} else {");
            self.text.body.push_str(&printed);
            self.line("}");
        }
        falls
    }

    /// Prints `body` as a loop that `break` leaves.
    fn looped(&mut self, head: &str, body: impl FnOnce(&mut Self)) {
        self.temps += 1;
        let number = self.temps;
        self.line(&format!("'l{number}: {head} {{"));
        self.loops.push(number);
        body(self);
        self.loops.pop();
        self.line("}");
    }

    fn while_loop(&mut self, condition: &Expr, body: &Block, header_fuel: u32, id: usize) -> bool {
        let tested = self.flow.types[condition.id].clone();
        if !tested.is_bottom() && tested.only(NIL | FALSE) {
            self.burn_if(u64::from(header_fuel));
            self.effect(condition);
            return true;
        }
        let early = self.read_early(&[], Some(condition), body);
        let (test, before) = self.aside(|p| {
            p.burn_if(u64::from(header_fuel));
            p.condition(condition)
        });
        let endless = !tested.is_bottom() && !tested.has(NIL | FALSE);
        let head = if before.is_empty() && !endless {
            format!("while {test}")
        } else {
            "loop".to_owned()
        };
        self.looped(&head, |p| {
            p.text.body.push_str(&before);
            if !before.is_empty() && !endless {
                p.line(&format!("if !{test} {{ break; }}"));
            }
            if p.block(body) {
                p.round(id);
            }
        });
        self.early.truncate(early);
        !endless || super::flow::leaves(body)
    }

    fn repeat_loop(&mut self, body: &Block, condition: &Expr, cond_fuel: u32, id: usize) -> bool {
        let mut ends = true;
        let early = self.read_early(&[], Some(condition), body);
        self.looped("loop", |p| {
            let depth = p.scope.len();
            if p.statements(&body.statements) {
                p.burn_if(u64::from(cond_fuel));
                let tested = p.flow.types[condition.id].clone();
                let test = p.condition(condition);
                ends = tested.is_bottom() || tested.has(!(NIL | FALSE));
                p.line(&format!("if {test} {{ break; }}"));
                p.round(id);
            } else {
                ends = false;
            }
            p.scope.truncate(depth);
        });
        self.early.truncate(early);
        ends || super::flow::leaves(body)
    }

    fn numeric_for(&mut self, var: VarId, range: &[Expr], body: &Block, line: u32, id: usize) {
        let mut bounds = Vec::new();
        for (e, what) in range.iter().zip(["initial value", "limit", "step"]) {
            let val = self.expr(e);
            bounds.push(match val.ty.only(NUM) {
                true => val,
                false => {
                    let site = self.site(line, &[]);
                    let code = self.value(&val);
                    let fails = self.fails();
                    self.vm_bind(
                        &format!("vm.for_number({code}, {what:?}, {site}){fails}"),
                        Repr::Float,
                        Ty::num(Num::ANY),
                    )
                }
            });
        }
        let one = self.constant(Value::int(1), &Ty::int(1.0, 1.0));
        let step = bounds.get(2).cloned().unwrap_or(one);
        let (start, limit) = (&bounds[0], &bounds[1]);
        // Counted as doubles where one may pass the integers they are exact for.
        let counted = Num::counted(start.ty.num, limit.ty.num, step.ty.num);
        let int = Num::counts(start.ty.num, step.ty.num) && counted.is_exact();
        let repr = if int { Repr::Int } else { Repr::Float };
        let ty = step.ty.clone();
        let (from, by) = (self.to(start, repr), self.to(&step, repr));
        let counter = self.temp();
        self.line(&format!("let mut {counter}: {} = {from};", rust(repr)));
        let by = match self.plan.constant(&ty) {
            Some(_) => by,
            None => self.bind(&by, repr, ty.clone()).code,
        };
        // A step of zero counts up, one of negative zero or NaN down.
        let (up, down) = (ty.num.counts_up(), ty.num.hi < 0.0);
        let endless = int && !(limit.is_int() && limit.ty.num.is_exact());
        let to = match endless {
            true => {
                let up = match up || down {
                    true => up.to_string(),
                    false => format!("{by} >= 0"),
                };
                format!("num::bound({}, {up})", self.to(limit, Repr::Float))
            }
            false => self.to(limit, repr),
        };
        let to = self.bind(&to, repr, Ty::num(Num::ANY)).code;
        let head = if up {
            format!("while {counter} <= {to}")
        } else if down {
            format!("while {counter} >= {to}")
        } else if int {
            format!("while if {by} >= 0 {{ {counter} <= {to} }} else {{ {counter} >= {to} }}")
        } else {
            format!("while num::for_in_range({counter}, {to}, {by})")
        };
        let var_ty = self.place(self.flow.vars[var]).clone();
        let controls = [&counter, &to, &by].map(|code| self.encode(code, repr));
        self.note_control(id, controls);
        let early = self.read_early(&[var], None, body);
        let emit_loop = |p: &mut Self, skip_entry_burn: bool| {
            let var_ty = var_ty.clone();
            let stats = if skip_entry_burn {
                &body.statements[1..]
            } else {
                &body.statements[..]
            };
            p.looped(&head, |p| {
                let depth = p.scope.len();
                p.declare(
                    var,
                    Val {
                        code: counter.clone(),
                        repr,
                        ty: var_ty,
                    },
                );
                if p.statements(stats) {
                    p.round(id);
                    p.line(&format!("{counter} += {by};"));
                }
                p.scope.truncate(depth);
            });
        };
        if self.options.fuel
            && !endless
            && let Some((iter_cost, writes_observable)) = self.batchable_for_body(var, body, id)
        {
            self.text.vm = true;
            self.text.throws = true;
            let static_exact_nonzero = int
                && !start.ty.is_bottom()
                && !limit.ty.is_bottom()
                && !step.ty.is_bottom()
                && start.ty.num.is_exact()
                && limit.ty.num.is_exact()
                && step.ty.num.is_exact()
                && (step.ty.num.lo > 0.0 || step.ty.num.hi < 0.0);
            if static_exact_nonzero {
                let trips = format!("num::for_trips_exact({counter}, {to}, {by})");
                self.emit_batched_loop(
                    &format!("vm.try_burn_batch({trips}, {iter_cost}_u64)"),
                    writes_observable,
                    emit_loop,
                );
            } else {
                let trips_fn = if int {
                    "for_trips_int"
                } else {
                    "for_trips_float"
                };
                if writes_observable {
                    self.emit_batched_loop(
                        &format!(
                            "num::{trips_fn}({counter}, {to}, {by}).is_some_and(|trips| vm.try_burn_batch(trips, {iter_cost}_u64))"
                        ),
                        true,
                        emit_loop,
                    );
                } else {
                    self.line(&format!("match num::{trips_fn}({counter}, {to}, {by}) {{"));
                    self.line(&format!(
                        "Some(trips) if vm.try_burn_batch(trips, {iter_cost}_u64) => {{"
                    ));
                    emit_loop(self, true);
                    self.line("}");
                    self.line("Some(_) => return Err(vm.exhaust_fuel()),");
                    self.line("None => {");
                    emit_loop(self, false);
                    self.line("}");
                    self.line("}");
                }
            }
        } else {
            emit_loop(self, false);
        }
        self.early.truncate(early);
        if endless {
            // A limit farther away than integers are counted to was not reached.
            let site = self.site(line, &[]);
            (self.text.vm, self.text.throws) = (true, true);
            self.line(&format!(
                "if {counter}.abs() > num::COUNTED {{ return Err(vm.endless({site})); }}"
            ));
        }
    }

    fn emit_batched_loop(
        &mut self,
        cond: &str,
        writes_observable: bool,
        emit_loop: impl Fn(&mut Self, bool),
    ) {
        if writes_observable {
            self.line(&format!("if {cond} {{"));
            emit_loop(self, true);
            self.line("} else {");
            emit_loop(self, false);
            self.line("}");
        } else {
            self.line(&format!("if !{cond} {{ return Err(vm.exhaust_fuel()); }}"));
            emit_loop(self, true);
        }
    }

    /// Returns `Some((iter_cost, writes_observable))` when a numeric `for` body satisfies every safety invariant
    /// for sound counted-loop fuel batching: fixed per-iteration cost `iter_cost`, no calls, no metamethod-capable or
    /// raising operations, no `break`/`goto`/`return`/inner loops, no allocations, and no data-dependent fuel charges.
    fn batchable_for_body(&self, var: VarId, body: &Block, id: usize) -> Option<(u32, bool)> {
        let (&Stat::Burn(iter_cost), rest) = body.statements.split_first()? else {
            return None;
        };
        if iter_cost == 0
            || self.plan.polls.contains(&id)
            || self.may_leave(body)
            || self.plan.vars[var].store == Store::Cell
            || !self.is_batchable_stats(rest)
        {
            return None;
        }
        let writes_observable =
            self.plan.vars[var].store != Store::Local || self.writes_observable_stats(rest);
        Some((iter_cost, writes_observable))
    }

    fn is_batchable_stats(&self, stats: &[Stat]) -> bool {
        stats.iter().all(|s| match s {
            Stat::Local { vars, values } => {
                vars.iter().all(|v| self.plan.vars[*v].store != Store::Cell)
                    && values.iter().all(|e| self.is_batchable_expr(e))
            }
            Stat::Assign {
                targets, values, ..
            } => {
                values.iter().all(|e| self.is_batchable_expr(e))
                    && targets.iter().all(|t| match &t.kind {
                        Kind::Var(_) => true,
                        Kind::Global(name) => {
                            let env = self.environment();
                            name.as_ref() != b"__mode"
                                && !self.has_own_globals(self.cur)
                                && !self.has_metas(env)
                                && !self.flow.may_be_strange(env)
                                && self.plan.globals.contains_key(name)
                        }
                        _ => false,
                    })
            }
            Stat::Do(inner) => self.is_batchable_stats(&inner.statements),
            Stat::If { arms, otherwise } => {
                arms.iter().all(|(cond, body, else_diff)| {
                    *else_diff == 0
                        && self.is_batchable_expr(cond)
                        && self.is_batchable_stats(&body.statements)
                }) && otherwise
                    .as_ref()
                    .is_none_or(|b| self.is_batchable_stats(&b.statements))
            }
            Stat::Burn(0) => true,
            _ => false,
        })
    }

    fn is_batchable_expr(&self, e: &Expr) -> bool {
        let ty = |e: &Expr| &self.flow.types[e.id];
        match &e.kind {
            Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_) | Kind::Var(_) => true,
            Kind::Global(name) => {
                let env = self.environment();
                !self.plan.calls.contains_key(&e.id)
                    && !self.has_own_globals(self.cur)
                    && !self.has_metas(env)
                    && !self.flow.may_be_strange(env)
                    && self.plan.globals.contains_key(name)
            }
            Kind::Index(o, k) => {
                !self.plan.calls.contains_key(&e.id)
                    && !ty(o).is_bottom()
                    && ty(o).only(ty::TABLE)
                    && !self.has_metas(ty(o))
                    && !self.flow.may_be_strange(ty(o))
                    && self.is_batchable_expr(o)
                    && self.is_batchable_expr(k)
            }
            Kind::Binary(op, a, b) => {
                if !self.is_batchable_expr(a) || !self.is_batchable_expr(b) {
                    return false;
                }
                match op {
                    super::hir::BinOp::Eq | super::hir::BinOp::Ne => {
                        !self.plan.calls.contains_key(&e.id)
                            && !may_be_long_str_eq(ty(a), ty(b))
                            && !(self.has_metas(ty(a)) && self.has_metas(ty(b)))
                    }
                    _ => {
                        !ty(a).is_bottom()
                            && !ty(b).is_bottom()
                            && ty(a).only(NUM)
                            && ty(b).only(NUM)
                    }
                }
            }
            Kind::Not(a) | Kind::One(a) => self.is_batchable_expr(a),
            Kind::Neg(a) => !ty(a).is_bottom() && ty(a).only(NUM) && self.is_batchable_expr(a),
            Kind::Len(a) => {
                !ty(a).is_bottom() && ty(a).only(ty::TABLE | STR) && self.is_batchable_expr(a)
            }
            Kind::And(a, b, rhs_fuel) | Kind::Or(a, b, rhs_fuel) => {
                *rhs_fuel == 0 && self.is_batchable_expr(a) && self.is_batchable_expr(b)
            }
            Kind::Dots
            | Kind::Func(_)
            | Kind::Table(_)
            | Kind::Call(..)
            | Kind::Method(..)
            | Kind::Concat(_) => false,
        }
    }

    /// Whether a batchable loop body writes any state observable after `OutOfFuel` (globals, tables, statics, or cells).
    fn writes_observable_stats(&self, stats: &[Stat]) -> bool {
        stats.iter().any(|s| match s {
            Stat::Local { vars, .. } => vars
                .iter()
                .any(|v| self.plan.vars[*v].store != Store::Local),
            Stat::Assign { targets, .. } => targets.iter().any(|t| match &t.kind {
                Kind::Var(v) => self.plan.vars[*v].store != Store::Local,
                Kind::Global(_) | Kind::Index(..) => true,
                _ => false,
            }),
            Stat::Do(inner) => self.writes_observable_stats(&inner.statements),
            Stat::If { arms, otherwise } => {
                arms.iter()
                    .any(|(_, b, _)| self.writes_observable_stats(&b.statements))
                    || otherwise
                        .as_ref()
                        .is_some_and(|b| self.writes_observable_stats(&b.statements))
            }
            _ => false,
        })
    }

    /// Whether any call inside a loop can collect: what the loop holds needs the shadow stack.
    fn body_collects(&self, body: &Block) -> bool {
        body.statements.iter().any(|statement| {
            let mut found = false;
            statement.parts(&mut |part| {
                found |= match part {
                    Part::Expr(e) => self.collects(e),
                    Part::Block(b) => self.body_collects(b),
                }
            });
            found || matches!(statement, Stat::GenericFor { step, .. } if self.is_collecting(*step))
        })
    }

    fn generic_for(
        &mut self,
        vars: &[VarId],
        values: &[Expr],
        body: &Block,
        line: u32,
        (step, id): (usize, usize),
    ) {
        // One that may be left in the middle needs an iterator the evaluator can go on with.
        let whole = !self.may_leave(body);
        if let Some(pattern::GmatchLoop {
            subject: s,
            next_call,
            vars: vals,
            trailing,
        }) = whole.then(|| self.gmatch_loop(values, vars)).flatten()
        {
            let kept = self.hidden.len();
            match self.body_collects(body) {
                true => self.protect(&s),
                false => self.hidden.push(s.code),
            }
            self.looped("loop", |p| {
                p.burn(luagee_syntax::fuel::GENERIC_FOR_STEP_COST);
                p.line(&format!("let Some(f) = {next_call} else {{ break; }};"));
                let depth = p.scope.len();
                for (&var, (pre, val)) in vars.iter().zip(vals) {
                    if let Some(stmt) = pre {
                        p.line(&stmt);
                    }
                    p.declare(var, val);
                }
                for stmt in trailing {
                    p.line(&stmt);
                }
                p.finish_loop_body(body, id, depth);
            });
            self.hidden.truncate(kept);
            return;
        }
        let held = self.take(values, 3);
        let f = &held[0];
        let builtin =
            f.ty.single()
                .and_then(|f| f.checked_sub(ty::BUILTIN))
                .and_then(|f| lib::describe(Value::func(f)));
        // One that nobody knows may have fields where only the general operation finds them.
        let table = held[1].ty.only(ty::TABLE)
            && !held[1].ty.is_bottom()
            && !self.flow.may_be_strange(&held[1].ty);
        let collects = self.body_collects(body) || self.is_collecting(step);
        let kept = self.hidden.len();
        for val in &held {
            if self.holds_object(val) {
                if collects {
                    self.protect(val);
                } else {
                    self.hidden.push(val.code.clone());
                }
            }
        }
        match builtin {
            Some(("_G", "next")) if table && held[2].ty.only(NIL) => {
                let early = self.read_early(vars, None, body);
                self.pairs_loop(vars, &held[1], body, id);
                self.early.truncate(early);
            }
            Some(("", "ipairs_aux")) if table && held[2].ty.num.constant() == Some(0.0) => {
                let early = self.read_early(vars, None, body);
                self.ipairs_loop(vars, &held[1], body, line, id);
                self.early.truncate(early);
            }
            _ => {
                let named: Vec<&Expr> = values.first().into_iter().collect();
                let site = self.site_of(line, &named);
                self.iterator_loop(vars, &held, body, &site, (step, id));
            }
        }
        self.hidden.truncate(kept);
    }

    fn finish_loop_body(&mut self, body: &Block, id: usize, depth: usize) {
        if self.statements(&body.statements) {
            self.round(id);
        }
        self.scope.truncate(depth);
    }

    fn pairs_loop(&mut self, vars: &[VarId], t: &Val, body: &Block, id: usize) {
        let at = self.temp();
        self.vm_line(&format!("let mut {at} = Cursor::default();"));
        let (k, v) = (self.temp(), self.temp());
        let next = lib::function("_G", "next").unwrap_or(crate::rt::NIL);
        self.note_control(id, [literal(next, Repr::Value), self.value(t), k.clone()]);
        let fails = self.fails();
        let t_code = t.code.clone();
        self.looped("loop", |p| {
            p.burn(luagee_syntax::fuel::GENERIC_FOR_STEP_COST);
            p.line(&format!(
                "let Some(({k}, {v})) = vm.advance({t_code}, &mut {at}){fails} else {{ break; }};"
            ));
            let depth = p.scope.len();
            let given = [k, v];
            for (i, &var) in vars.iter().enumerate() {
                let val = match given.get(i) {
                    Some(code) => Val {
                        code: code.clone(),
                        repr: Repr::Value,
                        ty: p.place(p.flow.vars[var]).clone(),
                    },
                    None => p.nil(),
                };
                p.declare(var, val);
            }
            p.finish_loop_body(body, id, depth);
        });
    }

    fn ipairs_loop(&mut self, vars: &[VarId], t: &Val, body: &Block, line: u32, id: usize) {
        let (i, v) = (self.temp(), self.temp());
        let step = lib::function("", "ipairs_aux").unwrap_or(crate::rt::NIL);
        let at = self.encode(&i, Repr::Int);
        self.note_control(id, [literal(step, Repr::Value), self.value(t), at]);
        self.line(&format!("let mut {i}: i64 = 0;"));
        self.looped("loop", |p| {
            let depth = p.scope.len();
            p.burn(luagee_syntax::fuel::GENERIC_FOR_STEP_COST);
            p.line(&format!("{i} += 1;"));
            let index = Val {
                code: i.clone(),
                repr: Repr::Int,
                ty: Ty::int(1.0, 4_294_967_295.0),
            };
            let site = p.site(line, &[]);
            let elem = p.get_int(t, &index, &site);
            p.line(&format!("let {v} = {elem};"));
            p.line(&format!("if {v} == NIL {{ break; }}"));
            for (n, &var) in vars.iter().enumerate() {
                let val = match n {
                    0 => index.clone(),
                    1 => Val {
                        code: v.clone(),
                        repr: Repr::Value,
                        ty: p.place(p.flow.vars[var]).clone(),
                    },
                    _ => p.nil(),
                };
                p.declare(var, val);
            }
            p.finish_loop_body(body, id, depth);
        });
    }

    fn iterator_loop(
        &mut self,
        vars: &[VarId],
        held: &[Val],
        body: &Block,
        site: &str,
        (step, id): (usize, usize),
    ) {
        let control = self.temp();
        let first = self.value(&held[2]);
        self.line(&format!("let mut {control}: Value = {first};"));
        let controls = [self.value(&held[0]), self.value(&held[1]), control.clone()];
        self.note_control(id, controls);
        let collects = self.body_collects(body);
        let kept = self.hidden.len();
        self.looped("loop", |p| {
            let depth = p.scope.len();
            let slots = p.slots;
            p.burn(luagee_syntax::fuel::GENERIC_FOR_STEP_COST);
            let arg = Val {
                code: control.clone(),
                repr: Repr::Value,
                ty: p.place(p.flow.vars[vars[0]]).clone().or(&held[2].ty),
            };
            let given = p.call_value(&held[0], &[held[1].clone(), arg], step, site);
            let vals = p.first_of(given, vars.len());
            let first = p.value(&vals[0]);
            p.line(&format!("{control} = {first};"));
            p.line(&format!("if {control} == NIL {{ break; }}"));
            p.slots = slots;
            // The next call gets it, whatever becomes of the variable.
            let next = Val {
                code: control.clone(),
                repr: Repr::Value,
                ty: vals[0].ty.clone(),
            };
            if collects {
                p.protect(&next);
            } else if p.holds_object(&next) {
                p.hidden.push(control.clone());
            }
            for (n, &var) in vars.iter().enumerate() {
                let mut val = vals[n].clone();
                if n == 0 {
                    val = Val {
                        code: control.clone(),
                        repr: Repr::Value,
                        ty: val.ty.without(NIL),
                    };
                }
                p.declare(var, val);
            }
            p.finish_loop_body(body, id, depth);
        });
        self.hidden.truncate(kept);
    }

    // --- the module -----------------------------------------------------------------------------------------

    fn finish(mut self, reached: &[FuncId], mut texts: HashMap<(FuncId, bool), Text>) -> Printed {
        // An error about a caller may pass any function on its way there, and only the run knows which those are.
        let passes = self.flow.strangers.is_some() || self.flow.blames_callers;
        for text in texts.values_mut() {
            text.pending |= passes && text.vm;
        }
        // An effect of a function is one of its callers'.
        let mut changed = true;
        while changed {
            changed = false;
            let keys: Vec<(FuncId, bool)> = texts.keys().copied().collect();
            for key in keys {
                let text = &texts[&key];
                let (mut vm, mut depth, mut throws, mut pending) =
                    (text.vm, text.depth, text.throws, text.pending);
                for callee in &text.calls {
                    let callee = &texts[&(*callee, false)];
                    vm |= callee.vm;
                    depth |= callee.depth;
                    throws |= callee.throws;
                    pending |= callee.pending;
                }
                if self.has_xpcall && throws {
                    vm = true;
                    depth = true;
                }
                let text = texts.get_mut(&key).expect("a key of the map");
                if (vm, depth, throws, pending) != (text.vm, text.depth, text.throws, text.pending)
                {
                    (text.vm, text.depth, text.throws, text.pending) = (vm, depth, throws, pending);
                    changed = true;
                }
            }
        }
        self.find_single(&texts);
        self.exit_tables.compact();
        let mut shards = vec![String::new()];
        for &f in reached {
            let is_full = shards.last().is_some_and(|shard| shard.len() > SHARD);
            if is_full && self.options.files.is_some() {
                shards.push(String::new());
            }
            for twin in [false, true] {
                if let (Some(text), Some(out)) = (texts.get(&(f, twin)), shards.last_mut()) {
                    self.print_function(out, f, text, &texts);
                }
            }
        }
        let frames = self.frames(reached, &texts);
        let (functions, files) = in_files(shards, self.options.files.as_deref());
        let text = self.print_program(&functions, &frames);
        Printed { text, files }
    }

    /// How many bytes the code of each function that may be suspended is taken to need for its variables, with those of
    /// the functions whose code is a part of it.
    fn frames(
        &self,
        reached: &[FuncId],
        texts: &HashMap<(FuncId, bool), Text>,
    ) -> HashMap<FuncId, u32> {
        let mut frames: HashMap<FuncId, u32> = HashMap::default();
        // A function waits for others that are no part of it only on a cycle of calls: the rest have an order.
        let mut left: Vec<FuncId> = reached.to_vec();
        left.retain(|f| texts.contains_key(&(*f, true)));
        let mark = format!("{MARK}a");
        let tail_mark = format!("{MARK}A");
        while !left.is_empty() {
            let before = left.len();
            left.retain(|f| {
                let body = &texts[&(*f, true)].body;
                let awaited = body
                    .match_indices(&mark)
                    .chain(body.match_indices(&tail_mark))
                    .filter_map(|(at, _)| {
                        let name = body[at + 2..].split([END, ',']).next()?;
                        name.parse::<FuncId>().ok()
                    });
                let parts = awaited.filter(|g| !self.plan.funcs[*g].recursive);
                let most = parts
                    .map(|g| frames.get(&g).copied())
                    .try_fold(0, |most, frame| frame.map(|frame| most.max(frame)));
                let own = SUSPENDED + 8 * body.matches("let ").count() as u32;
                most.map(|most| frames.insert(*f, own + most)).is_none()
            });
            assert!(left.len() < before, "calls that are no cycle have an order");
        }
        frames
    }

    fn print_function(
        &self,
        out: &mut String,
        f: FuncId,
        text: &Text,
        texts: &HashMap<(FuncId, bool), Text>,
    ) {
        let func = &self.flow.hir.funcs[f];
        let ret = match &self.plan.funcs[f].ret {
            Some(Ret::Fixed(reprs)) => tuple(reprs.iter().map(|r| rust(*r))),
            _ => "usize".to_owned(),
        };
        let ret = if text.throws {
            format!("R<{ret}>")
        } else {
            ret
        };
        let (keyword, name) = if text.is_async {
            ("async fn", "a")
        } else {
            ("fn", "f")
        };
        writeln!(
            out,
            "/// {}:{}",
            self.flow.hir.chunks[func.chunk].shown.escape_debug(),
            func.line
        )
        .ok();
        // A small function that calls itself contains a copy of itself: half of its calls are none.
        let unrolls = !text.is_async && text.calls.contains(&f) && text.body.len() < UNROLLED;
        let weight = frame_weight(&text.body, unrolls);
        let tail_price =
            (1 + weight.saturating_sub(TAIL_BASE_WEIGHT) / FRAME_UNIT_WEIGHT).min(crate::rt::CALL);
        // A frame too large for the stack a call is given counts as several native frames (without distorting logical depth).
        let extra = (weight / FRAME_UNIT_WEIGHT).saturating_sub(crate::rt::CALL);
        for copy in 0..=usize::from(unrolls) {
            let (attribute, name) = match copy {
                1 => ("#[inline(always)]\n", "g"),
                _ if self.single.contains(&f) => ("#[inline(always)]\n", name),
                _ => ("", name),
            };
            let name = format!("{name}{f}");
            write!(out, "{attribute}{keyword} {name}(").ok();
            if text.is_async {
                out.push_str("cx: &Cx, ");
            } else if text.vm {
                out.push_str("vm: &mut Vm, ");
            }
            if text.depth {
                if text.is_async {
                    out.push_str("mut d: u64, ");
                } else {
                    out.push_str("d: u64, ");
                }
            }
            writeln!(out, "{}) -> {ret} {{", text.head).ok();
            if text.is_async {
                out.push_str("let mut cell = cx.cell();\nlet mut vm = cell.borrow_mut();\n");
            }
            let mut body = text.body.clone();
            let d_bind = if text.is_async { "" } else { "let " };
            if text.depth && extra > 0 {
                writeln!(out, "{d_bind}d = d.saturating_add(({extra}u64) << 32);").ok();
            }
            let adjusted = self.checks_depth(f)
                && copy == 0
                && (text.vm || text.is_async)
                && body.len() > STACK_BACKSTOP_MIN_BODY;
            if adjusted {
                writeln!(out, "{d_bind}d = vm.adjust_stack_depth(d);").ok();
            }
            if self.checks_depth(f) {
                let floor_check = if !adjusted && copy == 0 && (text.vm || text.is_async) {
                    " || vm.stack_below_floor()"
                } else {
                    ""
                };
                if self.has_xpcall && text.vm {
                    writeln!(
                        out,
                        "if (d as u32) > CALL_DEPTH || (d >> 32) as u32 > STACK_LIMIT{floor_check} {{ vm.note_err_depth(if (d as u32) > CALL_DEPTH {{ CALL_DEPTH as u64 }} else {{ d }}); return Err(Thrown); }}"
                    )
                    .ok();
                } else {
                    writeln!(
                        out,
                        "if (d as u32) > CALL_DEPTH || (d >> 32) as u32 > STACK_LIMIT{floor_check} {{ return Err(Thrown); }}"
                    )
                    .ok();
                }
            }
            if unrolls && copy == 0 {
                for kind in ["c", "t"] {
                    body = body.replace(
                        &format!("{MARK}{kind}{f}{END}"),
                        &format!("{MARK}{kind}{f},g{END}"),
                    );
                }
            }
            let statements: Vec<String> = body
                .split(CUT)
                .map(|part| {
                    let mut filled = String::new();
                    self.fill(&mut filled, part, text, texts, tail_price);
                    filled
                })
                .collect();
            let slots = || self.plan.globals.values().copied();
            let globals = slots().min().unwrap_or(0)..slots().max().map_or(0, |last| last + 1);
            let mut loops = loops::Loops::new(&name, &text.head, &statements, text.throws, globals);
            let statements: Vec<String> = statements
                .iter()
                .map(|statement| loops.rewrite(statement))
                .collect();
            let mut parts = loops.functions;
            if text.exits {
                out.push_str(exits::epoch(&body).unwrap_or_default());
            }
            if text.repeats || body.len() < self.longest() {
                statements
                    .iter()
                    .for_each(|statement| out.push_str(statement));
            } else {
                parts.push_str(&self.in_parts(out, &name, text, &statements));
            }
            out.push_str("}\n");
            out.push_str(&parts);
        }
        if self.has_entry(f) {
            self.print_entry(out, f, text, texts);
            if !text.is_async && !func.vararg && self.by_value.contains(&f) {
                self.print_quick(out, f, text, texts);
            }
        }
    }

    /// The names of a function's entries: on the stack, and in registers.
    fn entries(&self, f: FuncId) -> String {
        if !self.has_entry(f) || !self.flow.infos[f].reached {
            return "uncalled, spill".to_owned();
        }
        if !self.is_compiled(f) {
            return "evaluated, spill".to_owned();
        }
        match self.flow.hir.funcs[f].vararg || !self.by_value.contains(&f) {
            true => format!("e{f}, spill"),
            false => format!("e{f}, q{f}"),
        }
    }

    /// Calls the function with parameters `p0`, `p1`, ...: the result is `r`.
    /// `left` is what it gives where the function was left.
    fn call_typed(&self, body: &mut String, f: FuncId, text: &Text, left: &str) {
        let func = &self.flow.hir.funcs[f];
        let mut args = String::new();
        if self.needs_self(f) {
            args.push_str("me, ");
        }
        (0..func.params.len()).for_each(|i| _ = write!(args, "p{i}, "));
        if func.vararg {
            args.push_str("va, ");
        }
        body.push_str("let d = vm.depth_pack();\n");
        let note = self.has_xpcall && text.throws;
        if text.is_async {
            if note {
                body.push_str("let d0 = vm.resume_offset(d);\n");
            }
            body.push_str("drop(vm);\n");
        }
        let kind = if text.is_async { 'a' } else { 'c' };
        write!(
            body,
            "let r = {MARK}{kind}{f}{END}{args}){}",
            if text.is_async { ".await" } else { "" }
        )
        .ok();
        let exits = self.plan.funcs[f].exits && text.throws;
        if text.is_async {
            body.push_str(";\nlet mut cell = cx.cell();\nlet mut vm = cell.borrow_mut();\n");
            if note {
                body.push_str(
                    "let d = vm.sync_resumed_depth(d0);\nif r.is_err() { vm.note_err_depth(d + CALL as u64); }\n",
                );
            }
            if exits {
                writeln!(
                    body,
                    "let r = match r {{ Ok(r) => r, Err(e) => return {left} }};"
                )
                .ok();
            } else if text.throws {
                body.push_str("let r = r?;\n");
            }
        } else if exits {
            body.push_str(";\n");
            if note {
                writeln!(
                    body,
                    "let r = match r {{ Ok(r) => r, Err(e) => {{ vm.note_err_depth(d + CALL as u64); return {left}; }} }};"
                )
                .ok();
            } else {
                writeln!(
                    body,
                    "let r = match r {{ Ok(r) => r, Err(e) => return {left} }};"
                )
                .ok();
            }
        } else if text.throws {
            if note {
                body.push_str(".map_err(|e| vm.err_at_depth(e, d + CALL as u64))?;\n");
            } else {
                body.push_str("?;\n");
            }
        } else {
            body.push_str(";\n");
        }
    }

    /// The function as a value is called with few arguments, for its first result.
    fn print_quick(
        &self,
        out: &mut String,
        f: FuncId,
        text: &Text,
        texts: &HashMap<(FuncId, bool), Text>,
    ) {
        let mut body = String::new();
        for (i, &param) in self.flow.hir.funcs[f].params.iter().enumerate() {
            let raw = ["x", "y", "z"].get(i).copied().unwrap_or("NIL");
            writeln!(
                body,
                "let p{i} = {};",
                self.decode(raw, self.plan.vars[param].repr, &self.plan.vars[param].ty)
            )
            .ok();
        }
        self.call_typed(&mut body, f, text, "vm.gave_one(e)");
        let first = match &self.plan.funcs[f].ret {
            Some(Ret::Fixed(reprs)) => match &reprs[..] {
                [] => "NIL".to_owned(),
                [one] => self.encode("r", *one),
                [first, ..] => self.encode("r.0", *first),
            },
            _ => "vm.result(Args { base: vm.top, n: r }, r)".to_owned(),
        };
        writeln!(
            out,
            "fn q{f}(vm: &mut Vm, me: Value, x: Value, y: Value, z: Value, _: u32) -> R<Value> {{"
        )
        .ok();
        self.fill(out, &body, text, texts, 1);
        writeln!(out, "Ok({first})\n}}").ok();
    }

    /// The function as a value is called: arguments from the stack, results in their place.
    fn print_entry(
        &self,
        out: &mut String,
        f: FuncId,
        text: &Text,
        texts: &HashMap<(FuncId, bool), Text>,
    ) {
        let func = &self.flow.hir.funcs[f];
        let mut body = String::new();
        for (i, &param) in func.params.iter().enumerate() {
            let var = &self.plan.vars[param];
            let code = self.decode(&format!("vm.arg(a, {i})"), var.repr, &var.ty);
            writeln!(body, "let p{i} = {code};").ok();
        }
        let n = func.params.len();
        if func.vararg {
            writeln!(
                body,
                "let k = a.n.min({n});\nlet va = Args {{ base: a.base + k, n: a.n - k }};"
            )
            .ok();
        } else {
            body.push_str("vm.top = a.base;\n");
        }
        self.call_typed(&mut body, f, text, "vm.gave(e, a)");
        match &self.plan.funcs[f].ret {
            Some(Ret::Fixed(reprs)) => {
                let one = reprs.len() == 1;
                let values: Vec<String> = reprs
                    .iter()
                    .enumerate()
                    .map(|(i, repr)| {
                        self.encode(
                            &if one {
                                "r".to_owned()
                            } else {
                                format!("r.{i}")
                            },
                            *repr,
                        )
                    })
                    .collect();
                writeln!(body, "vm.ret(a, &[{}])", values.join(", ")).ok();
            }
            _ if func.vararg => body.push_str(
                "let from = vm.top;\nvm.stack.copy_within(from..from + r, a.base);\nOk(r)\n",
            ),
            _ => body.push_str("Ok(r)\n"),
        }
        if text.is_async {
            writeln!(out, "fn b{f}(cx: Cx, me: Value, a: Args) -> Body {{\nBox::pin(async move {{\nlet mut cell = cx.cell();\nlet mut vm = cell.borrow_mut();").ok();
            self.fill(out, &body, text, texts, 1);
            out.push_str("})\n}\n");
        } else {
            writeln!(
                out,
                "fn e{f}(vm: &mut Vm, me: Value, a: Args) -> R<usize> {{"
            )
            .ok();
            self.fill(out, &body, text, texts, 1);
            out.push_str("}\n");
        }
    }

    /// What the runtime is told of the program's places, to watch what strangers store there.
    fn watched(&mut self) -> String {
        let (flow, plan, looks) = (self.flow, self.plan, std::mem::take(&mut self.looks));
        for (f, info) in flow.infos.iter().enumerate() {
            if !info.reached {
                self.units[f] = self.lower(f).0;
            }
        }
        let units = std::mem::take(&mut self.units);
        let entered = self.entered.union(&self.by_value).copied().collect();
        let finalizers = std::mem::take(&mut self.finalizers);
        let mut minding = std::mem::take(&mut self.lingering);
        minding.extend(&plan.hasty);
        let minding: Vec<FuncId> = minding.into_iter().collect();
        let evaluated = self.evaluated.clone();
        let told = (&entered, &evaluated, &finalizers, &minding[..]);
        let facts = facts::told(flow, plan, &looks, told, &mut |name| self.key_value(name).0);
        let moded = match minding.is_empty() {
            true => Vec::new(),
            false => facts::moded_numbers(flow, plan),
        };
        let library = facts::library_numbers(plan);
        let promises: String = facts::promises(flow)
            .into_iter()
            .map(|(table, name, promise)| {
                let name = self.key_value(name.as_bytes());
                format!("(Value({:#x}), Value({:#x}), {promise}), ", table.0, name.0)
            })
            .collect();
        let entries = (0..flow.hir.funcs.len()).map(|f| format!("({}), ", self.entries(f)));
        format!(
            "static LOADING: dynamic::Loading = dynamic::Loading::new(&WATCHED);\nstatic WATCHED: facts::Watched = facts::Watched {{\nfacts: {},\nminding: {},\nmoded: &{moded:?},\nlibrary: &{library:?},\npromises: &[{promises}],\ncode: {},\ntexts: {},\nentries: &[{}],\n}};\n\n",
            bytes(&facts),
            !minding.is_empty(),
            bytes(&own::write_all(&units)),
            1 + self.strings.len(),
            entries.collect::<String>()
        )
    }

    /// A chunk a host or loaded code asks for by a name, as the runtime is told of it.
    fn chunk(&self, f: FuncId, name: &str) -> String {
        let own_chunk = &self.flow.hir.chunks[self.flow.hir.funcs[f].chunk];
        let text = own_chunk.digest;
        let compile_fuel = own_chunk.compile_fuel;
        let mut limits_code = String::new();
        for event in &own_chunk.limits {
            match *event {
                luagee_syntax::LimitEvent::StringLen { len, line } => {
                    write!(
                        limits_code,
                        "ChunkLimit::StringLen {{ len: {len}, line: {line} }}, "
                    )
                    .ok();
                }
                luagee_syntax::LimitEvent::SyntaxDepth { depth, line } => {
                    write!(
                        limits_code,
                        "ChunkLimit::SyntaxDepth {{ depth: {depth}, line: {line} }}, "
                    )
                    .ok();
                }
                luagee_syntax::LimitEvent::Upvalues {
                    count,
                    line,
                    defined,
                } => {
                    write!(
                        limits_code,
                        "ChunkLimit::Upvalues {{ count: {count}, line: {line}, defined: {defined} }}, "
                    )
                    .ok();
                }
            }
        }
        let entries = self.entries(f).replacen(", ", ", quick: ", 1);
        format!(
            "Chunk {{ name: {name:?}, text: {text:?}, entry: {entries}, proto: {f}, compile_fuel: {compile_fuel}, limits: &[{limits_code}] }},\n"
        )
    }

    fn print_program(&mut self, functions: &str, frames: &HashMap<FuncId, u32>) -> String {
        let (flow, plan) = (self.flow, self.plan);
        let mut out = String::from(
            "// Generated by luagee-aot. Do not edit.\n#![forbid(unsafe_code)]\n#![allow(warnings, clippy::all, clippy::pedantic, clippy::restriction)]\nuse luagee_aot_rt::rt::*;\nuse luagee_aot_rt::rt::async_rt::{self, Body, Cx};\nuse luagee_aot_rt::rt::pattern::{ByteSet, POSITION, Pattern, PatternError, Trial, balance, balance_bounded, find_byte};\n\n",
        );
        if self.options.fuel {
            out.push_str("const _: () = assert!(FUEL, \"a program that counts fuel needs the feature `fuel` of luagee_aot_rt\");\n\n");
        }
        if flow.loads_more() {
            out.push_str("const _: () = assert!(OPEN, \"a program that loads code at run time needs the feature `open` of luagee_aot_rt\");\n\n");
        }
        // Run-once functions exist from the start; only library globals the program changes need their first value.
        let (mut start, mut once) = (String::new(), String::new());
        for (f, func) in plan.funcs.iter().enumerate() {
            if let Some(index) = func.index {
                writeln!(once, "({index}, {}, {f}),", self.entries(f)).ok();
            }
        }
        let mut globals: Vec<_> = plan.globals.iter().collect();
        globals.sort_unstable();
        for (name, slot) in globals {
            if let Some(value) = seeded(name) {
                writeln!(start, "vm.s[{slot}] = Value({:#x});", value.0).ok();
            }
        }
        let shown = |f: FuncId| &flow.hir.chunks[flow.hir.funcs[f].chunk].shown;
        let chunks: String = flow
            .loadable()
            .into_iter()
            .map(|f| self.chunk(f, shown(f)))
            .collect();
        // Loaded code finds what was compiled with the program before it looks for a source.
        let files = flow.files.values().flatten().filter(|_| flow.loads_more());
        let files: BTreeSet<(&Name, FuncId)> = files.map(|(name, f)| (name, *f)).collect();
        let files: String = files
            .into_iter()
            .map(|(name, f)| self.chunk(f, &String::from_utf8_lossy(name)))
            .collect();
        let loading = match flow.loads_more() {
            true => "Some(&LOADING)",
            false => "None",
        };
        let limits = &self.options.limits;
        let loads = match flow.loads_more() {
            true => format!(
                ".with_module_size({}).with_scripts_size({}).with_module_count({})",
                limits.module_size, limits.scripts_size, limits.module_count
            ),
            false => String::new(),
        };
        // Its keys are the last constant strings: numbers of other texts come after them.
        let mut layouts = String::new();
        for layout in &plan.layouts {
            let keys: Vec<String> = layout
                .iter()
                .map(|k| k.as_ref().map_or("NIL".to_owned(), |k| self.key(k)))
                .collect();
            write!(layouts, "&[{}], ", keys.join(", ")).ok();
        }
        let mut orders = String::new();
        for order in &plan.orders {
            let slots: Vec<String> = order.iter().map(u16::to_string).collect();
            write!(orders, "&[{}], ", slots.join(", ")).ok();
        }
        let order_caps: Vec<String> = plan.order_caps.iter().map(u16::to_string).collect();
        let order_caps = order_caps.join(", ");
        // Texts are numbered after the strings, of which the facts name more.
        let watched = flow.loads_more().then(|| self.watched());
        let strings = self.strings.len();
        let exported = flow.exported();
        let mut protos = String::new();
        for (f, func) in flow.hir.funcs.iter().enumerate() {
            let twin = if flow.infos[f].reached && plan.funcs[f].twin && self.has_entry(f) {
                match self.is_compiled(f) {
                    true => format!("Some(b{f})"),
                    false => "Some(evaluated_suspendable)".to_owned(),
                }
            } else {
                "None".to_owned()
            };
            let source = self.texts(vec![Name::from(&flow.hir.chunks[func.chunk].source[..])]);
            let globals = match flow.has_own_globals(f) {
                true => "Own",
                false if self.has_own_globals(f) => "Environment",
                false => "Program",
            };
            writeln!(
                protos,
                "Proto {{ source: {}, line: {}, end_line: {}, resumable: {twin}, frame: {}, exported: {}, globals: Globals::{globals} }},",
                1 + strings + source,
                func.line,
                func.end_line,
                frames.get(&f).copied().unwrap_or(0),
                exported[f]
            )
            .ok();
        }
        let mut modules: Vec<String> = Vec::new();
        for (name, &f) in &flow.modules {
            if flow.infos[f].reached
                && (flow.by_value || flow.strangers.is_some() || flow.has_preload(name))
            {
                let index = match plan.funcs[f].index {
                    Some(index) => format!("Some({index})"),
                    None => "None".to_owned(),
                };
                let entries = self.entries(f).replacen(", ", ", quick: ", 1);
                let compile_fuel = flow.hir.chunks[flow.hir.funcs[f].chunk].compile_fuel;
                modules.push(format!(
                    "Module {{ name: {}, index: {index}, entry: {entries}, proto: {f}, compile_fuel: {compile_fuel} }}",
                    bytes(name)
                ));
            }
        }
        modules.sort_unstable();
        let texts: Vec<Name> = self.strings.iter().chain(&self.texts).cloned().collect();
        let mut end = 0;
        let ends: Vec<String> = texts
            .iter()
            .map(|text| (end += text.len(), end.to_string()).1)
            .collect();
        let string_gives: Vec<String> = flow.string_gives().into_iter().map(bytes).collect();
        writeln!(
            out,
            "pub static PROGRAM: Program = Program {{\nopen,\nmain: e{},\nmain_index: {},\nchunks: &[\n{chunks}],\ntraced: {},\nall_traced: {},\ncounts: {},\ntexts: Texts {{ bytes: {}, ends: &[0, {}] }},\nstrings: {},\nprotos: &[\n{protos}],\nlayouts: &[{layouts}],\norders: &[{orders}],\norder_caps: &[{order_caps}],\nglobal_layout: {},\nfirst_global: {},\ngives_globals: {},\nchanges_strings: {},\nstring_gives: &[{}],\nloading: {loading},\nfiles: &[\n{files}],\nmodules: &[{}],\nstatics: {},\nints: {},\ntables: {},\npinned_tables: {},\nfuncs: {},\npinned_funcs: {},\nonce: &[\n{once}],\nlimits: Limits::DEFAULT.with_memory({}).with_string_length({}).with_syntax_depth({}).with_function_upvalues({}).with_math_mode(MathMode::{:?}){loads},\n}};\n",
            flow.main,
            plan.funcs[flow.main].index.unwrap_or(0),
            self.traced() || flow.strangers.is_some(),
            self.traced(),
            self.options.fuel,
            bytes(&texts.concat()),
            ends.join(", "),
            self.strings.len(),
            plan.classes[super::flow::GLOBALS].number(),
            plan.globals.values().min().unwrap_or(&0),
            flow.gives_globals(),
            flow.changes_strings(),
            string_gives.join(", "),
            modules.join(", "),
            plan.statics,
            plan.ints,
            plan.tables.count,
            plan.tables.pinned,
            plan.objects.count,
            plan.objects.pinned,
            limits.memory,
            limits.string_length,
            flow.hir.limits.syntax_depth,
            flow.hir.limits.function_upvalues,
            limits.math_mode
        )
        .ok();
        out.push_str(&watched.unwrap_or_default());
        writeln!(out, "static S: [Site; {}] = [", self.sites.len()).ok();
        assert_eq!(strings, self.strings.len(), "all were known by then");
        let after = 1 + strings;
        for (chunk, line, names, count) in &self.sites {
            writeln!(
                out,
                "Site {{ chunk: {}, line: {line}, names: ({}, {count}) }},",
                after + chunk,
                after + names
            )
            .ok();
        }
        out.push_str("];\n\n");
        self.emit_exit_table(&mut out);
        for (i, data) in self.datas.iter().enumerate() {
            writeln!(
                out,
                "static D{i}: [Value; {}] = [{}];",
                data.len(),
                data.join(", ")
            )
            .ok();
        }
        self.patterns
            .iter()
            .for_each(|(_, code)| out.push_str(code));
        writeln!(out, "fn open(vm: &mut Vm) {{\n{start}}}\n").ok();
        out.push_str(functions);
        out
    }

    fn emit_exit_table(&self, out: &mut String) {
        if self.exit_tables.is_empty() {
            return;
        }
        out.push_str("static E: luagee_aot_rt::ExitTable = luagee_aot_rt::ExitTable {\nops: ");
        out.push_str(&bytes(&self.exit_tables.ops));
        out.push_str(",\nconsts: &[");
        for (i, bits) in self.exit_tables.final_consts.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write!(out, "Value({bits:#x})").ok();
        }
        out.push_str("],\n};\n\n");
    }

    /// Replaces the marks of a body, now that every function's needs are known.
    fn fill(
        &self,
        out: &mut String,
        body: &str,
        own: &Text,
        texts: &HashMap<(FuncId, bool), Text>,
        price: u32,
    ) {
        let mut rest = body;
        while let Some(at) = rest.find(MARK) {
            out.push_str(&rest[..at]);
            let end = at + rest[at..].find(END).expect("a mark is closed");
            let mark = &rest[at + 1..end];
            rest = &rest[end + 1..];
            let (kind, what) = mark.split_at(1);
            let (f, site) = what.split_once(',').unwrap_or((what, ""));
            let callee = |twin| texts.get(&(f.parse().unwrap_or(0), twin));
            match (
                kind,
                callee(matches!(kind, "a" | "A" | "w" | "W" | "R" | "E")),
            ) {
                // A call: name, state, depth. `t` / `A` are in tail position.
                ("c" | "t" | "a" | "A", Some(callee)) => {
                    write!(
                        out,
                        "{}{f}(",
                        if matches!(kind, "a" | "A") {
                            "a"
                        } else if site == "g" {
                            "g"
                        } else {
                            "f"
                        }
                    )
                    .ok();
                    if matches!(kind, "a" | "A") {
                        out.push_str("&cx, ");
                    } else if callee.vm {
                        out.push_str("&mut *vm, ");
                    }
                    if callee.depth {
                        if matches!(kind, "t" | "A") {
                            write!(out, "d + (({price}u64) << 32), ").ok()
                        } else {
                            write!(out, "d + (((CALL as u64) << 32) | CALL as u64), ").ok()
                        };
                    }
                }
                // How its result is taken. `Q` / `W` are in tail position.
                ("q" | "Q" | "w" | "W", Some(callee)) if callee.throws => {
                    let deep = self.checks_depth(f.parse().unwrap_or(0)) && own.vm;
                    let site = if callee.vm {
                        site
                    } else {
                        callee.recursion.as_deref().unwrap_or(site)
                    };
                    let needs_at = (callee.pending || deep) && !site.is_empty();
                    let note = self.has_xpcall && own.vm && own.depth;
                    let callee_d = if matches!(kind, "Q" | "W") {
                        "d"
                    } else {
                        "d + CALL as u64"
                    };
                    match (note, needs_at) {
                        (true, true) => {
                            _ = write!(
                                out,
                                ".map_err(|e| {{ vm.note_err_depth({callee_d}); vm.at(e, {site}) }})?"
                            )
                        }
                        (true, false) => {
                            _ = write!(out, ".map_err(|e| vm.err_at_depth(e, {callee_d}))?")
                        }
                        (false, true) => _ = write!(out, ".map_err(|e| vm.at(e, {site}))?"),
                        (false, false) => out.push('?'),
                    }
                }
                // Its error, if that is one it could not say the place of.
                (
                    "z",
                    Some(Text {
                        recursion: Some(site),
                        vm: false,
                        ..
                    }),
                ) => _ = writeln!(out, "let e = vm.at(e, {site});"),
                // or as a `Result`, whatever it is.
                ("r" | "R", Some(callee)) if !callee.throws => out.push_str("Ok::<_, Thrown>("),
                ("e" | "E", Some(callee)) if !callee.throws => out.push(')'),
                ("f", _) => out.push_str(&self.entries(f.parse().unwrap_or(0))),
                ("d", _) => {
                    _ = write!(
                        out,
                        "{}",
                        if own.is_async { crate::rt::CALL } else { price }
                    )
                }
                ("o", _) if own.throws => out.push_str("Ok("),
                ("k", _) if own.throws => out.push(')'),
                ("l", _) if own.framed => out.push_str("vm.top = fp;\n"),
                ("h", _) => out.push_str(if own.framed { "fp" } else { "usize::MAX" }),
                ("m", _) => out.push_str(", &mut epoch"),
                ("x", _) => {
                    let (start, end) = self.exit_tables.range(f.parse().unwrap_or(0));
                    _ = write!(out, "{start}, {end}");
                }
                ("C", _) if own.slots > 0 || own.vararg => {
                    let mut parts = Vec::new();
                    if own.slots > 0 {
                        parts.push(format!("vm.stack[fp..fp + {}].fill(NIL);", own.slots));
                    }
                    if own.vararg {
                        parts.push("vm.stack[va.base..va.base + va.n].fill(NIL);".to_owned());
                    }
                    let clear = parts.join(" ");
                    if what.is_empty() {
                        writeln!(out, "{clear}").ok();
                    } else {
                        writeln!(out, "if vm.releases_tail({what}) {{ {clear} }}").ok();
                    }
                }
                _ => {}
            }
        }
        out.push_str(rest);
    }
}

fn rust(repr: Repr) -> &'static str {
    match repr {
        Repr::Int => "i64",
        Repr::Float => "f64",
        Repr::Bool => "bool",
        Repr::Value => "Value",
    }
}

fn zero(repr: Repr) -> &'static str {
    match repr {
        Repr::Int => "0",
        Repr::Float => "0.0",
        Repr::Bool => "false",
        Repr::Value => "NIL",
    }
}

fn tuple<'a>(items: impl ExactSizeIterator<Item = &'a str>) -> String {
    let one = items.len() == 1;
    let items: Vec<&str> = items.collect();
    if one {
        items[0].to_owned()
    } else {
        format!("({})", items.join(", "))
    }
}

fn literal(value: Value, repr: Repr) -> String {
    match repr {
        Repr::Int if value.is_num() => negative(format!("{}_i64", value.f() as i64)),
        Repr::Float if value.is_num() => {
            let n = value.f();
            if n.is_nan() {
                "f64::NAN".to_owned()
            } else if n.is_infinite() {
                if n > 0.0 {
                    "f64::INFINITY".to_owned()
                } else {
                    "f64::NEG_INFINITY".to_owned()
                }
            } else {
                negative(format!("{n:?}_f64"))
            }
        }
        Repr::Bool => (value == crate::rt::TRUE).to_string(),
        Repr::Int | Repr::Float => zero(repr).to_owned(),
        Repr::Value => match value {
            crate::rt::NIL => "NIL".to_owned(),
            crate::rt::TRUE => "TRUE".to_owned(),
            crate::rt::FALSE => "FALSE".to_owned(),
            _ => format!("Value({:#x})", value.0),
        },
    }
}

/// Negative literals are written in parentheses: `-1.abs()` is not `(-1).abs()`.
fn negative(literal: String) -> String {
    if literal.starts_with('-') {
        format!("({literal})")
    } else {
        literal
    }
}

/// The functions of a program in files of their own if there are several, and what names those.
fn in_files(mut shards: Vec<String>, name: Option<&str>) -> (String, Vec<(String, String)>) {
    let Some(name) = name.filter(|_| shards.len() > 1) else {
        return (shards.pop().unwrap_or_default(), Vec::new());
    };
    let (mut named, mut files) = (String::new(), Vec::new());
    for (i, shard) in shards.into_iter().enumerate() {
        let file = format!("{name}_{i}.rs");
        writeln!(named, "#[path = {file:?}]\nmod s{i};\nuse s{i}::*;").ok();
        let mut text = String::from("use super::*;\n");
        for line in shard.split_inclusive('\n') {
            if line.starts_with("fn ") || line.starts_with("async fn ") {
                text.push_str("pub(super) ");
            }
            text.push_str(line);
        }
        files.push((file, text));
    }
    (named, files)
}

fn bytes(s: &[u8]) -> String {
    format!("b\"{}\"", s.escape_ascii())
}

/// Joins emitted expressions with trailing commas (for Rust tuple/slice syntax).
fn comma_trail(codes: &[String]) -> String {
    codes.iter().map(|code| format!("{code}, ")).collect()
}

/// Formats dropping `vm`, awaiting or invoking a suspended call, re-borrowing `vm`, and optionally syncing `d`.
fn suspended(trust: &str, end: &str, call: &str, d0: Option<&str>) -> String {
    match d0 {
        Some(d0) => format!(
            "let {d0} = vm.resume_offset(d);\n{trust}drop(vm);\nlet r = {call};\n{REBORROW_VM}\nd = vm.sync_resumed_depth({d0});\n{end}"
        ),
        None => format!("{trust}drop(vm);\nlet r = {call};\n{REBORROW_VM}\n{end}"),
    }
}

/// Whether comparing values of types `a` and `b` may compare two non-interned strings (which costs fuel).
fn may_be_long_str_eq(a: &Ty, b: &Ty) -> bool {
    let short = |t: &Ty| {
        t.strings()
            .is_some_and(|all| all.iter().all(|s| s.len() <= crate::rt::INTERNED))
    };
    a.has(STR) && b.has(STR) && !short(a) && !short(b)
}

/// Whether the program can ever push `c_depth` recursively (so inlined leaf builtins must check `MAX_C_DEPTH`).
fn can_nest_c_depth(flow: &Flow<'_>) -> bool {
    if flow.loads_more() || flow.outside.is_some() || !flow.bodies.is_empty() {
        return true;
    }
    let has_tostring_meta = flow
        .classes
        .iter()
        .any(|c| c.dynamic || c.fields.iter().any(|(name, _)| &name[..] == b"__tostring"));
    let is_reentering = |f: u32| {
        let Some(index) = f.checked_sub(ty::BUILTIN) else {
            return false;
        };
        match lib::describe(Value::func(index)) {
            Some((
                "_G",
                "xpcall" | "require" | "load" | "loadstring" | "dofile" | "module" | "newproxy"
                | "collectgarbage",
            ))
            | Some(("coroutine", "create" | "wrap" | "resume"))
            | Some(("", "wrap")) => true,
            Some(("_G", "print"))
            | Some(("string", "format"))
            | Some(("string.buffer", "put" | "putf")) => has_tostring_meta,
            _ => false,
        }
    };
    flow.types
        .iter()
        .chain(flow.callees.values())
        .any(|t| t.functions().iter().copied().any(is_reentering))
}

/// Whether this program may invoke `xpcall` (so throwing functions track exact error-raise call depth).
fn has_xpcall(flow: &Flow<'_>) -> bool {
    if flow.loads_more() || flow.outside.is_some() {
        return true;
    }
    let Some(xpcall) = lib::function("_G", "xpcall") else {
        return false;
    };
    let target = ty::BUILTIN + xpcall.at() as u32;
    flow.types
        .iter()
        .chain(flow.callees.values())
        .any(|t| t.functions().contains(&target))
}

/// Estimates the unoptimized native stack frame weight of a generated function body: counts explicit
/// `let` bindings, plain non-`let` statement terminators (`;` divided by 2), inline slice literals
/// (`&[`) and their elements, and table/closure constructors, doubled when an `#[inline(always)]`
/// self-copy is unrolled into the frame. Cold deoptimization-exit lines (`vm.leave_*` / `vm.leaves`)
/// and zero-slot runtime bookkeeping (`vm.stack[...]`, `vm.top =`, `vm.set_depth`, `vm.burn`,
/// `vm.trace_here`, `vm.check_c_depth`) are excluded so multi-module, open-mode, and
/// left-everywhere builds retain tail-call depth parity with closed builds.
fn frame_weight(body: &str, unrolls: bool) -> u32 {
    let mut lets = 0u32;
    let mut semis = 0u32;
    let mut slices = 0u32;
    let mut slice_elems = 0u32;
    let mut allocs = 0u32;
    for line in body.lines() {
        if line.contains(exits::ASKS)
            || line.contains("vm.leave_")
            || line.contains("vm.hand_over")
            || line.starts_with("let given: R<Args> = ")
            || line.starts_with("let given = ")
            || line.starts_with("vm.trace_given(")
            || line.starts_with("r }")
            || line.starts_with("vm.set_depth(")
            || line.starts_with("vm.set_tail_depth(")
            || line.starts_with("vm.stack[")
            || line.starts_with("vm.top = ")
            || line.starts_with("vm.trace_here(")
            || line.starts_with("vm.burn(")
            || line.starts_with("vm.check_c_depth(")
        {
            continue;
        }
        let line_lets = line
            .matches("let ")
            .count()
            .saturating_sub(line.matches("{ let r = ").count());
        let line_semis = line.matches(';').count().saturating_sub(line_lets);
        lets = lets.saturating_add(line_lets as u32);
        semis = semis.saturating_add(line_semis as u32);
        slices = slices.saturating_add(line.matches("&[").count() as u32);
        let mut rest = line;
        while let Some(at) = rest.find("&[") {
            rest = &rest[at + 2..];
            if let Some(end) = rest.find(']') {
                slice_elems = slice_elems.saturating_add(rest[..end].matches(',').count() as u32);
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }
        allocs = allocs.saturating_add(
            (line.matches("new_table(").count()
                + line.matches("make_table(").count()
                + line.matches("table_of(").count()
                + line.matches("table_in(").count()
                + line.matches("table_with(").count()
                + line.matches("new_func(").count()) as u32,
        );
    }
    let raw = lets
        .saturating_add(semis / 2)
        .saturating_add(slices)
        .saturating_add(slice_elems)
        .saturating_add(allocs.saturating_mul(4));
    if unrolls { raw.saturating_mul(2) } else { raw }
}

/// The value a library global has before the program runs.
fn seeded(name: &[u8]) -> Option<Value> {
    let name = std::str::from_utf8(name).ok()?;
    match name {
        "_G" => Some(crate::rt::GLOBALS),
        _ => lib::function("_G", name).or_else(|| lib::library(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Folders, Source, compile};
    use super::*;

    #[test]
    fn functions_go_to_files_only_if_there_are_several_and_a_name_for_them() {
        let shard = |f: u32| format!("/// main:1\nfn f{f}() {{\n}}\nasync fn a{f}() {{\n}}\n");
        assert_eq!(
            in_files(vec![shard(1)], Some("pack")),
            (shard(1), Vec::new())
        );
        assert_eq!(in_files(vec![shard(1)], None), (shard(1), Vec::new()));
        let (named, files) = in_files(vec![shard(1), shard(2)], Some("pack"));
        assert_eq!(
            named,
            "#[path = \"pack_0.rs\"]\nmod s0;\nuse s0::*;\n#[path = \"pack_1.rs\"]\nmod s1;\nuse s1::*;\n"
        );
        assert_eq!(files[1].0, "pack_1.rs");
        assert_eq!(
            files[1].1,
            "use super::*;\n/// main:1\npub(super) fn f2() {\n}\npub(super) async fn a2() {\n}\n"
        );
    }

    #[test]
    fn small_program_with_files_option_is_byte_identical_to_default() {
        let source = Source {
            name: b"@small.lua".to_vec(),
            text: b"local function add(a, b) return a + b end\nprint(add(2, 3))\n".to_vec(),
        };
        let plain =
            compile(&source, &mut Folders::default(), &Options::default()).expect("compile plain");
        let named = compile(
            &source,
            &mut Folders::default(),
            &Options {
                files: Some("small".to_owned()),
                ..Options::default()
            },
        )
        .expect("compile named");
        assert!(plain.files.is_empty());
        assert!(named.files.is_empty());
        assert_eq!(plain.text, named.text);
    }
}
