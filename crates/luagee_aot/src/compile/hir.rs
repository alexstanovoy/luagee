//! The program with its names resolved: what the analysis reads and the emitter prints.
//!
//! Every local is a [`Var`] of its own, every expression has a number that the analysis hangs its type on. An
//! assignment in the block that declared its local, before any closure captured it, makes a new variable: `x = x or 0`
//! gives the code after it an `x` that is never nil.

use std::rc::Rc;

use super::map::HashSet;
use luagee_core::{Limits, chunk_id};
use luagee_syntax::fuel::{
    BlockPlan, FuelAnalyzer, expr_cost, function_entry_burn, numeric_for_body_burn,
    repeat_body_burn, while_header_burn,
};
use luagee_syntax::{self as ast, CheckError, ExprKind, FunctionBody, Statement, parse_and_check};
pub use luagee_syntax::{BinOp, UnOp};

pub type Name = Rc<[u8]>;
pub type VarId = usize;
pub type FuncId = usize;

#[derive(Debug)]
pub struct Var {
    pub name: Name,
    pub func: FuncId,
    /// An inner function uses it.
    pub captured: bool,
    /// Assignments besides its declaration.
    pub writes: u32,
    /// Declared inside a loop of its function: one instance per iteration.
    pub in_loop: bool,
    /// Declared without a value, for closures to see it assigned later (`local f; function f() ... end`).
    pub starts_nil: bool,
    /// The variable whose assignment made this one: it is gone from here on.
    pub replaces: Option<VarId>,
}

#[derive(Debug)]
pub struct Func {
    pub chunk: usize,
    pub parent: Option<FuncId>,
    pub params: Vec<VarId>,
    pub vararg: bool,
    pub body: Rc<Block>,
    /// 0 for a chunk's own function.
    pub line: u32,
    pub end_line: u32,
    /// The function's expression is evaluated inside a loop of its parent.
    pub in_loop: bool,
    /// The variables of enclosing functions it or its inner functions use.
    pub captures: Vec<VarId>,
    /// The variable a `local function` binds, which its own body may name.
    pub own_name: Option<VarId>,
}

#[derive(Debug, Default)]
pub struct Block {
    pub statements: Vec<Stat>,
}

#[derive(Debug)]
pub enum Stat {
    Call(Expr),
    Local {
        vars: Vec<VarId>,
        values: Vec<Expr>,
    },
    /// Targets are evaluated first, then values; the stores go right to left.
    Assign {
        targets: Vec<Expr>,
        values: Vec<Expr>,
        line: u32,
    },
    Do(Block),
    /// Every loop has a number, taken after its body's: the place where it goes back.
    While {
        condition: Expr,
        body: Block,
        header_fuel: u32,
        id: usize,
    },
    Repeat {
        body: Block,
        condition: Expr,
        cond_fuel: u32,
        id: usize,
    },
    If {
        /// `(condition, body, else_diff)`: `then_diff` is prepended inside `body`; `else_diff` is burned on entering
        /// the else-branch of this arm.
        arms: Vec<(Expr, Block, u32)>,
        otherwise: Option<Block>,
    },
    NumericFor {
        var: VarId,
        /// Start, limit, step.
        range: Vec<Expr>,
        body: Block,
        line: u32,
        id: usize,
    },
    GenericFor {
        vars: Vec<VarId>,
        values: Vec<Expr>,
        body: Block,
        line: u32,
        /// Numbers the iterator, as an expression.
        step: usize,
        id: usize,
    },
    Return(Vec<Expr>, u32),
    Break,
    Goto(usize),
    /// A label, and the number of the loop that what follows it in its block is when a later statement jumps back to it.
    Label {
        label: usize,
        id: usize,
    },
    /// Canonical AST-segment static fuel charge (Model A+).
    Burn(u32),
}

#[derive(Debug)]
pub struct Expr {
    pub id: usize,
    pub line: u32,
    pub kind: Kind,
}

#[derive(Debug)]
pub enum Kind {
    Nil,
    Bool(bool),
    Num(f64),
    Str(Name),
    Dots,
    Func(FuncId),
    Table(Vec<Field>),
    Var(VarId),
    Global(Name),
    Index(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Method(Box<Expr>, Name, Vec<Expr>),
    /// Arithmetic and comparison.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>, u32),
    Or(Box<Expr>, Box<Expr>, u32),
    Concat(Vec<Expr>),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Len(Box<Expr>),
    /// Cuts a call or `...` to one value.
    One(Box<Expr>),
}

#[derive(Debug)]
pub enum Field {
    Item(Expr),
    Keyed(Expr, Expr),
}

impl Expr {
    /// Whether it can give any number of values.
    pub fn is_multi(&self) -> bool {
        matches!(self.kind, Kind::Call(..) | Kind::Method(..) | Kind::Dots)
    }

