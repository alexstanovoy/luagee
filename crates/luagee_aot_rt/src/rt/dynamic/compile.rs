//! From the interpreter's syntax tree to a [`Unit`]. The interpreter has accepted the source before: what it refuses
//! never gets here.

use luagee_syntax::fuel::{
    BlockPlan, FuelAnalyzer, GENERIC_FOR_STEP_COST, expr_cost, function_entry_burn,
    numeric_for_body_burn, repeat_body_burn, while_header_burn,
};
use luagee_syntax::{
    BinOp, Block, Expr, ExprKind, Field, FunctionBody, ParsedChunk, Statement, UnOp,
};

use super::super::error::R;
use super::super::facts::SeededBuildHasher;
use super::super::{NIL, Op as Arithmetic, Site, Value, Vm};
use super::LOADED;
use super::unit::{Capture, Function, Op, Place, Target, Unit, Want};

type Map<K, V> = std::collections::HashMap<K, V, SeededBuildHasher>;

/// Items of a constructor are stored so many at a time, as the interpreter does.
const ITEMS: u32 = 50;

/// A block under way: its variables' names, and its labels.
struct Scope {
    names: Vec<Box<[u8]>>,
    labels: Map<Box<[u8]>, Label>,
}

#[derive(Default)]
struct Label {
    /// Where it is, once that is known, and how much lies on the stack there.
    at: Option<(Target, Place)>,
    /// The jumps to it: a [`Op::Cut`] and a [`Op::Jump`] each.
    jumps: Vec<usize>,
}

/// A loop under way: how much lay on the stack before it, and the jumps out of it.
struct Loop {
    height: Place,
    leaves: Vec<usize>,
}

struct Under {
    params: u32,
    vararg: bool,
    line: u32,
    end_line: u32,
    ops: Vec<Op>,
    sites: Vec<Site>,
    captures: Vec<Capture>,
    scopes: Vec<Scope>,
    loops: Vec<Loop>,
    /// The names of what it captures.
    captured: Map<Box<[u8]>, u32>,
    /// How much lies on the stack.
    height: Place,
}

pub(super) struct Compiler<'a, 'c> {
    vm: &'a mut Vm,
    slot: u32,
    texts: Vec<Box<[u8]>>,
    text_numbers: Map<Box<[u8]>, u32>,
    constants: Vec<Value>,
    constant_numbers: Map<Box<[u8]>, u32>,
    functions: Vec<Function>,
    under: Vec<Under>,
    /// Every variable there is, by its name, the innermost last: how many functions its own is in, and its place there.
    /// A source is paid for by its length, so nothing here may take longer the more variables or labels there are.
    variables: Map<Box<[u8]>, Vec<(usize, Place)>>,
    fuel: FuelAnalyzer<'c>,
}

/// Compiles a chunk with a name, guarding recursive AST walks against the active native stack floor.
pub(super) fn compile(
    vm: &mut Vm,
    slot: u32,
    source: Value,
    shown: String,
    tree: ParsedChunk,
) -> R<Unit> {
    if vm.stack_below_floor() {
        return Err(vm.stack_overflow());
    }
    let fuel = FuelAnalyzer::for_chunk(&tree.captured);
    let hasher = SeededBuildHasher::new(vm.seed.0);
    let mut compiler = Compiler {
        vm,
        slot,
        texts: vec![shown.into_bytes().into()],
        text_numbers: Map::with_hasher(hasher),
        constants: Vec::new(),
        constant_numbers: Map::with_hasher(hasher),
        functions: Vec::new(),
        under: Vec::new(),
        variables: Map::with_hasher(hasher),
        fuel,
    };
    compiler.function(&[], true, &tree.block, (0, tree.end_line), 0)?;
    Ok(Unit {
        slot,
        source,
        texts: compiler.texts.into(),
        constants: compiler.constants.into(),
        functions: compiler.functions.into(),
        made: Box::default(),
        forms: Box::default(),
    })
}

impl Compiler<'_, '_> {
    // --- instructions ---------------------------------------------------------------------------------------

    fn f(&mut self) -> &mut Under {
        self.under.last_mut().expect("a function is under way")
    }

    fn height(&mut self) -> Place {
        self.f().height
    }

    /// Adds an instruction that leaves so many values more, or fewer.
    fn emit(&mut self, op: Op, line: u32, grows: i32) -> usize {
        self.emit_named(op, line, grows, &[])
    }

