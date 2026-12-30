//! How compiled code goes over to the evaluator.
//!
//! For every operation in which strangers may run, [`super::unit`] has noted where the evaluator goes on after it and
//! what then lies on its stack. Compiled code that must be left hands over the same values, in the same order, wherever
//! it has them itself.

use super::super::hir::{Block, VarId};
use super::super::map::HashMap;
use super::super::plan::Store;
use super::{END, Emit, MARK, REBORROW_VM, Val, Values};
use crate::rt::dynamic::unit::Target;
use crate::rt::{self, Value};

/// Encoded slot source before constant-pool frequency remapping.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FrameOp {
    Nil,
    Extra,
    False,
    True,
    Stack(u32),
    Const(u32),
}

/// Collects and compacts static exit-frame descriptors across all functions in a program.
#[derive(Default)]
pub(super) struct ExitTables {
    consts: Vec<u64>,
    const_of: HashMap<u64, u32>,
    frames: Vec<Vec<FrameOp>>,
    frame_of: HashMap<Vec<FrameOp>, usize>,
    pub ops: Vec<u8>,
    pub final_consts: Vec<u64>,
    ranges: Vec<(u32, u32)>,
}

/// Asks whether the function must be left.
pub(super) const ASKS: &str = "vm.leaves(";

/// What some code of a function that can be left needs before it: when it last knew that it need not be.
pub(super) fn epoch(code: &str) -> Option<&'static str> {
    code.contains(ASKS)
        .then_some("let mut epoch = facts::UNMARKED;\n")
}

impl ExitTables {
    pub(super) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub(super) fn range(&self, id: usize) -> (u32, u32) {
        self.ranges[id]
    }

    fn intern_const(&mut self, bits: u64) -> u32 {
        *self.const_of.entry(bits).or_insert_with(|| {
            let idx = self.consts.len() as u32;
            self.consts.push(bits);
            idx
        })
    }

    fn intern_frame(&mut self, ops: Vec<FrameOp>) -> usize {
        *self.frame_of.entry(ops).or_insert_with_key(|ops| {
            let id = self.frames.len();
            self.frames.push(ops.clone());
            id
        })
    }

    /// Frequency-sorts constants and shares prefixes across all unique exit descriptors.
    pub(super) fn compact(&mut self) {
        if self.frames.is_empty() {
            return;
        }
        let remap = self.sort_consts();
        let mut encoded: Vec<(Vec<u8>, usize)> = self
            .frames
            .iter()
            .enumerate()
            .map(|(id, frame)| (encode_frame(frame, &remap), id))
            .collect();
        encoded.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        self.ops.clear();
        self.ranges = vec![(0, 0); self.frames.len()];
        let (mut prev_start, mut prev_bytes) = (0u32, &[][..]);
        for (bytes, id) in encoded.iter().rev() {
            if bytes.is_empty() {
                self.ranges[*id] = (0, 0);
            } else if prev_bytes.starts_with(bytes) {
                self.ranges[*id] = (prev_start, prev_start + bytes.len() as u32);
            } else {
                let start = self.ops.len() as u32;
                self.ops.extend_from_slice(bytes);
                let end = self.ops.len() as u32;
                self.ranges[*id] = (start, end);
                prev_start = start;
                prev_bytes = bytes;
            }
        }
    }

    fn sort_consts(&mut self) -> Vec<u32> {
        let mut freq = vec![0u64; self.consts.len()];
        for frame in &self.frames {
            for op in frame {
                if let FrameOp::Const(idx) = *op {
                    freq[idx as usize] += 1;
                }
            }
        }
        let mut order: Vec<usize> = (0..self.consts.len()).collect();
        order.sort_by(|&a, &b| freq[b].cmp(&freq[a]).then_with(|| a.cmp(&b)));
        let mut remap = vec![0u32; self.consts.len()];
        self.final_consts.clear();
        self.final_consts.reserve(order.len());
        for (new_idx, old_idx) in order.into_iter().enumerate() {
            remap[old_idx] = new_idx as u32;
            self.final_consts.push(self.consts[old_idx]);
        }
        remap
    }
}

fn encode_frame(frame: &[FrameOp], remap: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(frame.len());
    for op in frame {
        let code = match *op {
            FrameOp::Nil => 0,
            FrameOp::Extra => 1,
            FrameOp::False => 2,
            FrameOp::True => 3,
            FrameOp::Stack(slot) => 4 + (slot << 1),
            FrameOp::Const(idx) => 5 + (remap[idx as usize] << 1),
        };
        push_varint(&mut bytes, code);
    }
    bytes
}

