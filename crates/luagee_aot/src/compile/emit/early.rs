//! Reads of tables that give the same in every round of a loop are made once, before it.
//!
//! The compiler of the generated code does that by itself only where a loop stores nothing: for all it can tell, any
//! store may change anything. The analysis knows which tables a store can be to.

use super::super::flow::GLOBALS;
use super::super::hir::{Block, Expr, Kind, Name, Part, Stat, VarId};
use super::super::ty::{BUILTIN, NIL, NUM, STR, TABLE, Ty};
use super::effects::is_only;
use super::{Emit, Val};
use crate::rt::{Value, lib};

/// What an expression evaluates: a variable, a constant, or what a table these lead to has under a key.
#[derive(Clone, PartialEq)]
pub(super) enum Path {
    Var(VarId),
    Num(u64),
    Str(Name),
    Index(Box<Path>, Box<Path>),
}

impl Path {
    fn of(e: &Expr) -> Option<Path> {
        Some(match &e.kind {
            Kind::Var(var) => Path::Var(*var),
            Kind::Num(n) => Path::Num(n.to_bits()),
            Kind::Str(name) => Path::Str(name.clone()),
            Kind::Index(o, k) => Path::Index(Box::new(Path::of(o)?), Box::new(Path::of(k)?)),
            _ => return None,
        })
    }
}

/// What the rounds of a loop change.
#[derive(Default)]
struct Changes<'a> {
    vars: Vec<VarId>,
    /// The tables and keys they store to.
    stores: Vec<(&'a Expr, &'a Expr)>,
    /// That is not known: they run other code.
    unknown: bool,
}

impl Emit<'_, '_> {
    /// The value of a read made before the loop it is in.
    pub(super) fn early(&self, e: &Expr) -> Option<Val> {
        if self.early.is_empty() {
            return None;
        }
        let path = Path::of(e)?;
        let (_, val) = self.early.iter().find(|(known, _)| *known == path)?;
        Some(val.clone())
    }

    /// In `t[k] = (t[k] or 0) + 1`, the number of the read of what is written.
    pub(super) fn reread(&self, target: &Expr, value: &Expr) -> Option<usize> {
        let path = Path::of(target)?;
        let mut within = vec![value];
        while let Some(e) = within.pop() {
            if Path::of(e).is_some_and(|read| read == path) {
                return Some(e.id);
            }
            e.children(&mut |child| within.push(child));
        }
        None
    }

    /// Makes the reads that no round of a loop changes, where the loop begins. They are known until `early` is cut
    /// back to the length it had, which is returned.
    pub(super) fn read_early(
        &mut self,
        vars: &[VarId],
        test: Option<&Expr>,
        body: &Block,
    ) -> usize {
        let known = self.early.len();
        let mut changes = Changes {
            vars: vars.to_vec(),
            // A finalizer may run at the end of any round.
            unknown: self.plan.lexical || test.is_some_and(|test| self.runs_code(test)),
            ..Changes::default()
        };
        self.add_changes(body, &mut changes);
        if changes.unknown {
            return known;
        }
        let mut reads = Vec::new();
        test.iter().for_each(|test| add_reads(test, &mut reads));
        body.statements
            .iter()
            .for_each(|s| add_all_reads(s, &mut reads));
        for e in reads {
            if self.early(e).is_none() && self.is_steady(e, &changes) && self.known(e).is_none() {
                let val = self.read(e);
                self.early.extend(Path::of(e).map(|path| (path, val)));
            }
        }
        known
    }