    fn emit_named(&mut self, op: Op, line: u32, grows: i32, operands: &[&Expr]) -> usize {
        let names: Vec<Vec<u8>> = operands.iter().map(|e| self.describe(e)).collect();
        self.emit_at(op, line, grows, &names)
    }

    fn emit_at(&mut self, op: Op, line: u32, grows: i32, names: &[Vec<u8>]) -> usize {
        let names = if names.iter().all(Vec::is_empty) {
            (0, 0)
        } else {
            (self.names(names), names.len() as u32)
        };
        let site = Site {
            chunk: LOADED | self.slot,
            line,
            names,
        };
        let f = self.f();
        f.height = f.height.checked_add_signed(grows).expect("operands");
        f.ops.push(op);
        f.sites.push(site);
        f.ops.len() - 1
    }

    fn here(&mut self) -> Target {
        self.f().ops.len() as Target
    }

    /// Leads a jump here.
    fn land(&mut self, jump: usize) {
        let here = self.here();
        self.lead(jump, here);
    }

    fn lead(&mut self, jump: usize, to: Target) {
        match &mut self.f().ops[jump] {
            Op::Jump(target)
            | Op::Unless(target)
            | Op::Decide(_, target)
            | Op::Count(_, target)
            | Op::Leave(_, target) => *target = to,
            op => unreachable!("{op:?} is no jump"),
        }
    }

    /// The number of the first of some texts, which follow each other.
    fn names(&mut self, names: &[Vec<u8>]) -> u32 {
        let key = names.join(&0).into_boxed_slice();
        if let Some(known) = self.text_numbers.get(&key) {
            return *known;
        }
        let first = self.texts.len() as u32;
        self.texts.extend(names.iter().map(|name| name[..].into()));
        self.text_numbers.insert(key, first);
        first
    }

    /// How an error message names an operand.
    fn describe(&mut self, e: &Expr) -> Vec<u8> {
        let mut e = e;
        let (kind, name): (&str, &[u8]) = loop {
            break match &e.kind {
                ExprKind::Binary(BinOp::And | BinOp::Or, _, b) => {
                    e = b;
                    continue;
                }
                ExprKind::Paren(inner) if !inner.is_multi() => {
                    e = inner;
                    continue;
                }
                ExprKind::Name(name) => match self.find(name) {
                    Some(Capture::Local(_)) => ("local", name),
                    Some(_) => ("upvalue", name),
                    None => ("global", name),
                },
                ExprKind::Index(_, key) => match &key.kind {
                    ExprKind::String(name) => ("field", name),
                    _ => return Vec::new(),
                },
                _ => return Vec::new(),
            };
        };
        crate::rt::named_operand(kind, name)
    }

    /// The number of a constant string.
    fn text(&mut self, text: &[u8]) -> u32 {
        if let Some(known) = self.constant_numbers.get(text) {
            return *known;
        }
        let value = self.vm.str(text);
        self.constants.push(value);
        let number = self.constants.len() as u32 - 1;
        self.constant_numbers.insert(text.into(), number);
        number
    }

    // --- names ----------------------------------------------------------------------------------------------

    /// Where the function under way finds a variable; what it does not have yet it captures.
    fn find(&mut self, name: &[u8]) -> Option<Capture> {
        let level = self.under.len() - 1;
        let &(owner, place) = self.variables.get(name)?.last()?;
        if owner == level {
            return Some(Capture::Local(place));
        }
        // From the innermost function that has it, each one further in captures it.
        let known = (owner + 1..=level)
            .rev()
            .find_map(|i| Some((i, *self.under[i].captured.get(name)?)));
        let (from, mut found) = match known {
            Some((i, number)) => (i, Capture::Captured(number)),
            None => (owner, Capture::Local(place)),
        };
        for under in &mut self.under[from + 1..=level] {
            let number = under.captures.len() as u32;
            under.captured.insert(name.into(), number);
            under.captures.push(found);
            found = Capture::Captured(number);
        }
        Some(found)
    }

    /// Makes a variable of what lies at a place.
    fn declare(&mut self, name: &[u8], place: Place) {
        let scope = self.f().scopes.last_mut().expect("a block is open");
        scope.names.push(name.into());
        let level = self.under.len() - 1;
        let same = self.variables.entry(name.into()).or_default();
        same.push((level, place));
    }