fn push_varint(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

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
        let leaves = self.must_leave();
        if self.twin {
            self.line(&format!("if {leaves} {{\n{left}\n}}"));
        } else {
            self.line(&format!("if {leaves} {{ {left} }}"));
        }
    }

    /// The code that asks whether the function being printed must be left.
    pub(super) fn must_leave(&self) -> String {
        format!("{ASKS}{}{MARK}m{END})", self.cur)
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
        let (at, frame_id, extras) = self.frame_desc(step);
        let extra = match self.flow.hir.funcs[self.cur].vararg {
            true => "Some(va)",
            false => "None",
        };
        let home = format!("{MARK}h{END}");
        let range = format!("{MARK}x{frame_id}{END}");
        let frame = if extras.is_empty() {
            format!("E.get({range})")
        } else {
            format!("E.with({range}, &[{}])", extras.join(", "))
        };
        let args = format!("({}, {at}, d), {extra}, {home}, {frame}{tail}", self.cur);
        match self.twin {
            false => format!("return Err(vm.leave_{kind}({args}));"),
            true => format!(
                "let rest = vm.hand_over_{kind}({args});\ndrop(vm);\nlet left = async_rt::leave(&cx, rest).await;\n{REBORROW_VM}\nreturn Err(left);"
            ),
        }
    }

    /// The instruction to go on with after an operation, its static descriptor ID, and any non-shadow-stack values.
    fn frame_desc(&mut self, step: Step) -> (Target, usize, Vec<String>) {
        let Some(exit) = self.leaving.steps.get(&step) else {
            unreachable!("{step:?} is no operation of the function");
        };
        let (at, slots) = (exit.at, exit.frame.clone());
        let mut ops = Vec::with_capacity(slots.len());
        let mut extras = Vec::new();
        for slot in slots {
            ops.push(self.encode_slot(slot, &mut extras));
        }
        let id = self.exit_tables.intern_frame(ops);
        (at, id, extras)
    }

    fn encode_slot(&mut self, slot: Slot, extras: &mut Vec<String>) -> FrameOp {
        match slot {
            Slot::Nothing => FrameOp::Nil,
            Slot::Me => match self.plan.funcs[self.cur].index {
                Some(index) => self.const_op(Value::func(index as u32)),
                None => match self.self_slot {
                    Some(slot) => FrameOp::Stack(slot as u32),
                    None => {
                        extras.push("me".to_owned());
                        FrameOp::Extra
                    }
                },
            },
            Slot::Var(var) => self.encode_variable(var, extras),
            Slot::Method(_) | Slot::Control(..) | Slot::Value(..) => {
                let code = self.held_dynamic(slot);
                self.code_to_op(code, extras)
            }
        }
    }

    fn encode_variable(&mut self, var: VarId, extras: &mut Vec<String>) -> FrameOp {
        let plan = &self.plan.vars[var];
        if plan.known {
            let value = self.plan.constant(&plan.ty).unwrap_or(rt::NIL);
            return self.const_op(value);
        }
        match plan.store {
            // It is where the evaluator looks for it.
            Store::Static(_) => FrameOp::Nil,
            Store::Cell | Store::Local => {
                if let Some(&slot) = self.plan.funcs[self.cur].root_of.get(&var) {
                    return FrameOp::Stack(slot as u32);
                }
                let code = match plan.store {
                    Store::Cell => format!("x{var}"),
                    Store::Local => self.encode(&format!("x{var}"), plan.repr),
                    Store::Static(_) => unreachable!(),
                };
                extras.push(code);
                FrameOp::Extra
            }
        }
    }

    fn const_op(&mut self, value: Value) -> FrameOp {
        match value {
            rt::NIL => FrameOp::Nil,
            rt::FALSE => FrameOp::False,
            rt::TRUE => FrameOp::True,
            other => FrameOp::Const(self.exit_tables.intern_const(other.0)),
        }
    }

    fn code_to_op(&mut self, code: String, extras: &mut Vec<String>) -> FrameOp {
        match code.as_str() {
            "NIL" => FrameOp::Nil,
            "FALSE" => FrameOp::False,
            "TRUE" => FrameOp::True,
            _ => {
                if let Some(hex) = code
                    .strip_prefix("Value(0x")
                    .and_then(|s| s.strip_suffix(')'))
                    && let Ok(bits) = u64::from_str_radix(hex, 16)
                {
                    return self.const_op(Value(bits));
                }
                extras.push(code);
                FrameOp::Extra
            }
        }
    }

    fn held_dynamic(&mut self, slot: Slot) -> String {
        match slot {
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
            Slot::Nothing | Slot::Me | Slot::Var(_) => unreachable!("handled by encode_slot"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_ops(ops: &[u8]) -> Vec<u32> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < ops.len() {
            let (mut val, mut shift) = (0u32, 0u32);
            loop {
                let b = ops[i];
                i += 1;
                val |= u32::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            out.push(val);
        }
        out
    }

    #[test]
    fn exit_tables_compact_shares_prefixes_and_frequency_sorts_constants() {
        let mut tables = ExitTables::default();
        let c_rare = tables.intern_const(0x1111);
        let c_hot = tables.intern_const(0x2222);
        let f_empty = tables.intern_frame(Vec::new());
        let f_short =
            tables.intern_frame(vec![FrameOp::Const(c_hot), FrameOp::Stack(0), FrameOp::Nil]);
        let f_long = tables.intern_frame(vec![
            FrameOp::Const(c_hot),
            FrameOp::Stack(0),
            FrameOp::Nil,
            FrameOp::Stack(200),
            FrameOp::Extra,
            FrameOp::False,
            FrameOp::True,
            FrameOp::Const(c_rare),
        ]);
        let f_dup =
            tables.intern_frame(vec![FrameOp::Const(c_hot), FrameOp::Stack(0), FrameOp::Nil]);
        assert_eq!(f_short, f_dup);

        tables.compact();
        assert_eq!(tables.final_consts, vec![0x2222, 0x1111]);
        assert_eq!(tables.range(f_empty), (0, 0));

        let (s_short, e_short) = tables.range(f_short);
        let (s_long, e_long) = tables.range(f_long);
        assert_eq!(s_short, s_long, "shorter descriptor must share prefix");
        assert!(e_short < e_long);

        let short_codes = decode_ops(&tables.ops[s_short as usize..e_short as usize]);
        let long_codes = decode_ops(&tables.ops[s_long as usize..e_long as usize]);
        assert_eq!(short_codes, vec![5, 4, 0]);
        assert_eq!(long_codes, vec![5, 4, 0, 4 + (200 << 1), 1, 2, 3, 7]);
    }
}