    /// Calls `f` with each expression directly inside this one.
    pub fn children<'a>(&'a self, f: &mut impl FnMut(&'a Expr)) {
        match &self.kind {
            Kind::Nil
            | Kind::Bool(_)
            | Kind::Num(_)
            | Kind::Str(_)
            | Kind::Dots
            | Kind::Func(_)
            | Kind::Var(_)
            | Kind::Global(_) => {}
            Kind::Table(fields) => fields.iter().for_each(|field| match field {
                Field::Item(value) => f(value),
                Field::Keyed(key, value) => {
                    f(key);
                    f(value);
                }
            }),
            Kind::Index(a, b) | Kind::Binary(_, a, b) | Kind::And(a, b, _) | Kind::Or(a, b, _) => {
                f(a);
                f(b);
            }
            Kind::Call(callee, args) | Kind::Method(callee, _, args) => {
                f(callee);
                args.iter().for_each(f);
            }
            Kind::Concat(parts) => parts.iter().for_each(f),
            Kind::Not(a) | Kind::Neg(a) | Kind::Len(a) | Kind::One(a) => f(a),
        }
    }
}

impl Expr {
    /// The expression with a number: this one or one inside it.
    fn find(&self, id: usize) -> Option<&Expr> {
        let mut found = (self.id == id).then_some(self);
        self.children(&mut |child| found = found.or_else(|| child.find(id)));
        found
    }
}

impl Block {
    /// The loop that begins at statement `i`: its number, when that is a label a later statement jumps back to.
    pub fn loop_at(&self, i: usize) -> Option<usize> {
        match self.statements[i] {
            Stat::Label { label, id } => self.statements[i + 1..]
                .iter()
                .any(|s| s.jumps_to(label))
                .then_some(id),
            _ => None,
        }
    }

    /// Whether an expression of the block has one of some numbers, or a loop's iterator does.
    pub fn has_any(&self, ids: &HashSet<usize>) -> bool {
        self.statements.iter().any(|s| s.has_any(ids))
    }