    fn emit_burn(&mut self, cost: u32, line: u32) {
        if cost > 0 {
            self.emit(Op::Burn(cost), line, 0);
        }
    }

    // --- functions and blocks -------------------------------------------------------------------------------

    fn function(
        &mut self,
        params: &[Box<[u8]>],
        vararg: bool,
        body: &Block,
        (line, end_line): (u32, u32),
        first_decl: u32,
    ) -> R<u32> {
        if self.vm.stack_below_floor() {
            return Err(self.vm.stack_overflow());
        }
        // The chunk's own function is the first.
        let number = self.functions.len() as u32;
        self.functions.push(Function::default());
        let hasher = SeededBuildHasher::new(self.vm.seed.0);
        self.under.push(Under {
            params: params.len() as u32,
            vararg,
            line,
            end_line,
            ops: Vec::new(),
            sites: Vec::new(),
            captures: Vec::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            captured: Map::with_hasher(hasher),
            // Above its parameters lies the function itself.
            height: params.len() as Place + 1,
        });
        self.open(body);
        for (i, name) in params.iter().enumerate() {
            self.declare(name, i as Place);
        }
        let plan = self
            .fuel
            .block_plan_with_decls(body, first_decl, params.len());
        let entry = function_entry_burn(params.len(), plan.entry_weight);
        self.emit_burn(entry, line);
        self.statements_with_plan(body, &plan, false)?;
        let height = self.height();
        self.emit(Op::Return(height), end_line, 0);
        self.leave();
        let under = self.under.pop().expect("pushed above");
        let frame_blind = is_frame_blind_ops(&under.ops);
        self.functions[number as usize] = Function {
            hints: std::iter::repeat_with(Default::default)
                .take(under.ops.len())
                .collect(),
            ops: under.ops.into(),
            sites: under.sites.into(),
            params: under.params,
            vararg: under.vararg,
            frame_blind,
            captures: under.captures.into(),
            line: under.line,
            end_line: under.end_line,
        };
        Ok(number)
    }

    fn open(&mut self, block: &Block) {
        let mut labels = Map::with_hasher(SeededBuildHasher::new(self.vm.seed.0));
        for statement in &block.statements {
            if let Statement::Label { name, .. } = statement {
                labels.insert(name.clone(), Label::default());
            }
        }
        self.f().scopes.push(Scope {
            names: Vec::new(),
            labels,
        });
    }

    /// The end of the innermost block: its names mean again what they did before.
    fn leave(&mut self) {
        let scope = self.f().scopes.pop().expect("a block is open");
        for name in scope.names {
            self.variables.get_mut(&name).and_then(Vec::pop);
        }
    }

    fn block_with_plan(&mut self, block: &Block, plan: &BlockPlan, line: u32) -> R<()> {
        let height = self.height();
        self.open(block);
        self.statements_with_plan(block, plan, false)?;
        self.close(height, line);
        Ok(())
    }

    /// The end of the innermost block: its variables go.
    fn close(&mut self, height: Place, line: u32) {
        self.leave();
        self.cut(height, line);
    }

    fn cut(&mut self, height: Place, line: u32) {
        if self.height() > height {
            self.emit(Op::Cut(height), line, 0);
            self.f().height = height;
        }
    }

    /// The statements of the block that is open. `tested`: what comes after them still sees its variables.
    fn statements_with_plan(&mut self, block: &Block, plan: &BlockPlan, tested: bool) -> R<()> {
        let base = self.height();
        let is_label = |statement: &&Statement| matches!(statement, Statement::Label { .. });
        let labels = block.statements.iter().rev().take_while(is_label).count();
        let last = block.statements.len() - labels;
        for (i, statement) in block.statements.iter().enumerate() {
            if let Statement::Label { name, line } = statement {
                // A label at the end of its block is outside of the variables declared before it.
                if i >= last && block.ret.is_none() && !tested {
                    self.cut(base, *line);
                }
                self.label(name);
                continue;
            }
            if plan.before_stmt[i] > 0 {
                self.emit_burn(plan.before_stmt[i], 0);
            }
            self.statement(statement)?;
        }
        if let Some((values, line)) = &block.ret {
            if plan.before_ret > 0 {
                self.emit_burn(plan.before_ret, *line);
            }
            self.give(values, *line)?;
        }
        Ok(())
    }