    fn add_changes<'e>(&self, body: &'e Block, changes: &mut Changes<'e>) {
        for statement in &body.statements {
            match statement {
                Stat::Assign { targets, .. } => {
                    for target in targets {
                        changes.unknown |= self.is_watched(target);
                        match &target.kind {
                            Kind::Var(var) => changes.vars.push(*var),
                            Kind::Index(o, k) => changes.stores.push((o, k)),
                            _ => changes.unknown |= self.has_own_globals(self.cur),
                        }
                    }
                }
                Stat::GenericFor { values, .. } => changes.unknown |= !self.is_listing(values),
                _ => {}
            }
            statement.declared(&mut changes.vars);
            statement.parts(&mut |part| match part {
                Part::Expr(e) => changes.unknown |= self.runs_code(e),
                Part::Block(block) => self.add_changes(block, changes),
            });
            if let Stat::Local { vars, .. } = statement {
                changes.vars.extend(vars);
            }
        }
    }

    /// Whether a loop over some values only lists what a table has, rather than calls a function in every round.
    fn is_listing(&self, values: &[Expr]) -> bool {
        let [
            Expr {
                kind: Kind::Call(callee, _),
                ..
            },
        ] = values
        else {
            return false;
        };
        let function = self
            .ty(callee)
            .single()
            .and_then(|f| f.checked_sub(BUILTIN));
        let name = function.and_then(|f| lib::describe(Value::func(f)));
        matches!(name, Some(("_G", "pairs" | "ipairs")))
    }

    /// Whether evaluating an expression may run code that changes tables or variables.
    fn runs_code(&self, e: &Expr) -> bool {
        let calls = matches!(e.kind, Kind::Call(..) | Kind::Method(..));
        let mut runs = (calls || self.plan.calls.contains_key(&e.id)) && !self.is_quiet(e);
        e.children(&mut |child| runs |= self.runs_code(child));
        runs
    }

    /// The type an expression has where the loop begins: what a test inside says about a variable need not hold there.
    fn first_ty(&self, e: &Expr) -> &Ty {
        match e.kind {
            Kind::Var(var) => &self.plan.vars[var].ty,
            _ => self.ty(e),
        }
    }

    /// Whether an expression gives the same in every round, and can be evaluated before them.
    fn is_steady(&self, e: &Expr, changes: &Changes<'_>) -> bool {
        match &e.kind {
            Kind::Num(_) | Kind::Str(_) => true,
            Kind::Var(var) => !changes.vars.contains(var),
            Kind::Index(o, k) => {
                let (object, key) = (self.first_ty(o), self.first_ty(k));
                // The type of what is read follows from the key's, but for the range of a number.
                let same = Ty {
                    num: key.num,
                    ..self.ty(k).clone()
                } == *key;
                same && !self.ty(e).is_bottom()
                    && (!key.has(STR) || !self.ty(e).has(NIL))
                    && is_only(object, TABLE)
                    && (!self.options.fuel || !self.has_metas(object))
                    && self.is_only_stored_to(object)
                    && self.is_steady(o, changes)
                    && self.is_steady(k, changes)
                    && !changes.stores.iter().any(|(target, at)| {
                        self.may_change(self.ty(target), self.ty(at), object, key)
                    })
            }
            _ => false,
        }
    }

    /// Whether an index cannot fail and only the program's stores change what it gives: no function makes it up, the
    /// globals have no other names, and the collector takes nothing out of the tables.
    fn is_only_stored_to(&self, object: &Ty) -> bool {
        let shared = |ty: &Ty| {
            let mut classes = self.flow.classes_of(ty).into_iter();
            classes.any(|c| c == GLOBALS || self.flow.is_outside(c))
        };
        let differs = self.along(&self.flow.classes_of(object), |beyond| {
            let (mode, _) = self.event(&beyond.metas, b"__mode", usize::MAX);
            let weak = !mode.without(NIL).is_bottom();
            weak || beyond.handler.has(!(TABLE | NIL)) || shared(&beyond.handler)
        });
        !shared(object) && !differs && !self.index_circles(&self.flow.classes_of(object))
    }

    /// Whether a store to a table changes what a read gives, itself or by what `__index` leads to.
    fn may_change(&self, target: &Ty, at: &Ty, object: &Ty, key: &Ty) -> bool {
        let targets = self.flow.classes_of(target);
        let meets = |ty: &Ty, key: &Ty| {
            may_be_same(at, key) && self.flow.classes_of(ty).iter().any(|c| targets.contains(c))
        };
        let index = Ty::string(&Name::from(&b"__index"[..]));
        meets(object, key)
            || self.along(&self.flow.classes_of(object), |beyond| {
                meets(&beyond.metas, &index) || meets(&beyond.handler, key)
            })
    }

    /// Evaluates a steady expression.
    fn read(&mut self, e: &Expr) -> Val {
        if let Some(val) = self.early(e) {
            return val;
        }
        match &e.kind {
            Kind::Var(var) => {
                let ty = self.first_ty(e).clone();
                self.only_value(&ty)
                    .unwrap_or_else(|| self.variable(*var, ty))
            }
            Kind::Index(o, k) => {
                let (object, key) = (self.read(o), self.read(k));
                let site = self.site_of(e.line, &[o]);
                self.index(&object, &key, &site, self.ty(e).clone(), e.id)
            }
            _ => self.expr(e),
        }
    }
}

fn may_be_same(a: &Ty, b: &Ty) -> bool {
    match a.tags & b.tags & !NIL {
        0 => false,
        NUM => a.num.lo <= b.num.hi && b.num.lo <= a.num.hi,
        STR => match (a.strings(), b.strings()) {
            (Some(a), Some(b)) => a.iter().any(|name| b.contains(name)),
            _ => true,
        },
        _ => true,
    }
}

/// Adds the reads of tables a statement makes, but for those only some of its rounds or branches do.
fn add_all_reads<'e>(statement: &'e Stat, reads: &mut Vec<&'e Expr>) {
    match statement {
        Stat::If { arms, .. } => arms[..1]
            .iter()
            .for_each(|(test, _, _)| add_reads(test, reads)),
        // What is stored to is not read.
        Stat::Assign {
            targets, values, ..
        } => {
            for target in targets {
                target.children(&mut |e| add_reads(e, reads));
            }
            values.iter().for_each(|e| add_reads(e, reads));
        }
        _ => statement.parts(&mut |part| match part {
            Part::Expr(e) => add_reads(e, reads),
            Part::Block(block) => block
                .statements
                .iter()
                .for_each(|s| add_all_reads(s, reads)),
        }),
    }
}

/// Adds the reads of tables that evaluating an expression always makes, each after those it depends on.
fn add_reads<'e>(e: &'e Expr, reads: &mut Vec<&'e Expr>) {
    match &e.kind {
        Kind::And(a, _, _) | Kind::Or(a, _, _) => add_reads(a, reads),
        _ => {
            e.children(&mut |child| add_reads(child, reads));
            reads.extend(matches!(e.kind, Kind::Index(..)).then_some(e));
        }
    }
}