    /// The expression of the block with a number.
    pub fn find(&self, id: usize) -> Option<&Expr> {
        let mut found = None;
        for statement in &self.statements {
            statement.parts(&mut |part| {
                found = found.or_else(|| match part {
                    Part::Expr(e) => e.find(id),
                    Part::Block(block) => block.find(id),
                });
            });
        }
        found
    }
}

/// An expression or block directly in a statement.
pub enum Part<'a> {
    Expr(&'a Expr),
    Block(&'a Block),
}

impl Stat {
    pub fn is_loop(&self) -> bool {
        matches!(
            self,
            Stat::While { .. }
                | Stat::Repeat { .. }
                | Stat::NumericFor { .. }
                | Stat::GenericFor { .. }
        )
    }

    /// Whether an expression of the statement has one of some numbers, or a loop's iterator does.
    pub fn has_any(&self, ids: &HashSet<usize>) -> bool {
        fn expr(e: &Expr, ids: &HashSet<usize>) -> bool {
            let mut found = ids.contains(&e.id);
            e.children(&mut |child| found = found || expr(child, ids));
            found
        }
        let mut found = matches!(self, Stat::GenericFor { step, .. } if ids.contains(step));
        self.parts(&mut |part| {
            found = found
                || match part {
                    Part::Expr(e) => expr(e, ids),
                    Part::Block(block) => block.has_any(ids),
                };
        });
        found
    }

    pub fn jumps_to(&self, label: usize) -> bool {
        let mut found = matches!(self, Stat::Goto(l) if *l == label);
        self.blocks(&mut |block| found |= block.statements.iter().any(|s| s.jumps_to(label)));
        found
    }

    /// Calls `f` with each part of the statement, in the order they are written.
    pub fn parts<'a>(&'a self, f: &mut dyn FnMut(Part<'a>)) {
        match self {
            Stat::Call(e) => f(Part::Expr(e)),
            Stat::Local { values, .. } | Stat::Return(values, _) => {
                values.iter().for_each(|e| f(Part::Expr(e)));
            }
            Stat::Assign {
                targets, values, ..
            } => {
                targets.iter().chain(values).for_each(|e| f(Part::Expr(e)));
            }
            Stat::Do(body) => f(Part::Block(body)),
            Stat::While {
                condition, body, ..
            } => {
                f(Part::Expr(condition));
                f(Part::Block(body));
            }
            Stat::Repeat {
                body, condition, ..
            } => {
                f(Part::Block(body));
                f(Part::Expr(condition));
            }
            Stat::If { arms, otherwise } => {
                for (condition, body, _) in arms {
                    f(Part::Expr(condition));
                    f(Part::Block(body));
                }
                otherwise.iter().for_each(|b| f(Part::Block(b)));
            }
            Stat::NumericFor {
                range: values,
                body,
                ..
            }
            | Stat::GenericFor { values, body, .. } => {
                values.iter().for_each(|e| f(Part::Expr(e)));
                f(Part::Block(body));
            }
            Stat::Break | Stat::Goto(_) | Stat::Label { .. } | Stat::Burn(_) => {}
        }
    }

    /// Adds the variables that go out of scope with the statement: those of its blocks.
    pub fn declared(&self, vars: &mut Vec<VarId>) {
        match self {
            Stat::NumericFor { var, .. } => vars.push(*var),
            Stat::GenericFor { vars: own, .. } => vars.extend(own),
            _ => {}
        }
        self.blocks(&mut |block| {
            for statement in &block.statements {
                if let Stat::Local { vars: own, .. } = statement {
                    vars.extend(own);
                }
                statement.declared(vars);
            }
        });
    }

    /// Calls `f` with each block directly in the statement.
    pub fn blocks<'a>(&'a self, f: &mut dyn FnMut(&'a Block)) {
        self.parts(&mut |part| {
            if let Part::Block(block) = part {
                f(block);
            }
        });
    }
}

/// A chunk's names: as given (`@file`), and as positions print it.
#[derive(Debug)]
pub struct Chunk {
    pub source: Name,
    pub shown: String,
    /// Tells its text from others'.
    pub fingerprint: u64,
    /// Canonical load + parse fuel for compiling this source at runtime.
    pub compile_fuel: u64,
    /// Peak upvalues captured by any function in this chunk.
    pub max_upvalues: u8,
    /// Start line of the first function in this chunk reaching `max_upvalues`.
    pub upvalues_line: u32,
    /// Peak parser nesting depth reached by this chunk.
    pub max_syntax_depth: u32,
    /// Peak identifier or string literal byte length in this chunk.
    pub max_string: usize,
}

#[derive(Debug, Default)]
pub struct Hir {
    pub chunks: Vec<Chunk>,
    pub funcs: Vec<Func>,
    pub vars: Vec<Var>,
    /// How many expression numbers are taken.
    pub exprs: usize,
    pub labels: usize,
    /// What the interpreter accepts of a source.
    pub limits: Limits,
}

impl Hir {
    /// Adds a chunk parsed and validated once via `luagee_syntax`; its function is returned.
    pub fn add_chunk(&mut self, source: &[u8], name: &[u8]) -> Result<FuncId, String> {
        let limits = self.limits;
        let shown = chunk_id(name);
        let mut fuel = luagee_core::Fuel {
            left: u64::MAX,
            limit: luagee_core::Limit::FuelPerCall,
        };
        let tree = match parse_and_check(source, &limits, &mut fuel) {
            Ok(tree) => tree,
            Err(CheckError::Limit(limit)) => return Err(limit.to_string()),
            Err(CheckError::StackOverflow) => return Err("stack overflow".to_owned()),
            Err(err) => {
                let (_, message) = err
                    .format_for_chunk(&shown)
                    .expect("non-limit error formats for chunk");
                return Err(message);
            }
        };
        let parse_fuel = u64::MAX - fuel.left;
        let compile_fuel =
            luagee_core::fuel::base_load_source(source.len()).saturating_add(parse_fuel);
        let max_syntax_depth = tree.max_depth;
        let max_string = tree.max_string;
        let chunk_idx = self.chunks.len();
        self.chunks.push(Chunk {
            source: name.into(),
            shown,
            fingerprint: crate::rt::fingerprint(source),
            compile_fuel,
            max_upvalues: 0,
            upvalues_line: 0,
            max_syntax_depth,
            max_string,
        });
        let body = FunctionBody {
            params: Vec::new(),
            vararg: true,
            body: tree.block,
            line: 0,
            end_line: tree.end_line,
        };
        let fuel = FuelAnalyzer::for_chunk(&body.body, &tree.captured);
        let mut lower = Lower {
            chunk: chunk_idx,
            hir: self,
            functions: Vec::new(),
            fuel,
        };
        let f = lower.function(&body, None);
        let mut max_upvalues = 0u8;
        let mut upvalues_line = 0u32;
        for func in &self.funcs[f..] {
            let count = u8::try_from(func.captures.len()).unwrap_or(u8::MAX);
            if count > max_upvalues {
                max_upvalues = count;
                upvalues_line = func.line;
            }
        }
        self.chunks[chunk_idx].max_upvalues = max_upvalues;
        self.chunks[chunk_idx].upvalues_line = upvalues_line;
        for var in &mut self.vars {
            var.starts_nil &= var.captured && var.writes > 0;
        }
        Ok(f)
    }
}

impl Hir {
    /// Adds `function(f, ...) return f(...) end`.
    pub fn add_caller(&mut self) -> (FuncId, usize) {
        let (id, param, call) = (self.funcs.len(), self.vars.len(), self.exprs);
        self.exprs += 3;
        let expr = |id, kind| Expr { id, line: 0, kind };
        let kind = Kind::Call(
            Box::new(expr(call + 1, Kind::Var(param))),
            vec![expr(call + 2, Kind::Dots)],
        );
        self.vars.push(Var {
            name: Name::from(&b"f"[..]),
            func: id,
            captured: false,
            writes: 0,
            in_loop: false,
            starts_nil: false,
            replaces: None,
        });
        self.funcs.push(Func {
            chunk: 0,
            parent: None,
            params: vec![param],
            vararg: true,
            body: Rc::new(Block {
                statements: vec![Stat::Return(vec![expr(call, kind)], 0)],
            }),
            line: 0,
            end_line: 0,
            in_loop: false,
            captures: Vec::new(),
            own_name: None,
        });
        (id, call)
    }
}

/// A block being lowered: the names declared in it so far, and its labels.
struct Scope {
    names: Vec<(Name, VarId)>,
    labels: Vec<(Name, usize)>,
    /// A label in this block can be jumped back to: its variables keep one identity.
    has_labels: bool,
}

struct Function {
    id: FuncId,
    scopes: Vec<Scope>,
    loops: u32,
    captures: Vec<VarId>,
}

struct Lower<'a> {
    hir: &'a mut Hir,
    chunk: usize,
    functions: Vec<Function>,
    fuel: FuelAnalyzer,
}

impl Lower<'_> {
    fn function(&mut self, f: &FunctionBody, own_name: Option<VarId>) -> FuncId {
        let id = self.hir.funcs.len();
        let parent = self.functions.last();
        self.hir.funcs.push(Func {
            chunk: self.chunk,
            parent: parent.map(|p| p.id),
            params: Vec::new(),
            vararg: f.vararg,
            body: Rc::default(),
            line: f.line,
            end_line: f.end_line,
            in_loop: parent.is_some_and(|p| p.loops > 0),
            captures: Vec::new(),
            own_name,
        });
        self.functions.push(Function {
            id,
            scopes: Vec::new(),
            loops: 0,
            captures: Vec::new(),
        });
        self.open(&f.body);
        let params: Vec<VarId> = f.params.iter().map(|name| self.declare(name)).collect();
        let plan = self.fuel.block_plan(&f.body);
        let entry = function_entry_burn(params.len(), plan.entry_weight);
        let body = self.statements_with_plan(&f.body, &plan, entry);
        let function = self.functions.pop().expect("pushed above");
        for &var in &function.captures {
            if self.hir.vars[var].func != self.current() {
                self.capture(var);
            }
        }
        let func = &mut self.hir.funcs[id];
        (func.params, func.body, func.captures) = (params, Rc::new(body), function.captures);
        id
    }