    fn label(&mut self, name: &[u8]) {
        let at = (self.here(), self.height());
        let scope = self.f().scopes.last_mut().expect("a block is open");
        let label = scope.labels.get_mut(name);
        let label = label.expect("collected as the block was opened");
        label.at = Some(at);
        for jump in std::mem::take(&mut label.jumps) {
            self.arrive(jump, at);
        }
    }

    fn arrive(&mut self, jump: usize, (target, height): (Target, Place)) {
        self.f().ops[jump] = Op::Cut(height);
        self.lead(jump + 1, target);
    }

    fn goto(&mut self, name: &[u8], line: u32) {
        let height = self.height();
        let jump = self.emit(Op::Cut(height), line, 0);
        self.emit(Op::Jump(0), line, 0);
        let mut scopes = self.f().scopes.iter_mut().rev();
        let label = scopes.find_map(|scope| scope.labels.get_mut(name));
        let label = label.expect("the interpreter found the label");
        match label.at {
            Some(at) => self.arrive(jump, at),
            None => label.jumps.push(jump),
        }
    }

    fn enter_loop(&mut self) {
        let height = self.height();
        self.f().loops.push(Loop {
            height,
            leaves: Vec::new(),
        });
    }

    fn leave_loop(&mut self) {
        let under = self.f().loops.pop().expect("a loop is open");
        for jump in under.leaves {
            self.land(jump);
        }
    }

    fn statement(&mut self, statement: &Statement) -> R<()> {
        if self.vm.stack_below_floor() {
            return Err(self.vm.stack_overflow());
        }
        match statement {
            Statement::Call(call) => {
                let height = self.height();
                self.list(call, Want::Exactly(0))?;
                debug_assert_eq!(self.height(), height);
            }
            Statement::Local {
                names,
                values,
                line,
                ..
            } => {
                let first = self.height();
                self.values(values, names.len() as u32, *line)?;
                for (i, name) in names.iter().enumerate() {
                    self.declare(name, first + i as Place);
                }
            }
            Statement::Assign {
                targets,
                values,
                line,
            } => self.assign(targets, values, *line)?,
            Statement::Do(body) => {
                let plan = self.fuel.block_plan(body);
                self.emit_burn(plan.entry_weight, 0);
                self.block_with_plan(body, &plan, 0)?;
            }
            Statement::While { condition, body } => {
                let head = self.here();
                self.enter_loop();
                self.emit_burn(while_header_burn(condition), condition.line);
                self.expr(condition)?;
                let end = self.emit(Op::Unless(0), condition.line, -1);
                let plan = self.fuel.block_plan(body);
                self.emit_burn(plan.entry_weight, condition.line);
                self.block_with_plan(body, &plan, condition.line)?;
                self.emit(Op::Jump(head), condition.line, 0);
                self.land(end);
                self.leave_loop();
            }
            Statement::Repeat { body, condition } => self.repeat(body, condition)?,
            Statement::If { arms, otherwise } => self.conditional(arms, otherwise.as_ref())?,
            Statement::NumericFor {
                var,
                start,
                limit,
                step,
                body,
                line,
                decl,
            } => {
                let first = self.height();
                self.enter_loop();
                self.expr(start)?;
                self.expr(limit)?;
                match step {
                    Some(step) => self.expr(step)?,
                    None => _ = self.emit(Op::Constant(Value::int(1)), *line, 1),
                }
                let count = self.emit(Op::Count(first, 0), *line, 0);
                let head = self.here();
                let plan = self.fuel.block_plan_with_decls(body, *decl, 1);
                self.emit_burn(numeric_for_body_burn(plan.entry_weight), *line);
                self.emit(Op::Local(first), *line, 1);
                self.loop_body(std::slice::from_ref(var), body, &plan, first + 3, *line)?;
                self.emit(Op::Again(first, head), *line, 0);
                self.land(count);
                self.leave_loop();
                self.cut(first, *line);
            }
            Statement::GenericFor {
                names,
                values,
                body,
                call_line,
                line,
                first_decl,
            } => {
                let first = self.height();
                self.enter_loop();
                self.values(values, 3, *line)?;
                let head = self.here();
                self.emit_burn(GENERIC_FOR_STEP_COST, *call_line);
                let count = names.len() as u32;
                let called: Vec<&Expr> = values.first().into_iter().collect();
                self.emit_named(Op::Step(first, count), *call_line, count as i32, &called);
                let leave = self.emit(Op::Leave(first, 0), *call_line, 0);
                let plan = self
                    .fuel
                    .block_plan_with_decls(body, *first_decl, names.len());
                self.emit_burn(plan.entry_weight, *line);
                self.loop_body(names, body, &plan, first + 3, *line)?;
                self.emit(Op::Jump(head), *line, 0);
                self.land(leave);
                self.leave_loop();
                self.cut(first, *line);
            }
            Statement::LocalFunction { name, body, .. } => {
                let place = self.height();
                self.emit(Op::Constant(NIL), body.line, 1);
                self.declare(name, place);
                self.closure(body)?;
                self.emit(Op::SetLocal(place), body.line, -1);
            }
            Statement::Break { line } => {
                let under = self.f().loops.last().expect("a loop is open").height;
                let height = self.height();
                self.emit(Op::Cut(under), *line, 0);
                let jump = self.emit(Op::Jump(0), *line, 0);
                let f = self.f();
                f.height = height;
                f.loops
                    .last_mut()
                    .expect("a loop is open")
                    .leaves
                    .push(jump);
            }
            Statement::Goto { label, line } => self.goto(label, *line),
            Statement::Label { .. } => unreachable!("the block's own"),
        }
        Ok(())
    }

