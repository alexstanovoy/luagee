//! How compiled code goes over to the evaluator.
//!
//! For every operation in which strangers may run, [`super::unit`] has noted where the evaluator goes on after it and
//! what then lies on its stack. Compiled code that must be left hands over the same values, in the same order, wherever
//! it has them itself.

use super::super::hir::{Block, VarId};
use super::super::map::HashMap;
use super::super::plan::Store;
use super::{Emit, REBORROW_VM, Val, Values, literal};
use crate::rt::dynamic::unit::Target;
use crate::rt::{self, Value};

/// An operation that may call anything: a place where a function may have to be left.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Step {
    /// What an expression comes to, or the iterator of a loop gives.
    Value(usize),
    /// Finding the method a call is of.
    Lookup(usize),
    /// The store to one of an assignment's targets, by the number of its last value.
    Store(usize, usize),
}

/// What lies at a place of the evaluator's stack.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Slot {
    Nothing,
    Me,
    Var(VarId),
    /// One of the values of an expression.
    Value(usize, usize),
    /// The method a call found.
    Method(usize),
    /// What a loop goes by: an iterator, its state and the last key; or a number, its limit and the step.
    Control(usize, usize),
}

/// Where the evaluator goes on after an operation, and what lies on its stack below the results.
pub(super) struct Exit {
    pub at: Target,
    pub frame: Vec<Slot>,
}

/// Where the function being printed can be left, and what it holds: values by their expressions, methods by their calls,
/// what loops go by.
#[derive(Default)]
pub(super) struct Exits {
    steps: HashMap<Step, Exit>,
    values: HashMap<(usize, usize), Val>,
    methods: HashMap<usize, Val>,
    controls: HashMap<usize, Vec<String>>,
}

impl Exits {
    pub(super) fn at(steps: HashMap<Step, Exit>) -> Exits {
        Exits {
            steps,
            ..Exits::default()
        }
    }
}

impl Emit<'_, '_> {
    /// Whether the function being printed can be left.
    pub(super) fn exits(&self) -> bool {
        self.plan.funcs[self.cur].exits
    }

    /// Notes a value the function holds, in case it is left before the value was used.
    pub(super) fn note_value(&mut self, id: usize, i: usize, val: &Val) {
        if self.exits() {
            self.leaving.values.insert((id, i), val.clone());
        }
    }

    pub(super) fn note_method(&mut self, id: usize, val: &Val) {
        if self.exits() {
            self.leaving.methods.insert(id, val.clone());
        }
    }

    /// Notes what a loop goes by.
    pub(super) fn note_control(&mut self, id: usize, controls: [String; 3]) {
        if self.exits() {
            self.leaving.controls.insert(id, controls.into());
        }
    }

    /// Whether a value of a function may be left out though something is still to come that the function may be left at.
    pub(super) fn may_leave(&self, body: &Block) -> bool {
        self.exits() && self.plan.may_leave(self.flow, body)
    }

    /// The operation with a number: what its expression comes to, if nothing else is said.
    pub(super) fn step_of(&self, id: usize) -> Step {
        self.step.unwrap_or(Step::Value(id))
    }

    /// Asks after a call whether the function must be left, unless that was done with the call.
    pub(super) fn ask(&mut self, id: usize, given: &Values) {
        let step = Step::Value(id);
        if self.plan.leaves(self.flow, id) && self.asked != Some(step) {
            self.leave_after(step, given);
            self.asked = Some(step);
        }
    }

    /// The same for values nobody made sure of yet: only if the function is not left they are what their types say.
    pub(super) fn ask_first(&mut self, id: usize, vals: Vec<Val>) -> Vec<Val> {
        let given = Values::List(vals);
        self.ask(id, &given);
        let Values::List(vals) = given else {
            return Vec::new();
        };
        vals.into_iter().map(|val| self.refine(val)).collect()
    }

    /// After an operation that may have let strangers run: goes over to the evaluator if something the function relies
    /// on is true no more. `given` are the operation's results.
    pub(super) fn leave_after(&mut self, step: Step, given: &Values) {
        let left = match given {
            Values::List(vals) => {
                let codes: Vec<String> = vals.iter().map(|val| self.value(val)).collect();
                match codes.as_slice() {
                    [] => self.leave_call(step, "none", ""),
                    [one] => self.leave_call(step, "one", &format!(", {one}")),
                    many => self.leave_call(step, "many", &format!(", &[{}]", many.join(", "))),
                }
            }
            Values::Stack { base, n } | Values::Varargs { base, n } => {
                self.leave_call(step, "all", &format!(", Args {{ base: {base}, n: {n} }}"))
            }
        };
        if self.twin {
            self.line(&format!("if vm.leaves({}) {{\n{left}\n}}", self.cur));
        } else {
            self.line(&format!("if vm.leaves({}) {{ {left} }}", self.cur));
        }
    }