    /// The function being lowered (any value once the outermost one is done: it captures nothing).
    fn current(&self) -> FuncId {
        self.functions.last().map_or(0, |f| f.id)
    }

    fn capture(&mut self, var: VarId) {
        if let Some(function) = self.functions.last_mut()
            && !function.captures.contains(&var)
        {
            function.captures.push(var);
        }
    }

    fn top(&mut self) -> &mut Function {
        self.functions
            .last_mut()
            .expect("a function is being lowered")
    }

    fn open(&mut self, block: &ast::Block) {
        let mut labels = Vec::new();
        for statement in &block.statements {
            if let Statement::Label { name, .. } = statement {
                labels.push((Name::from(&name[..]), self.hir.labels));
                self.hir.labels += 1;
            }
        }
        self.top().scopes.push(Scope {
            names: Vec::new(),
            has_labels: !labels.is_empty(),
            labels,
        });
    }

    fn declare(&mut self, name: &[u8]) -> VarId {
        let var = self.hir.vars.len();
        let function = self.top();
        let (func, in_loop) = (function.id, function.loops > 0);
        self.hir.vars.push(Var {
            name: name.into(),
            func,
            captured: false,
            writes: 0,
            in_loop,
            starts_nil: false,
            replaces: None,
        });
        self.bind(name, var);
        var
    }