    /// A `for` loop's body: its variables lie on the stack from a place on, and go at the end of the round.
    fn loop_body(
        &mut self,
        names: &[Box<[u8]>],
        body: &Block,
        plan: &BlockPlan,
        first: Place,
        line: u32,
    ) -> R<()> {
        self.open(body);
        for (i, name) in names.iter().enumerate() {
            self.declare(name, first + i as Place);
        }
        self.statements_with_plan(body, plan, false)?;
        self.close(first, line);
        Ok(())
    }

    /// The test still sees the body's variables, which go either way.
    fn repeat(&mut self, body: &Block, condition: &Expr) -> R<()> {
        let (head, height) = (self.here(), self.height());
        self.enter_loop();
        self.open(body);
        let plan = self.fuel.block_plan(body);
        self.emit_burn(repeat_body_burn(plan.entry_weight), condition.line);
        self.statements_with_plan(body, &plan, true)?;
        self.emit_burn(expr_cost(condition), condition.line);
        self.expr(condition)?;
        let again = self.emit(Op::Unless(0), condition.line, -1);
        let inside = self.height();
        self.cut(height, condition.line);
        let end = self.emit(Op::Jump(0), condition.line, 0);
        self.land(again);
        self.f().height = inside;
        self.close(height, condition.line);
        self.emit(Op::Jump(head), condition.line, 0);
        self.land(end);
        self.leave_loop();
        Ok(())
    }

    fn conditional(&mut self, arms: &[(Expr, Block)], otherwise: Option<&Block>) -> R<()> {
        let if_plan = self.fuel.if_plan(arms, otherwise);
        let mut ends = Vec::new();
        for (i, ((condition, body), &(then_diff, else_diff))) in
            arms.iter().zip(&if_plan.arms).enumerate()
        {
            self.expr(condition)?;
            let next = self.emit(Op::Unless(0), condition.line, -1);
            self.emit_burn(then_diff, condition.line);
            let body_plan = self.fuel.block_plan(body);
            self.block_with_plan(body, &body_plan, condition.line)?;
            if i + 1 < arms.len() || otherwise.is_some() {
                ends.push(self.emit(Op::Jump(0), condition.line, 0));
            }
            self.land(next);
            self.emit_burn(else_diff, condition.line);
        }
        if let Some(body) = otherwise {
            let else_plan = self.fuel.block_plan(body);
            self.block_with_plan(body, &else_plan, 0)?;
        }
        for end in ends {
            self.land(end);
        }
        Ok(())
    }

    /// `return ...`: a call that is all there is takes the function's place.
    fn give(&mut self, values: &[Expr], line: u32) -> R<()> {
        let first = self.height();
        match values {
            [
                call @ Expr {
                    kind: ExprKind::Call(..) | ExprKind::Method(..),
                    ..
                },
            ] => {
                self.list(call, Want::All)?;
                // The call is the last there was.
                let f = self.f();
                let ops = &mut f.ops;
                if let Some(op @ Op::Call(..)) = ops.last_mut() {
                    *op = Op::Tail(first);
                }
                f.height = first;
            }
            _ => {
                self.all(values)?;
                self.emit(Op::Return(first), line, 0);
                self.f().height = first;
            }
        }
        Ok(())
    }