    /// The code that leaves the function after a direct stack-returning call (`r: R<usize>` at `base`).
    pub(super) fn leave_stack_call(
        &mut self,
        step: Step,
        base: &str,
        site: &str,
        kept: bool,
    ) -> String {
        self.leave_call(step, "stack", &format!(", (r, {base}), ({site}, {kept})"))
    }

    /// The code that leaves the function after an operation. `given` is the code of its results on the stack; `kept`: the
    /// call that gave them is still among those under way.
    pub(super) fn leave_with(&mut self, step: Step, given: &str, kept: bool) -> String {
        if !kept {
            if given == "Ok(Args { base: 0, n: 0 })" {
                return self.leave_call(step, "none", "");
            }
            if let Some(one) = given
                .strip_prefix("vm.args(&[")
                .and_then(|rest| rest.strip_suffix("])"))
                && !one.is_empty()
                && !one.contains(',')
            {
                return self.leave_call(step, "one", &format!(", {one}"));
            }
        }
        let call = self.leave_call(step, "given", &format!(", given, {kept}"));
        format!("let given = {given};\n{call}")
    }

    fn leave_call(&mut self, step: Step, kind: &str, tail: &str) -> String {
        (self.text.vm, self.text.depth, self.text.throws) = (true, true, true);
        let (at, frame) = self.frame(step);
        let extra = match self.flow.hir.funcs[self.cur].vararg {
            true => "Some(va)",
            false => "None",
        };
        let home = format!("{}h{}", super::MARK, super::END);
        let args = format!(
            "({}, {at}, d), {extra}, {home}, &[{}]{tail}",
            self.cur,
            frame.join(", ")
        );
        match self.twin {
            false => format!("return Err(vm.leave_{kind}({args}));"),
            true => format!(
                "let rest = vm.hand_over_{kind}({args});\ndrop(vm);\nlet left = async_rt::leave(&cx, rest).await;\n{REBORROW_VM}\nreturn Err(left);"
            ),
        }
    }

    /// The instruction to go on with after an operation, and the code of all values the evaluator has below its results.
    fn frame(&mut self, step: Step) -> (Target, Vec<String>) {
        let Some(exit) = self.leaving.steps.get(&step) else {
            unreachable!("{step:?} is no operation of the function");
        };
        let (at, slots) = (exit.at, exit.frame.clone());
        let codes = slots.into_iter().map(|slot| self.held(slot)).collect();
        (at, codes)
    }

    fn held(&mut self, slot: Slot) -> String {
        match slot {
            Slot::Nothing => "NIL".to_owned(),
            Slot::Me => match self.plan.funcs[self.cur].index {
                Some(index) => literal(Value::func(index as u32), super::Repr::Value),
                None => "me".to_owned(),
            },
            Slot::Var(var) => self.held_variable(var),
            Slot::Method(id) => match self.leaving.methods.get(&id).cloned() {
                Some(method) => self.value(&method),
                None => unreachable!("a method is found before its arguments are"),
            },
            Slot::Control(id, i) => self.leaving.controls[&id][i].clone(),
            Slot::Value(id, i) => {
                if let Some(val) = self.leaving.values.get(&(id, i)).cloned() {
                    return self.value(&val);
                }
                // What is known from the start needs no evaluation.
                let flow = self.flow;
                let e = flow.hir.funcs[self.cur].body.find(id);
                let known = e.and_then(|e| self.known(e));
                let Some(known) = known.filter(|_| i == 0) else {
                    unreachable!("value {i} of expression {id} is used, but never evaluated");
                };
                self.value(&known)
            }
        }
    }

    fn held_variable(&mut self, var: VarId) -> String {
        let plan = &self.plan.vars[var];
        if plan.known {
            let value = self.plan.constant(&plan.ty).unwrap_or(rt::NIL);
            return literal(value, super::Repr::Value);
        }
        match plan.store {
            // It is where the evaluator looks for it.
            Store::Static(_) => "NIL".to_owned(),
            Store::Cell => format!("x{var}"),
            Store::Local => self.encode(&format!("x{var}"), plan.repr),
        }
    }
}