    fn bind(&mut self, name: &[u8], var: VarId) {
        let scope = self.top().scopes.last_mut().expect("an open scope");
        scope.names.push((name.into(), var));
    }

    fn resolve(&mut self, name: &[u8]) -> Option<VarId> {
        let found = self.functions.iter().rev().find_map(|f| {
            let mut names = f.scopes.iter().rev().flat_map(|s| s.names.iter().rev());
            names.find(|(n, _)| &n[..] == name).map(|(_, var)| *var)
        })?;
        if self.hir.vars[found].func != self.current() {
            self.hir.vars[found].captured = true;
            self.capture(found);
        }
        Some(found)
    }

    fn block_with_plan(&mut self, block: &ast::Block, plan: &BlockPlan, entry_burn: u32) -> Block {
        self.open(block);
        let lowered = self.statements_with_plan(block, plan, entry_burn);
        self.top().scopes.pop();
        lowered
    }

    /// The statements of the block whose scope is open, inserting canonical AST-segment `Stat::Burn`s.
    fn statements_with_plan(
        &mut self,
        block: &ast::Block,
        plan: &BlockPlan,
        entry_burn: u32,
    ) -> Block {
        let mut statements = Vec::new();
        if entry_burn > 0 {
            statements.push(Stat::Burn(entry_burn));
        }
        let loops = self.top().loops;
        for (i, statement) in block.statements.iter().enumerate() {
            let before = plan.before_stmt[i];
            if before > 0 {
                statements.push(Stat::Burn(before));
            }
            let lowered = self.statement(statement);
            // What follows a label may run again and again.
            self.top().loops += u32::from(matches!(lowered, Stat::Label { .. }));
            statements.push(lowered);
        }
        if let Some((values, line)) = &block.ret {
            if plan.before_ret > 0 {
                statements.push(Stat::Burn(plan.before_ret));
            }
            let values = self.exprs(values);
            statements.push(Stat::Return(values, *line));
        }
        self.top().loops = loops;
        // Such a loop ends with the block.
        for statement in &mut statements {
            if let Stat::Label { id, .. } = statement {
                *id = self.number();
            }
        }
        Block { statements }
    }