    // --- assignments ----------------------------------------------------------------------------------------

    /// Targets are evaluated first, then values; the stores go right to left.
    fn assign(&mut self, targets: &[Expr], values: &[Expr], line: u32) -> R<()> {
        if let ([target], [value]) = (targets, values)
            && let ExprKind::Name(name) = &target.kind
        {
            self.expr(value)?;
            self.store_name(name, line);
            return Ok(());
        }
        let first = self.height();
        let mut places = Vec::new();
        for target in targets {
            places.push(self.height());
            if let ExprKind::Index(object, key) = &target.kind {
                self.expr(object)?;
                self.expr(key)?;
            }
        }
        let literal = |e: &Expr| {
            matches!(
                e.kind,
                ExprKind::Nil
                    | ExprKind::True
                    | ExprKind::False
                    | ExprKind::Number(_)
                    | ExprKind::String(_)
            )
        };
        let computed = targets.len() > 1 || !values.first().is_some_and(literal);
        let given = self.height();
        self.values(values, targets.len() as u32, line)?;
        for (i, (target, place)) in targets.iter().zip(places).enumerate().rev() {
            let value = given + i as Place;
            match &target.kind {
                ExprKind::Name(name) => {
                    self.emit(Op::Local(value), line, 1);
                    self.store_name(name, line);
                }
                ExprKind::Index(object, key) => {
                    // The interpreter names a table by its variable where `__newindex` leads to nothing that can be
                    // indexed, too, but not when it stores what it computed under a constant name.
                    let named = matches!(key.kind, ExprKind::String(_)) && computed;
                    let after = if named { &[][..] } else { &[&**object] };
                    let names = [&[&**object], after].concat();
                    self.emit_named(Op::Store(place, value), line, 0, &names);
                }
                _ => unreachable!("the parser accepts no other target"),
            }
        }
        self.cut(first, line);
        Ok(())
    }

    fn store_name(&mut self, name: &[u8], line: u32) {
        let op = match self.find(name) {
            Some(Capture::Local(place)) => Op::SetLocal(place),
            Some(Capture::Captured(i)) => Op::SetCaptured(i),
            _ => Op::SetGlobal(self.text(name)),
        };
        self.emit(op, line, -1);
    }

    // --- lists ----------------------------------------------------------------------------------------------

    /// Exactly so many values of a list.
    fn values(&mut self, values: &[Expr], count: u32, line: u32) -> R<()> {
        let first = self.height();
        for (i, value) in values.iter().enumerate() {
            let missing = (first + count).saturating_sub(self.height());
            if i + 1 == values.len() && value.is_multi() {
                self.list(value, Want::Exactly(missing))?;
            } else {
                self.expr(value)?;
            }
        }
        let given = self.height() - first;
        if given != count {
            self.emit(Op::Adjust(first, count), line, count as i32 - given as i32);
        }
        Ok(())
    }

    /// All values of a list; how many that is may only show when it runs, so what is next must take them all.
    fn all(&mut self, values: &[Expr]) -> R<()> {
        for (i, value) in values.iter().enumerate() {
            if i + 1 == values.len() && value.is_multi() {
                self.list(value, Want::All)?;
            } else {
                self.expr(value)?;
            }
        }
        Ok(())
    }

    /// A call or `...`, for as many values as are wanted.
    fn list(&mut self, e: &Expr, want: Want) -> R<()> {
        let grows = match want {
            Want::Exactly(count) => count as i32,
            Want::All => 0,
        };
        match &e.kind {
            ExprKind::Dots => _ = self.emit(Op::Rest(want), e.line, grows),
            ExprKind::Call(..) | ExprKind::Method(..) => {
                self.chain(e)?;
                let last = self.f().ops.last_mut();
                let Some(Op::Call(_, wanted)) = last else {
                    unreachable!("a call ends with one");
                };
                *wanted = want;
                self.f().height = self
                    .height()
                    .checked_add_signed(grows - 1)
                    .expect("operands");
            }
            _ => unreachable!("only calls and `...` give lists"),
        }
        Ok(())
    }

    // --- expressions ----------------------------------------------------------------------------------------

    /// The value of an expression, on top of the stack.
    fn expr(&mut self, e: &Expr) -> R<()> {
        if self.vm.stack_below_floor() {
            return Err(self.vm.stack_overflow());
        }
        let line = e.line;
        match &e.kind {
            ExprKind::Nil => _ = self.emit(Op::Constant(NIL), line, 1),
            ExprKind::True => _ = self.emit(Op::Constant(Value::bool(true)), line, 1),
            ExprKind::False => _ = self.emit(Op::Constant(Value::bool(false)), line, 1),
            ExprKind::Number(n) => _ = self.emit(Op::Constant(Value::canonical_num(*n)), line, 1),
            ExprKind::String(text) => {
                let number = self.text(text);
                self.emit(Op::Text(number), line, 1);
            }
            ExprKind::Dots => self.list(e, Want::Exactly(1))?,
            ExprKind::Function(body) => self.closure(body)?,
            ExprKind::Table(fields) => self.table(fields, line)?,
            ExprKind::Name(name) => {
                let op = match self.find(name) {
                    Some(Capture::Local(place)) => Op::Local(place),
                    Some(Capture::Captured(i)) => Op::Captured(i),
                    _ => Op::Global(self.text(name)),
                };
                self.emit(op, line, 1);
            }
            ExprKind::Paren(inner) => self.expr(inner)?,
            ExprKind::Unary(op, operand) => {
                self.expr(operand)?;
                match op {
                    UnOp::Neg => self.emit_named(Op::Negate, line, 0, &[operand]),
                    UnOp::Len => self.emit_named(Op::Length, line, 0, &[operand]),
                    UnOp::Not => self.emit(Op::Not, line, 0),
                };
            }
            ExprKind::Binary(BinOp::Concat, ..) => self.concat(e)?,
            _ => self.chain(e)?,
        }
        Ok(())
    }

    /// Operations on operations: the first operands of each other may be any number, so they are gone through in turn.
    fn chain(&mut self, e: &Expr) -> R<()> {
        let mut outer = vec![e];
        let mut inner = e;
        while let ExprKind::Index(first, _)
        | ExprKind::Call(first, _)
        | ExprKind::Method(first, ..)
        | ExprKind::Binary(_, first, _) = &inner.kind
        {
            inner = first;
            let ends = matches!(inner.kind, ExprKind::Binary(BinOp::Concat, ..));
            if ends || !is_chained(inner) {
                break;
            }
            outer.push(inner);
        }
        self.expr(inner)?;
        for e in outer.into_iter().rev() {
            self.operation(e)?;
        }
        Ok(())
    }

    /// What an operation makes of its first operand, which lies on the stack.
    fn operation(&mut self, e: &Expr) -> R<()> {
        let line = e.line;
        match &e.kind {
            ExprKind::Index(object, key) => {
                self.expr(key)?;
                self.emit_named(Op::Index, line, -1, &[object]);
            }
            ExprKind::Call(callee, args) => {
                let at = self.height() - 1;
                self.all(args)?;
                self.emit_named(Op::Call(at, Want::Exactly(1)), line, 0, &[callee]);
                self.f().height = at + 1;
            }
            ExprKind::Method(object, name, args) => {
                let (at, text) = (self.height() - 1, self.text(name));
                self.emit_named(Op::Method(text), line, 1, &[object]);
                self.all(args)?;
                let called = crate::rt::named_operand("method", name);
                self.emit_at(Op::Call(at, Want::Exactly(1)), line, 0, &[called]);
                self.f().height = at + 1;
            }
            ExprKind::Binary(BinOp::And, _, b) => self.decide(false, b, line)?,
            ExprKind::Binary(BinOp::Or, _, b) => self.decide(true, b, line)?,
            ExprKind::Binary(op, a, b) => {
                self.expr(b)?;
                self.binary(*op, (a, b), line);
            }
            _ => unreachable!("no operation on another"),
        }
        Ok(())
    }

    fn decide(&mut self, by: bool, b: &Expr, line: u32) -> R<()> {
        let end = self.emit(Op::Decide(by, 0), line, -1);
        self.emit_burn(expr_cost(b), b.line);
        self.expr(b)?;
        self.land(end);
        Ok(())
    }