    fn in_loop<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.top().loops += 1;
        let result = f(self);
        self.top().loops -= 1;
        result
    }

    fn statement(&mut self, statement: &Statement) -> Stat {
        match statement {
            Statement::Call(call) => Stat::Call(self.expr(call)),
            Statement::Local { names, values, .. } => {
                let values = self.exprs(values);
                let vars: Vec<VarId> = names.iter().map(|name| self.declare(name)).collect();
                if values.is_empty() {
                    vars.iter()
                        .for_each(|var| self.hir.vars[*var].starts_nil = true);
                }
                Stat::Local { vars, values }
            }
            Statement::Assign {
                targets,
                values,
                line,
            } => self.assign(targets, values, *line),
            Statement::Do(body) => {
                let plan = self.fuel.block_plan(body);
                Stat::Do(self.block_with_plan(body, &plan, plan.entry_weight))
            }
            Statement::While { condition, body } => self.in_loop(|l| {
                let header_fuel = while_header_burn(condition);
                let plan = l.fuel.block_plan(body);
                Stat::While {
                    condition: l.expr(condition),
                    body: l.block_with_plan(body, &plan, plan.entry_weight),
                    header_fuel,
                    id: l.number(),
                }
            }),
            Statement::Repeat { body, condition } => self.in_loop(|l| {
                l.open(body);
                let plan = l.fuel.block_plan(body);
                let entry = repeat_body_burn(plan.entry_weight);
                let lowered = l.statements_with_plan(body, &plan, entry);
                let cond_fuel = expr_cost(condition);
                let condition = l.expr(condition);
                l.top().scopes.pop();
                Stat::Repeat {
                    body: lowered,
                    condition,
                    cond_fuel,
                    id: l.number(),
                }
            }),
            Statement::If { arms, otherwise } => {
                let if_plan = self.fuel.if_plan(arms, otherwise.as_ref());
                let arms = arms
                    .iter()
                    .zip(if_plan.arms)
                    .map(|((condition, body), (then_diff, else_diff))| {
                        let cond = self.expr(condition);
                        let plan = self.fuel.block_plan(body);
                        (
                            cond,
                            self.block_with_plan(body, &plan, then_diff),
                            else_diff,
                        )
                    })
                    .collect();
                let otherwise = otherwise.as_ref().map(|body| {
                    let plan = self.fuel.block_plan(body);
                    // Remaining entry-segment burn of `otherwise` is carried by the last arm's `else_diff`.
                    self.block_with_plan(body, &plan, 0)
                });
                Stat::If { arms, otherwise }
            }
            Statement::NumericFor {
                var,
                start,
                limit,
                step,
                body,
                line,
            } => {
                let range = [Some(start), Some(limit), step.as_ref()];
                let range = range.into_iter().flatten().map(|e| self.expr(e)).collect();
                let plan = self.fuel.block_plan(body);
                let entry = numeric_for_body_burn(plan.entry_weight);
                let (vars, body) = self.loop_body(std::slice::from_ref(var), body, &plan, entry);
                Stat::NumericFor {
                    var: vars[0],
                    range,
                    body,
                    line: *line,
                    id: self.number(),
                }
            }
            Statement::GenericFor {
                names,
                values,
                body,
                call_line,
                ..
            } => {
                let values = self.exprs(values);
                let step = self.number();
                let plan = self.fuel.block_plan(body);
                let (vars, body) = self.loop_body(names, body, &plan, plan.entry_weight);
                Stat::GenericFor {
                    vars,
                    values,
                    body,
                    line: *call_line,
                    step,
                    id: self.number(),
                }
            }
            Statement::LocalFunction { name, body } => {
                let var = self.declare(name);
                let func = self.function(body, Some(var));
                let value = self.new_expr(body.line, Kind::Func(func));
                Stat::Local {
                    vars: vec![var],
                    values: vec![value],
                }
            }
            Statement::Break { .. } => Stat::Break,
            Statement::Goto { label, .. } => {
                let scopes = self.top().scopes.iter().rev();
                let mut labels = scopes.flat_map(|s| s.labels.iter());
                let found = labels.find(|(name, _)| name[..] == label[..]);
                Stat::Goto(found.expect("a label the interpreter found").1)
            }
            Statement::Label { name, .. } => {
                let scope = self.top().scopes.last().expect("an open scope");
                let found = scope.labels.iter().find(|(n, _)| n[..] == name[..]);
                Stat::Label {
                    label: found.expect("collected with the block").1,
                    id: 0,
                }
            }
        }
    }

    fn loop_body(
        &mut self,
        names: &[ast::Name],
        body: &ast::Block,
        plan: &BlockPlan,
        entry_burn: u32,
    ) -> (Vec<VarId>, Block) {
        self.in_loop(|l| {
            l.open(body);
            let vars = names.iter().map(|name| l.declare(name)).collect();
            let body = l.statements_with_plan(body, plan, entry_burn);
            l.top().scopes.pop();
            (vars, body)
        })
    }

    fn assign(&mut self, targets: &[ast::Expr], values: &[ast::Expr], line: u32) -> Stat {
        // `x = value` right where `x` lives, seen by no closure yet: from here on it is another variable.
        if let ([target], [_]) = (targets, values)
            && let ExprKind::Name(name) = &target.kind
        {
            let lowered = self.exprs(values);
            if let Some(old) = self.fresh_here(name) {
                let var = self.declare(name);
                self.hir.vars[var].replaces = Some(old);
                return Stat::Local {
                    vars: vec![var],
                    values: lowered,
                };
            }
            let target = self.expr(target);
            self.count_write(&target);
            return Stat::Assign {
                targets: vec![target],
                values: lowered,
                line,
            };
        }
        let targets = self.exprs(targets);
        let values = self.exprs(values);
        targets.iter().for_each(|target| self.count_write(target));
        Stat::Assign {
            targets,
            values,
            line,
        }
    }

    fn count_write(&mut self, target: &Expr) {
        if let Kind::Var(var) = target.kind {
            self.hir.vars[var].writes += 1;
        }
    }

    /// The variable a name has in the innermost open block itself, when an assignment there may split it.
    fn fresh_here(&mut self, name: &[u8]) -> Option<VarId> {
        let scope = self.top().scopes.last()?;
        if scope.has_labels {
            return None;
        }
        let var = scope.names.iter().rev().find(|(n, _)| &n[..] == name)?.1;
        (!self.hir.vars[var].captured).then_some(var)
    }

    fn number(&mut self) -> usize {
        self.hir.exprs += 1;
        self.hir.exprs - 1
    }

    fn new_expr(&mut self, line: u32, kind: Kind) -> Expr {
        Expr {
            id: self.number(),
            line,
            kind,
        }
    }

    fn exprs(&mut self, exprs: &[ast::Expr]) -> Vec<Expr> {
        exprs.iter().map(|e| self.expr(e)).collect()
    }

    fn boxed(&mut self, e: &ast::Expr) -> Box<Expr> {
        Box::new(self.expr(e))
    }

    fn expr(&mut self, e: &ast::Expr) -> Expr {
        let kind = match &e.kind {
            ExprKind::Nil => Kind::Nil,
            ExprKind::True => Kind::Bool(true),
            ExprKind::False => Kind::Bool(false),
            ExprKind::Dots => Kind::Dots,
            ExprKind::Number(n) => Kind::Num(*n),
            ExprKind::String(s) => Kind::Str(s[..].into()),
            ExprKind::Function(body) => Kind::Func(self.function(body, None)),
            ExprKind::Table(fields) => Kind::Table(
                fields
                    .iter()
                    .map(|field| match field {
                        ast::Field::Positional(value) => Field::Item(self.expr(value)),
                        ast::Field::Keyed(key, value) => {
                            Field::Keyed(self.expr(key), self.expr(value))
                        }
                    })
                    .collect(),
            ),
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b),
            ExprKind::Unary(UnOp::Not, a) => Kind::Not(self.boxed(a)),
            ExprKind::Unary(UnOp::Len, a) => Kind::Len(self.boxed(a)),
            ExprKind::Unary(UnOp::Neg, a) => match self.expr(a) {
                Expr {
                    kind: Kind::Num(n), ..
                } => Kind::Num(luagee_core::number::neg(n)),
                a => Kind::Neg(Box::new(a)),
            },
            ExprKind::Name(name) => match self.resolve(name) {
                Some(var) => Kind::Var(var),
                None => Kind::Global(name[..].into()),
            },
            ExprKind::Index(object, key) => Kind::Index(self.boxed(object), self.boxed(key)),
            ExprKind::Call(callee, args) => Kind::Call(self.boxed(callee), self.exprs(args)),
            ExprKind::Method(object, name, args) => {
                Kind::Method(self.boxed(object), name[..].into(), self.exprs(args))
            }
            ExprKind::Paren(inner) => match self.expr(inner) {
                inner if inner.is_multi() => Kind::One(Box::new(inner)),
                inner => return inner,
            },
        };
        self.new_expr(e.line, kind)
    }

    fn binary(&mut self, op: BinOp, a: &ast::Expr, b: &ast::Expr) -> Kind {
        match op {
            BinOp::And => Kind::And(self.boxed(a), self.boxed(b), expr_cost(b)),
            BinOp::Or => Kind::Or(self.boxed(a), self.boxed(b), expr_cost(b)),
            BinOp::Concat => {
                // `a .. b .. c` groups to the right: one join of all its operands.
                let mut parts = vec![self.expr(a)];
                let mut rest = b;
                while let ExprKind::Binary(BinOp::Concat, next, tail) = &rest.kind {
                    parts.push(self.expr(next));
                    rest = tail;
                }
                parts.push(self.expr(rest));
                Kind::Concat(parts)
            }
            BinOp::Gt => Kind::Binary(BinOp::Gt, self.boxed(a), self.boxed(b)),
            _ => Kind::Binary(op, self.boxed(a), self.boxed(b)),
        }
    }
}