    fn binary(&mut self, op: BinOp, (a, b): (&Expr, &Expr), line: u32) {
        let less = |or_equal, swapped| Op::Less { or_equal, swapped };
        let op = match op {
            BinOp::Add => Op::Arithmetic(Arithmetic::Add),
            BinOp::Sub => Op::Arithmetic(Arithmetic::Sub),
            BinOp::Mul => Op::Arithmetic(Arithmetic::Mul),
            BinOp::Div => Op::Arithmetic(Arithmetic::Div),
            BinOp::Mod => Op::Arithmetic(Arithmetic::Mod),
            BinOp::Pow => Op::Arithmetic(Arithmetic::Pow),
            BinOp::Lt => less(false, false),
            BinOp::Le => less(true, false),
            BinOp::Gt => less(false, true),
            BinOp::Ge => less(true, true),
            BinOp::Eq | BinOp::Ne => {
                self.emit(Op::Equal, line, -1);
                if op == BinOp::Ne {
                    self.emit(Op::Not, line, 0);
                }
                return;
            }
            BinOp::And | BinOp::Or | BinOp::Concat => unreachable!("not two values' own"),
        };
        self.emit_named(op, line, -1, &[a, b]);
    }

    /// `a .. b .. c` groups to the right: one join of all its operands.
    fn concat(&mut self, e: &Expr) -> R<()> {
        let (mut parts, mut rest) = (Vec::new(), e);
        while let ExprKind::Binary(BinOp::Concat, part, next) = &rest.kind {
            parts.push(&**part);
            rest = next;
        }
        parts.push(rest);
        let count = parts.len() as u32;
        for part in &parts {
            self.expr(part)?;
        }
        self.emit_named(Op::Concat(count), e.line, 1 - count as i32, &parts);
        Ok(())
    }

    fn closure(&mut self, body: &FunctionBody) -> R<()> {
        let number = self.function(
            &body.params,
            body.vararg,
            &body.body,
            (body.line, body.end_line),
            body.first_decl,
        )?;
        self.emit(Op::Closure(number), body.line, 1);
        Ok(())
    }

    fn table(&mut self, fields: &[Field], line: u32) -> R<()> {
        let place = self.height();
        let items = fields.iter().filter(|f| matches!(f, Field::Positional(_)));
        let items = items.count();
        let sizes = Op::Table(items as u32, (fields.len() - items) as u32);
        self.emit(sizes, line, 1);
        let mut stored = 0;
        for (i, field) in fields.iter().enumerate() {
            match field {
                Field::Positional(value) if i + 1 == fields.len() && value.is_multi() => {
                    self.list(value, Want::All)?;
                    self.items(place, &mut stored, value.line, true);
                }
                Field::Positional(value) => {
                    self.expr(value)?;
                    if self.height() - place > ITEMS {
                        self.items(place, &mut stored, value.line, false);
                    }
                }
                Field::Keyed(key, value) => {
                    self.items(place, &mut stored, value.line, false);
                    self.expr(key)?;
                    self.expr(value)?;
                    self.emit(Op::Field(place), value.line, -2);
                }
            }
        }
        self.items(place, &mut stored, line, false);
        Ok(())
    }

    /// Stores the items above a table.
    fn items(&mut self, place: Place, stored: &mut u32, line: u32, open: bool) {
        let count = self.height() - place - 1;
        if count > 0 || open {
            self.emit(Op::Items(place, *stored + 1, open), line, -(count as i32));
            *stored += count;
        }
    }
}

/// Whether a dynamically compiled function body is strictly frame-blind as an `xpcall` handler: zero calls, globals,
/// metamethods, allocations, or backward jumps/loops (so it can neither inspect call frames nor trigger finalizers).
fn is_frame_blind_ops(ops: &[Op]) -> bool {
    ops.iter().enumerate().all(|(pc, op)| match *op {
        Op::Constant(_)
        | Op::Text(_)
        | Op::Local(_)
        | Op::SetLocal(_)
        | Op::Captured(_)
        | Op::SetCaptured(_)
        | Op::Rest(_)
        | Op::Not
        | Op::Cut(_)
        | Op::Adjust(_, _)
        | Op::Return(_)
        | Op::Burn(_) => true,
        Op::Jump(to) | Op::Unless(to) | Op::Decide(_, to) => (to as usize) > pc,
        _ => false,
    })
}

fn is_chained(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Index(..) | ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::Binary(..)
    )
}
