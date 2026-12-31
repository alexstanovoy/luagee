//! How the program is laid out: where each variable lives and as what, which fields are slots, what each function may
//! do. Everything here follows from the types; nothing is a guess.

use super::flow::{Class, ClassId, Flow, GLOBALS, RESULTS};
use super::hir::{Block, Expr, Func, FuncId, Kind, Name, Part, Stat, Var, VarId};
use super::map::{HashMap, HashSet};
use super::ty::{self, BUILTIN, FUNC, FUNCTION, HEAP, NIL, NUM, Obj, TABLE, Ty};
use crate::rt::{PLAIN, Value, lib};

/// How a value is held.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Repr {
    Int,
    Float,
    Bool,
    Value,
}

impl Repr {
    pub fn of(ty: &Ty) -> Repr {
        if ty.only(NUM) {
            if ty.num.is_int() {
                Repr::Int
            } else {
                Repr::Float
            }
        } else if ty.only(ty::BOOL) {
            Repr::Bool
        } else {
            Repr::Value
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Store {
    /// A Rust variable of its function; closures copy its value.
    Local,
    /// One per program: a static value, or integer.
    Static(usize),
    /// Captured and changed: in a cell closures share.
    Cell,
}

#[derive(Debug)]
pub struct VarPlan {
    pub store: Store,
    pub repr: Repr,
    /// What it can hold where it is read.
    pub ty: Ty,
    /// All code knows what it holds: it has no place.
    pub known: bool,
    /// Its static place is for a [`Value`], whatever form code has it in: the evaluator may put any there.
    pub open: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ret {
    /// Always this many values.
    Fixed(Vec<Repr>),
    /// A count; the values are on the stack.
    Stack,
}

#[derive(Debug, Default)]
pub struct FuncPlan {
    /// The one function object it ever is.
    pub index: Option<usize>,
    /// The captured variables its objects hold.
    pub ups: Vec<VarId>,
    pub ret: Option<Ret>,
    pub recursive: bool,
    /// May allocate; may make text, which can be of any length; may reach a collection.
    pub allocates: bool,
    pub writes: bool,
    pub collects: bool,
    pub yields: bool,
    /// Strangers may run while it does.
    pub exits: bool,
    /// Runs in coroutines and may yield there: it also has a form that can be suspended.
    pub twin: bool,
    /// The variables that must outlive a collection, and their shadow stack slots.
    pub root_of: HashMap<VarId, usize>,
    /// The last expression that needs each variable.
    pub last: HashMap<VarId, usize>,
}

#[derive(Debug, Default)]
pub struct ClassPlan {
    /// The one table it ever is.
    pub index: Option<usize>,
    /// Its fields' slots; None: they are hash entries.
    pub slots: Option<HashMap<Name, usize>>,
    pub layout: usize,
    /// It has no slots, and its number is there to tell its tables from others: the runtime looks at what strangers
    /// store in them.
    pub plain: bool,
}

impl ClassPlan {
    /// What a table's own number is.
    pub fn number(&self) -> usize {
        self.layout | if self.plain { PLAIN as usize } else { 0 }
    }
}

/// Objects with fixed indexes.
#[derive(Clone, Copy, Default, Debug)]
pub struct Fixed {
    pub count: usize,
    pub pinned: usize,
}

pub struct Plan {
    pub vars: Vec<VarPlan>,
    pub funcs: Vec<FuncPlan>,
    pub classes: Vec<ClassPlan>,
    /// The slots' names of each layout.
    pub layouts: Vec<Vec<Option<Name>>>,
    /// Canonical slot insertion order for each layout (born non-nil fields first, then optional fields).
    pub orders: Vec<Vec<u16>>,
    /// Uniform initial hash capacity for each layout (`0` when default or varying across constructors).
    pub order_caps: Vec<u16>,
    /// Globals no code looks up by a computed name, as static values.
    pub globals: HashMap<Name, usize>,
    pub statics: usize,
    pub ints: usize,
    /// Tables and functions made once, by fixed index; the first ones live as long as the program, because some
    /// variable that only ever holds one of them is not kept anywhere.
    pub tables: Fixed,
    pub objects: Fixed,
    /// The functions each expression may call, directly or through the library and metamethods; none of them where it can
    /// only be the host's.
    pub calls: HashMap<usize, Vec<FuncId>>,
    /// Loops and calls where a collection may happen.
    pub polls: HashSet<usize>,
    /// The operations and calls after which a function may have to be left: strangers may run in them, or functions that
    /// let them.
    left_at: HashSet<usize>,
    /// The operations and calls during which strangers may ask for all calls under way. A function may end in one: its
    /// own call has to be recorded then, so whatever leads to one of these is one of them.
    asked_at: HashSet<usize>,
    /// The calls that make a coroutine with a record of its own, for the calls in it that are recorded.
    recorded: HashSet<usize>,
    /// The operations that may call what this compiler does not know, or run a module's code once more.
    unsure: HashSet<usize>,
    /// The program can see what the collector took (weak tables, finalizers): a variable holds its value until its
    /// block ends, read again or not.
    pub lexical: bool,
    /// Otherwise: the functions that leave things to the collector which are still in use: what a variable holds that
    /// nothing reads any more before its block ends, or themselves. Nobody can tell until strangers make a table weak or
    /// a finalizer.
    pub hasty: Vec<FuncId>,
    /// In a program with weak tables or finalizers: functions whose objects may appear in a weak table or escape to
    /// strangers, so they must stay rooted while running.
    pub weak_funcs: HashSet<FuncId>,
}

impl Plan {
    pub fn new(flow: &Flow<'_>) -> Plan {
        let mut calls: HashMap<usize, Vec<FuncId>> = HashMap::default();
        for (f, info) in flow.infos.iter().enumerate() {
            for caller in &info.callers {
                calls.entry(caller.site).or_default().push(f);
            }
        }
        for site in &flow.host_calls {
            calls.entry(*site).or_default();
        }
        let lexical = watches_collection(flow);
        let weak_funcs = if lexical {
            find_weak_funcs(flow)
        } else {
            HashSet::default()
        };
        let mut plan = Plan {
            vars: Vec::new(),
            funcs: Vec::new(),
            classes: flow.classes.iter().map(|_| ClassPlan::default()).collect(),
            layouts: vec![Vec::new()],
            orders: vec![Vec::new()],
            order_caps: vec![0],
            globals: HashMap::default(),
            statics: 0,
            ints: 0,
            tables: Fixed::default(),
            objects: Fixed::default(),
            calls,
            polls: HashSet::default(),
            left_at: HashSet::default(),
            asked_at: HashSet::default(),
            recorded: HashSet::default(),
            unsure: HashSet::default(),
            lexical,
            hasty: Vec::new(),
            weak_funcs,
        };
        plan.place_objects(flow);
        plan.find_exits(flow);
        plan.place_fields(flow);
        plan.place_vars(flow);
        plan.find_effects(flow);
        plan.find_roots(flow);
        plan
    }

    // --- objects --------------------------------------------------------------------------------------------

    fn place_objects(&mut self, flow: &Flow<'_>) {
        // What a captured variable always holds is a constant, and closures do not keep it: it lives forever.
        let single = |v: usize| {
            let ty = &flow.locs[flow.vars[v]].ty;
            if flow.seen[v].has(NIL) {
                ty.single()
            } else {
                ty.without(NIL).single()
            }
        };
        let captured = (0..flow.vars.len()).filter(|v| flow.hir.vars[*v].captured);
        let held: HashSet<Obj> = captured.filter_map(single).collect();
        let functions = flow.hir.funcs.iter().enumerate();
        // What is not a static is a closure's own.
        let lexical = self.lexical;
        let once = functions.filter(|(f, func)| {
            flow.infos[*f].reached
                && func.captures.iter().all(|v| is_static(flow, *v, lexical))
                && match func.parent {
                    Some(parent) => !func.in_loop && flow.infos[parent].once,
                    None => flow.infos[*f].once || *f == flow.main,
                }
        });
        let (pinned, others): (Vec<_>, Vec<_>) = once
            .map(|(f, _)| f)
            .partition(|f| *f == flow.main || held.contains(&(FUNCTION + *f as Obj)));
        self.objects = Fixed {
            count: pinned.len() + others.len(),
            pinned: pinned.len(),
        };
        let index: HashMap<FuncId, usize> = pinned
            .into_iter()
            .chain(others)
            .enumerate()
            .map(|(i, f)| (f, 1 + lib::FUNCTIONS + i))
            .collect();
        for f in 0..flow.hir.funcs.len() {
            let info = &flow.infos[f];
            let mut plan = FuncPlan {
                index: index.get(&f).copied(),
                ..FuncPlan::default()
            };
            let mut reprs = Vec::new();
            if info.min == info.max && info.max <= RESULTS {
                reprs.extend(
                    info.results[..info.max]
                        .iter()
                        .map(|loc| Repr::of(&flow.locs[*loc].ty)),
                );
                plan.ret = Some(Ret::Fixed(reprs));
            } else {
                // One that never returns gives nothing.
                let never = info.max == 0 && info.min == usize::MAX;
                plan.ret = Some(if never {
                    Ret::Fixed(Vec::new())
                } else {
                    Ret::Stack
                });
            }
            self.funcs.push(plan);
        }
        let classes = flow.classes.iter().enumerate();
        // The library's own functions put theirs where there is room.
        let made_here = |class: &Class| class.once && !class.fixed && !class.foreign;
        let once = classes.filter(|(c, class)| made_here(class) && flow.class(*c) == *c);
        let (pinned, others): (Vec<_>, Vec<_>) = once
            .map(|(c, _)| c)
            .partition(|c| held.contains(&(*c as Obj)));
        self.tables = Fixed {
            count: pinned.len() + others.len(),
            pinned: pinned.len(),
        };
        for (i, c) in pinned.into_iter().chain(others).enumerate() {
            self.classes[c].index = Some(lib::TABLES + i);
        }
        for (c, class) in flow
            .classes
            .iter()
            .enumerate()
            .filter(|(_, class)| class.fixed)
        {
            debug_assert!(class.once);
            self.classes[c].index = Some(c);
        }
    }

    /// Whether a value is one the collector never frees, or none of its business.
    pub fn is_pinned(&self, ty: &Ty) -> bool {
        self.constant(ty).is_some_and(|value| match value {
            _ if value.is_table() => value.at() < lib::TABLES + self.tables.pinned,
            _ if value.is_func() => value.at() < 1 + lib::FUNCTIONS + self.objects.pinned,
            _ => true,
        })
    }

    /// The value of a type that has just one.
    pub fn constant(&self, ty: &Ty) -> Option<Value> {
        if ty.only(NIL) {
            return Some(crate::rt::NIL);
        }
        if ty.only(ty::TRUE) || ty.only(ty::FALSE) {
            return Some(Value::bool(ty.has(ty::TRUE)));
        }
        if ty.only(NUM) {
            return ty.num.constant().map(Value::canonical_num);
        }
        let obj = ty.single()?;
        if obj >= BUILTIN {
            // `wrap` and `gmatch` make a new function each time.
            let shared = lib::describe(Value::func(obj - BUILTIN))?;
            return (!matches!(shared, ("", "wrap" | "gmatch_aux")))
                .then(|| Value::func(obj - BUILTIN));
        }
        if obj >= FUNCTION {
            return self.funcs[(obj - FUNCTION) as usize]
                .index
                .map(|i| Value::func(i as u32));
        }
        self.classes[obj as usize]
            .index
            .map(|i| Value::table(i as u32))
    }

    // --- fields ---------------------------------------------------------------------------------------------

    /// Classes some expression can meet together share the slots of their fields, or are all without slots.
    fn place_fields(&mut self, flow: &Flow<'_>) {
        for family in families(flow) {
            if family.iter().all(|c| self.can_have_slots(flow, *c)) {
                self.color(flow, &family);
            }
        }
        if !flow.classes[GLOBALS].listed && !flow.classes[GLOBALS].dynamic {
            let written = flow.classes[GLOBALS]
                .fields
                .iter()
                .filter(|(name, loc)| flow.locs[*loc].writes > 0 || flow.is_given(name));
            let names: Vec<Name> = written.map(|(name, _)| name.clone()).collect();
            for name in &names {
                self.globals.insert(name.clone(), self.statics);
                self.statics += 1;
            }
            self.classes[GLOBALS].layout = self.layouts.len();
            self.orders.push((0..names.len() as u16).collect());
            self.order_caps.push(0);
            self.layouts.push(names.into_iter().map(Some).collect());
        }
        if flow.strangers.is_some() {
            self.number_classes(flow);
        }
    }

    /// Gives every class a layout, though it has no slots: the runtime tells by it what a table's places may hold.
    fn number_classes(&mut self, flow: &Flow<'_>) {
        for c in 0..self.classes.len() {
            if flow.class(c) == c && !flow.is_strange(c) && self.classes[c].layout == 0 && c > 0 {
                self.classes[c].layout = self.layouts.len();
                self.classes[c].plain = true;
                self.orders.push(Vec::new());
                self.order_caps.push(0);
                self.layouts.push(Vec::new());
            }
        }
    }

    fn can_have_slots(&self, flow: &Flow<'_>, c: ClassId) -> bool {
        let class = &flow.classes[c];
        let live = class
            .fields
            .iter()
            .filter(|(_, loc)| !flow.locs[*loc].ty.is_bottom())
            .count();
        let weak = flow.classes_of(&flow.locs[class.meta].ty).iter().any(|m| {
            let mode = flow.find_field(*m, b"__mode");
            flow.classes[*m].dynamic || mode.is_some_and(|loc| !flow.locs[loc].ty.is_bottom())
        });
        // A computed name is looked for among the slots' one by one.
        let few = live <= if class.computed { 10 } else { 32 };
        !class.listed && !class.foreign && !weak && (few || class.once && !class.computed)
    }

    fn color(&mut self, flow: &Flow<'_>, family: &[ClassId]) {
        // The classes of each name, in the order the program first uses them. A class that is only asked for a name
        // keeps its slot free as well: what is read there is nil.
        let mut names: Vec<(Name, Vec<ClassId>, usize)> = Vec::new();
        let mut at: HashMap<Name, usize> = HashMap::default();
        for &c in family {
            for (name, loc) in &flow.classes[c].fields {
                let i = *at.entry(name.clone()).or_insert_with(|| {
                    names.push((name.clone(), Vec::new(), 0));
                    names.len() - 1
                });
                names[i].1.push(c);
                names[i].2 += usize::from(!flow.locs[*loc].ty.is_bottom());
            }
        }
        names.retain(|(_, _, holders)| *holders > 0);
        names.sort_by_key(|(_, _, holders)| std::cmp::Reverse(*holders));
        let mut taken: HashMap<ClassId, Vec<Option<Name>>> =
            family.iter().map(|c| (*c, Vec::new())).collect();
        for (name, classes, _) in names {
            let free = |slot: &usize| {
                classes
                    .iter()
                    .all(|c| taken[c].get(*slot).is_none_or(Option::is_none))
            };
            let slot = (0..).find(free).expect("some slot is free");
            for c in classes {
                let slots = taken.get_mut(&c).expect("a class of the family");
                if slots.len() <= slot {
                    slots.resize(slot + 1, None);
                }
                slots[slot] = Some(name.clone());
                self.classes[c]
                    .slots
                    .get_or_insert_default()
                    .insert(name.clone(), slot);
            }
        }
        for &c in family {
            let mut slots = taken.remove(&c).unwrap_or_default();
            // Behind the last field it can have, a table has no room for those it is only asked for.
            let held = |name: &Name| {
                let loc = flow.find_field(c, name);
                flow.classes[c].dynamic || loc.is_some_and(|loc| !flow.locs[loc].ty.is_bottom())
            };
            let last = slots
                .iter()
                .rposition(|name| name.as_ref().is_some_and(held));
            slots.truncate(last.map_or(0, |last| last + 1));
            self.classes[c].slots.get_or_insert_default();
            if !slots.is_empty() {
                self.classes[c].layout = self.layouts.len();
                let born = &flow.classes[c].born;
                let mut order: Vec<u16> = Vec::new();
                let mut push_name = |name: &Name| {
                    if let Some(s) = slots.iter().position(|own| own.as_ref() == Some(name)) {
                        let s = s as u16;
                        if !order.contains(&s) {
                            order.push(s);
                        }
                    }
                };
                for name in &flow.classes[c].write_order {
                    if born.contains(name) {
                        push_name(name);
                    }
                }
                for name in &flow.classes[c].write_order {
                    if !born.contains(name) {
                        push_name(name);
                    }
                }
                for (name, _) in &flow.classes[c].fields {
                    push_name(name);
                }
                self.orders.push(order);
                self.order_caps.push(flow.classes[c].init_cap);
                self.layouts.push(slots);
            }
        }
    }

    // --- variables ------------------------------------------------------------------------------------------

    fn place_vars(&mut self, flow: &Flow<'_>) {
        for (v, var) in flow.hir.vars.iter().enumerate() {
            let mut ty = flow.locs[flow.vars[v]].ty.clone();
            // The evaluator reads and writes the variable's place, too, and takes over what a function holds: the truth
            // is there.
            let open = flow.strangers.is_some();
            let shared = open && var.captured && var.writes > 0;
            let whole = shared || open && self.funcs[var.func].exits;
            // A nil no read can see needs no room, unless others look.
            if var.starts_nil && flow.seen[v].has(NIL) {
                ty.join(&Ty::NIL);
            } else if !flow.seen[v].has(NIL) && !ty.only(NIL) && !whole {
                ty = ty.without(NIL);
            }
            let repr = Repr::of(&ty);
            // Of what the analysis never got to nothing is known.
            let known = self.is_pinned(&ty) && !shared && !(open && ty.is_bottom());
            let store = if !var.captured || known {
                Store::Local
            } else if is_static(flow, v, self.lexical) {
                let count = if repr == Repr::Int && !open {
                    &mut self.ints
                } else {
                    &mut self.statics
                };
                *count += 1;
                Store::Static(*count - 1)
            } else if var.writes > 0 {
                Store::Cell
            } else {
                Store::Local
            };
            self.vars.push(VarPlan {
                store,
                repr,
                ty,
                known,
                open,
            });
        }
        for (f, func) in flow.hir.funcs.iter().enumerate() {
            let held = |v: &VarId| {
                let plan = &self.vars[*v];
                let placed = !matches!(plan.store, Store::Static(_))
                    && !plan.known
                    && !self.is_unread(flow, *v);
                Some(*v) != func.own_name && placed
            };
            // A function inside this one that needs a variable gets it from here.
            self.funcs[f].ups = func.captures.iter().filter(|v| held(v)).copied().collect();
        }
        for f in (0..flow.hir.funcs.len()).rev() {
            // An inner function's own name, used deeper inside, is that function's object.
            let func = &flow.hir.funcs[f];
            if let Some(own) = func.own_name.filter(|own| flow.hir.vars[*own].writes > 0)
                && func.captures.contains(&own)
                && !matches!(self.vars[own].store, Store::Static(_))
            {
                self.funcs[f].ups.push(own);
            }
        }
    }

    /// Whether no code that runs reads a variable, so that it needs no place.
    pub fn is_unread(&self, flow: &Flow<'_>, var: VarId) -> bool {
        let own = &flow.hir.vars[var];
        flow.seen[var].is_bottom()
            && self.vars[var].store == Store::Local
            && !(self.lexical && self.vars[var].ty.may_be_lost())
            && !(flow.strangers.is_some() && (own.captured || self.funcs[own.func].exits))
    }

    /// Finds the functions that let strangers run, by themselves or by what they call: they may go on in the evaluator
    /// from there, which runs what the compiler takes for dead as well.
    fn find_exits(&mut self, flow: &Flow<'_>) {
        let Some(strangers) = &flow.strangers else {
            return;
        };
        // Whether a module's code ran already, only the runtime knows.
        for &m in flow.modules.values() {
            for caller in &flow.infos[m].callers {
                if caller.func == flow.anyone {
                    self.unsure
                        .extend(flow.infos[flow.anyone].callers.iter().map(|c| c.site));
                } else {
                    self.unsure.insert(caller.site);
                }
            }
        }
        self.unsure.extend(&strangers.meetings);
        let mut disturbed = self.unsure.clone();
        disturbed.extend(&strangers.sites);
        let (exits, left_at) = self.leading_to(flow, &disturbed);
        for (func, exits) in self.funcs.iter_mut().zip(exits) {
            func.exits = exits;
        }
        self.find_asked(flow, &left_at);
        self.left_at = left_at;
    }

    /// Finds where strangers may ask for the calls under way, now or once the coroutine they are in goes on: whoever holds
    /// one may ask for its calls, and a branch the program never takes may give them any.
    fn find_asked(&mut self, flow: &Flow<'_>, left_at: &HashSet<usize>) {
        let Some(strangers) = &flow.strangers else {
            return;
        };
        let (asked, asked_at) = self.leading_to(flow, &self.unsure);
        if flow.bodies.iter().any(|f| asked[*f]) {
            // The first of a coroutine's calls is recorded if whoever makes it says so.
            (self.asked_at, self.recorded) = (left_at.clone(), strangers.creations.clone());
            return;
        }
        let (_, waiting) = self.leading_to(flow, &strangers.pauses);
        self.asked_at = &asked_at | &waiting;
        // One that only waits in its own function needs no record of calls: the runtime keeps where that is. Where the
        // function that waits is called like any other, by its value, a handler's name or the library, it does.
        let calls = &waiting - &waits_in_sight(flow);
        let keeps = |f: &FuncId| flow.hir.funcs[*f].body.has_any(&calls);
        let anyone_keeps = self
            .calls
            .get(&flow.anything)
            .is_some_and(|fs| fs.iter().any(keeps));
        let creations = strangers.creations.iter().copied();
        self.recorded = creations
            .filter(|site| {
                self.calls
                    .get(site)
                    .into_iter()
                    .flatten()
                    .any(|f| (*f == flow.anyone && anyone_keeps) || keeps(f))
            })
            .collect();
        debug_assert_eq!(self.leading_to(flow, &self.asked_at).1, self.asked_at);
    }

    /// The functions with one of some operations, or that call such a function, and where they call it, together with
    /// those operations.
    fn leading_to(&self, flow: &Flow<'_>, sites: &HashSet<usize>) -> (Vec<bool>, HashSet<usize>) {
        let everywhere = flow.strangers.as_ref().is_some_and(|s| s.everywhere);
        let made = flow.strangers.as_ref().map(|s| &s.creations);
        let mut found = vec![false; flow.hir.funcs.len()];
        let mut next: Vec<FuncId> = Vec::new();
        for (f, func) in flow.hir.funcs.iter().enumerate() {
            if flow.infos[f].reached && (everywhere || func.body.has_any(sites)) {
                found[f] = true;
                next.push(f);
            }
        }
        let mut leading = sites.clone();
        while let Some(f) = next.pop() {
            for caller in &flow.infos[f].callers {
                // The body of a coroutine does not run where that is made.
                if made.is_some_and(|made| made.contains(&caller.site)) {
                    continue;
                }
                if caller.func != flow.anyone {
                    leading.insert(caller.site);
                }
                if !std::mem::replace(&mut found[caller.func], true) {
                    next.push(caller.func);
                }
            }
        }
        (found, leading)
    }

    /// Whether a function may have to be left after an operation: strangers may run in it, or a function that lets them.
    pub fn leaves(&self, flow: &Flow<'_>, site: usize) -> bool {
        // What has no number of its own, as a store to a table under construction, calls nobody.
        let everywhere = flow.strangers.as_ref().is_some_and(|s| s.everywhere);
        site != usize::MAX && (everywhere || self.left_at.contains(&site))
    }

    /// Whether strangers may ask who called whom while an operation is under way.
    pub fn asks(&self, flow: &Flow<'_>, site: usize) -> bool {
        let everywhere = flow.strangers.as_ref().is_some_and(|s| s.everywhere);
        site != usize::MAX && (everywhere || self.asked_at.contains(&site))
    }

    /// Whether a call makes a coroutine that keeps a record of its calls.
    pub fn begins_record(&self, site: usize) -> bool {
        self.recorded.contains(&site)
    }

    /// Whether it may after some operation of a block.
    pub fn may_leave(&self, flow: &Flow<'_>, block: &Block) -> bool {
        let everywhere = flow.strangers.as_ref().is_some_and(|s| s.everywhere);
        everywhere || block.has_any(&self.left_at)
    }

    /// Whether it may within an expression.
    pub fn leaves_in(&self, flow: &Flow<'_>, e: &Expr) -> bool {
        let mut found = self.leaves(flow, e.id);
        e.children(&mut |child| found = found || self.leaves_in(flow, child));
        found
    }

    /// Whether compiled code knows all that an operation may call, and says so to the runtime, which would look at
    /// everything itself.
    pub fn vouches(&self, flow: &Flow<'_>, site: usize) -> bool {
        let Some(strangers) = &flow.strangers else {
            return false;
        };
        let known = self.calls.contains_key(&site)
            || strangers.sites.contains(&site)
            || strangers.stores.contains(&site);
        known && !self.unsure.contains(&site)
    }

    /// Whether a function reaches its own object through its name.
    pub fn names_itself(&self, flow: &Flow<'_>, f: FuncId, v: VarId) -> bool {
        flow.hir.funcs[f].own_name == Some(v) && flow.hir.vars[v].writes == 0
    }

    // --- effects --------------------------------------------------------------------------------------------

    fn find_effects(&mut self, flow: &Flow<'_>) {
        let count = flow.hir.funcs.len();
        let mut edges: Vec<Vec<FuncId>> = vec![Vec::new(); count];
        let mut looped: Vec<Vec<(usize, Vec<usize>)>> = Vec::new();
        for (f, func) in flow.hir.funcs.iter().enumerate() {
            let mut sites = Vec::new();
            let mut loops = Vec::new();
            if flow.infos[f].reached || (f == flow.anyone && !flow.infos[f].callers.is_empty()) {
                sites_of(&func.body, &mut sites, &mut loops);
            }
            for e in &sites {
                edges[f].extend(self.calls.get(&e.site).into_iter().flatten());
                self.funcs[f].allocates |= self.allocates_at(flow, e);
                self.funcs[f].writes |= e.expr.is_some_and(|e| writes_at(flow, e));
                self.funcs[f].collects |= collects_at(flow, e);
                self.funcs[f].yields |= flow.yields.contains(&e.site);
            }
            looped.push(loops);
        }
        self.find_recursion(&edges);
        if let Some(strangers) = &flow.strangers {
            // Whoever calls a function nobody knows may be called by it.
            for (f, func) in flow.hir.funcs.iter().enumerate() {
                self.funcs[f].recursive |= func.body.has_any(&strangers.meetings);
            }
        }
        self.spread(&edges, |f| &mut f.allocates);
        self.spread(&edges, |f| &mut f.writes);
        self.spread(&edges, |f| &mut f.yields);
        self.find_polling_loops(flow, &looped);
        self.spread(&edges, |f| &mut f.collects);
        let sites: Vec<usize> = self.calls.keys().copied().collect();
        for site in sites {
            if self.calls[&site].iter().any(|f| self.funcs[*f].collects) {
                self.polls.insert(site);
            } else {
                self.polls.remove(&site);
            }
        }
        for (f, func) in flow.hir.funcs.iter().enumerate() {
            let mut sites = Vec::new();
            if flow.infos[f].reached {
                sites_of(&func.body, &mut sites, &mut Vec::new());
            }
            for e in &sites {
                if collects_at(flow, e) {
                    self.polls.insert(e.site);
                } else if !self.calls.contains_key(&e.site) && !e.is_loop {
                    self.polls.remove(&e.site);
                }
            }
        }
        let mut next: Vec<FuncId> = flow
            .bodies
            .iter()
            .copied()
            .filter(|f| self.funcs[*f].yields)
            .collect();
        while let Some(f) = next.pop() {
            if !std::mem::replace(&mut self.funcs[f].twin, true) {
                next.extend(edges[f].iter().filter(|g| self.funcs[**g].yields));
            }
        }
    }

    /// A loop that may allocate collects where it goes back, a recursive function where it starts. What strangers do in a
    /// metamethod may leave as much behind as a call.
    fn find_polling_loops(&mut self, flow: &Flow<'_>, looped: &[Vec<(usize, Vec<usize>)>]) {
        let strange = flow.strangers.as_ref().map(|strangers| &strangers.sites);
        for (f, loops) in looped.iter().enumerate() {
            for (id, inside) in loops {
                let allocates = inside.iter().any(|site| {
                    let mut called = self.calls.get(site).into_iter().flatten();
                    self.polls.contains(site)
                        || strange.is_some_and(|sites| sites.contains(site))
                        || called.any(|g| self.funcs[*g].allocates)
                });
                if allocates {
                    self.polls.insert(*id);
                    self.funcs[f].collects = true;
                }
            }
            if self.funcs[f].recursive && self.funcs[f].allocates {
                self.funcs[f].collects = true;
            }
        }
    }

    /// Passes an effect of functions on to their callers.
    fn spread(&mut self, edges: &[Vec<FuncId>], effect: impl Fn(&mut FuncPlan) -> &mut bool) {
        let mut callers: Vec<Vec<FuncId>> = vec![Vec::new(); edges.len()];
        for (f, callees) in edges.iter().enumerate() {
            for callee in callees {
                callers[*callee].push(f);
            }
        }
        let mut next: Vec<FuncId> = (0..edges.len())
            .filter(|f| *effect(&mut self.funcs[*f]))
            .collect();
        while let Some(f) = next.pop() {
            for caller in &callers[f] {
                if !std::mem::replace(effect(&mut self.funcs[*caller]), true) {
                    next.push(*caller);
                }
            }
        }
    }

    /// Marks the functions on a cycle of calls (Tarjan's algorithm, without recursion).
    fn find_recursion(&mut self, edges: &[Vec<FuncId>]) {
        let count = edges.len();
        let (mut index, mut low, mut on_stack) =
            (vec![0; count], vec![0; count], vec![false; count]);
        let (mut counter, mut stack) = (0, Vec::new());
        for start in 0..count {
            if index[start] != 0 {
                continue;
            }
            let mut work = vec![(start, 0)];
            while let Some((f, edge)) = work.pop() {
                if edge == 0 {
                    counter += 1;
                    (index[f], low[f], on_stack[f]) = (counter, counter, true);
                    stack.push(f);
                } else {
                    let child = edges[f][edge - 1];
                    if on_stack[child] {
                        low[f] = low[f].min(low[child]);
                    }
                }
                if let Some(&next) = edges[f].get(edge) {
                    work.push((f, edge + 1));
                    if index[next] == 0 {
                        work.push((next, 0));
                    }
                    continue;
                }
                if low[f] == index[f] {
                    let at = stack
                        .iter()
                        .rposition(|g| *g == f)
                        .expect("pushed when met");
                    let cycle = stack.split_off(at);
                    for g in &cycle {
                        on_stack[*g] = false;
                        self.funcs[*g].recursive = cycle.len() > 1 || edges[f].contains(&f);
                    }
                }
            }
        }
    }

    /// Whether an expression itself makes something the collector owns.
    fn allocates_at(&mut self, flow: &Flow<'_>, e: &Site<'_>) -> bool {
        let Some(e) = e.expr else {
            return false;
        };
        let allocates = match &e.kind {
            Kind::Table(_) => true,
            Kind::Func(f) => self.funcs[*f].index.is_none(),
            _ => writes_at(flow, e),
        };
        if allocates {
            self.polls.insert(e.id);
        }
        allocates
    }

    /// Whether an expression may suspend the coroutine it runs in.
    pub fn suspends(&self, flow: &Flow<'_>, site: usize) -> bool {
        flow.yields.contains(&site)
            || self
                .calls
                .get(&site)
                .is_some_and(|fs| fs.iter().any(|f| self.funcs[*f].yields))
    }

    // --- shadow stack ---------------------------------------------------------------------------------------

    /// Whether somebody may see, while a statement of a function that can be left runs, what the collector took: the
    /// program, or strangers, which may have weak tables and finalizers of their own.
    pub fn shows(&self, flow: &Flow<'_>, statement: &Stat) -> bool {
        let everywhere = flow.strangers.as_ref().is_some_and(|s| s.everywhere);
        self.lexical || everywhere || statement.has_any(&self.left_at)
    }

    /// Gives a slot to every variable whose object must survive a collection between a store and a later read.
    fn find_roots(&mut self, flow: &Flow<'_>) {
        let everywhere = flow.strangers.as_ref().is_some_and(|s| s.everywhere);
        let mut looks: Vec<usize> = self.left_at.iter().copied().collect();
        looks.sort_unstable();
        let looks = (!self.lexical && !everywhere).then_some(&looks[..]);
        let vars = &flow.hir.vars[..];
        let replaced: HashSet<VarId> = vars.iter().filter_map(|var| var.replaces).collect();
        for (f, func) in flow.hir.funcs.iter().enumerate() {
            if !self.funcs[f].collects || !flow.infos[f].reached {
                continue;
            }
            let exits = self.funcs[f].exits;
            let lexical = (self.lexical || exits).then_some(vars);
            // What it is called with, and what it captured: that stays until it ends.
            let given = func.params.iter().chain(&self.funcs[f].ups).copied();
            let given: Vec<VarId> = given.filter(|var| !replaced.contains(var)).collect();
            let kept: Vec<VarId> = if exits {
                given.clone()
            } else if self.lexical {
                func.params
                    .iter()
                    .copied()
                    .filter(|var| !replaced.contains(var) && self.vars[*var].ty.may_be_lost())
                    .collect()
            } else {
                Vec::new()
            };
            let hold = Hold {
                lexical,
                looks,
                only_losable: (self.lexical && !exits).then_some(&self.vars[..]),
            };
            let lives = self.lives_of(flow, f, hold, &kept);
            let mut polls = Vec::new();
            sites_of(&func.body, &mut polls, &mut Vec::new());
            polls.retain(|poll| self.polls.contains(&poll.site));
            // A loop's own poll is told what is live; only calls need the shadow stack.
            let calls = polls.iter().filter(|poll| !poll.is_loop);
            let mut events: Vec<usize> = calls.map(|poll| poll.site).collect();
            events.sort_unstable();
            let mut roots = HashMap::default();
            for &(v, (start, end)) in &lives {
                let plan = &self.vars[v];
                let holds =
                    plan.ty.has(HEAP) && plan.repr == Repr::Value && !self.is_pinned(&plan.ty);
                if !holds && plan.store != Store::Cell || matches!(plan.store, Store::Static(_)) {
                    continue;
                }
                // A parameter is there before the first expression, whatever that is numbered.
                let next = events.partition_point(|e| *e <= start && start > 0);
                if events.get(next).is_some_and(|e| *e < end) {
                    roots.insert(v, roots.len());
                }
            }
            if flow.strangers.is_some() && looks.is_some() {
                let scopes = self.lives_of(
                    flow,
                    f,
                    Hold {
                        lexical: Some(vars),
                        looks: None,
                        only_losable: None,
                    },
                    &given,
                );
                if self.is_hasty(f, &polls, &roots, (&lives, &scopes)) {
                    self.hasty.push(f);
                }
            }
            self.funcs[f].root_of = roots;
            self.funcs[f].last = lives.into_iter().map(|(v, (_, end))| (v, end)).collect();
        }
    }

    /// From where to where a function needs each of its variables, by their numbers. `hold` is that of [`Lives`]; what
    /// `kept` hold is needed until the function ends.
    fn lives_of(&self, flow: &Flow<'_>, f: FuncId, hold: Hold<'_>, kept: &[VarId]) -> Vec<Lived> {
        let func = &flow.hir.funcs[f];
        let given = func.params.iter().chain(&self.funcs[f].ups);
        let mut lives = Lives {
            funcs: &flow.hir.funcs,
            lexical: hold.lexical,
            looks: hold.looks,
            only_losable: hold.only_losable,
            vars: given.map(|var| (*var, (0, 0))).collect(),
            now: 0,
        };
        lives.block(&func.body);
        kept.iter().for_each(|var| lives.hold(*var, lives.now + 1));
        let mut lives: Vec<_> = lives.vars.into_iter().collect();
        lives.sort_unstable();
        lives
    }

    /// Whether a function leaves to the collector what a variable holds before the variable's block ends: it is in no
    /// slot, and not needed any more (`lives`) at a poll before the end of its scope (`scopes`). Or the function itself,
    /// which only its caller may hold, who is done with it.
    fn is_hasty(
        &self,
        f: FuncId,
        polls: &[Site<'_>],
        roots: &HashMap<VarId, usize>,
        (lives, scopes): (&[Lived], &[Lived]),
    ) -> bool {
        let is_held =
            !self.funcs[f].ups.is_empty() || self.is_pinned(&Ty::obj(FUNCTION + f as Obj));
        let mut others = lives.iter().zip(scopes).filter(|((v, _), _)| {
            let plan = &self.vars[*v];
            let is_static = matches!(plan.store, Store::Static(_));
            let is_kept = is_static || self.is_pinned(&plan.ty) || roots.contains_key(v);
            !is_kept && plan.ty.may_be_lost()
        });
        !is_held && !polls.is_empty()
            || others.any(|((_, (start, end)), (_, (_, until)))| {
                polls.iter().any(|poll| {
                    let is_needed = poll.site < *end || poll.is_loop && poll.site == *end;
                    (*start == 0 || poll.site > *start) && !is_needed && poll.site < *until
                })
            })
    }
}

/// A variable, and from where to where it is needed.
type Lived = (VarId, (usize, usize));

/// The classes in sets: those one expression can meet are in one set, and so are the metatables of a set's tables, and
/// what the `__index` of a set's tables name.
fn families(flow: &Flow<'_>) -> Vec<Vec<ClassId>> {
    fn root(family: &mut [ClassId], mut c: ClassId) -> ClassId {
        while family[c] != c {
            family[c] = family[family[c]];
            c = family[c];
        }
        c
    }
    let mut family: Vec<ClassId> = (0..flow.classes.len()).collect();
    let unite = |family: &mut [ClassId], classes: &[ClassId]| {
        let mut changed = false;
        for pair in classes.windows(2) {
            let (a, b) = (root(family, pair[0]), root(family, pair[1]));
            family[a] = b;
            changed |= a != b;
        }
        changed
    };
    // What a field or an element holds meets nobody before some expression reads it.
    let passed = flow.infos.iter().flat_map(|info| {
        info.results
            .iter()
            .chain([&info.rest, &info.extra, &info.env])
    });
    let places = flow
        .vars
        .iter()
        .chain(passed)
        .map(|loc| &flow.locs[*loc].ty);
    let lists = flow
        .many
        .values()
        .flat_map(|many| many.vals.iter().chain(&many.rest));
    for ty in flow
        .types
        .iter()
        .chain(&flow.seen)
        .chain(flow.callees.values())
        .chain(places)
        .chain(lists)
    {
        unite(&mut family, &flow.classes_of(ty));
    }
    let live: Vec<ClassId> = (0..flow.classes.len())
        .filter(|c| flow.class(*c) == *c)
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        // One class each family's metatables, and their `__index` tables, belong to.
        let (mut metas, mut targets) = (HashMap::default(), HashMap::default());
        for &c in &live {
            let index = flow.find_field(c, b"__index");
            for (met, loc) in [
                (&mut metas, Some(flow.classes[c].meta)),
                (&mut targets, index),
            ] {
                let mut classes = loc
                    .map(|loc| flow.classes_of(&flow.locs[loc].ty))
                    .unwrap_or_default();
                if let Some(&first) = classes.first() {
                    classes.push(*met.entry(root(&mut family, c)).or_insert(first));
                    changed |= unite(&mut family, &classes);
                }
            }
        }
    }
    let mut members: HashMap<ClassId, Vec<ClassId>> = HashMap::default();
    for c in live {
        members.entry(root(&mut family, c)).or_default().push(c);
    }
    let mut families: Vec<_> = members.into_values().collect();
    families.sort_unstable();
    families
}

/// Whether there is only ever one of a captured variable. One the program can see collected is its closures' instead,
/// unless it is a chunk's.
fn is_static(flow: &Flow<'_>, v: VarId, lexical: bool) -> bool {
    let var = &flow.hir.vars[v];
    flow.infos[var.func].once
        && !var.in_loop
        && (!lexical || flow.hir.funcs[var.func].parent.is_none())
}

/// Functions whose objects may appear in a weak table, or escape to strangers in a program with weak tables.
fn find_weak_funcs(flow: &Flow<'_>) -> HashSet<FuncId> {
    if flow.strangers.is_some() {
        return (0..flow.hir.funcs.len())
            .filter(|&f| flow.infos[f].reached)
            .collect();
    }
    let mut found = HashSet::default();
    let mut all_funcs = false;
    let mut note = |ty: &Ty| {
        if ty.has(FUNC) && ty.functions().is_empty() {
            all_funcs = true;
            return;
        }
        for &f in ty.functions() {
            if f < BUILTIN {
                found.insert((f - FUNCTION) as FuncId);
            }
        }
    };
    for (c, class) in flow.classes.iter().enumerate() {
        if flow.class(c) != c {
            continue;
        }
        let meta = &flow.locs[class.meta].ty;
        if !(flow.is_weak(c) || meta.has(TABLE) && meta.classes().len() == 0) {
            continue;
        }
        for loc in [class.elem, class.all, class.other, class.keys, class.named] {
            note(&flow.locs[loc].ty);
        }
        for (_, loc) in &class.fields {
            note(&flow.locs[*loc].ty);
        }
    }
    if all_funcs {
        return (0..flow.hir.funcs.len())
            .filter(|&f| flow.infos[f].reached)
            .collect();
    }
    found
}

/// Whether the program may have finalizers or weak tables: under those names, or in a metatable with computed ones.
fn watches_collection(flow: &Flow<'_>) -> bool {
    let ty = |loc: usize| &flow.locs[loc].ty;
    let named = |class: &super::flow::Class| {
        let mut fields = class
            .fields
            .iter()
            .filter(|(_, loc)| !flow.locs[*loc].ty.is_bottom());
        fields.any(|(name, _)| matches!(&name[..], b"__gc" | b"__mode"))
    };
    // Only userdata have finalizers.
    let computed = |m: ClassId| {
        flow.classes[m].dynamic && ty(flow.classes[m].named).has(ty::FUNC | ty::TABLE | ty::USER)
    };
    let mut finalizers = flow.classes_of(ty(flow.classes[0].meta));
    finalizers.retain(|m| !flow.is_strange(*m));
    let mut live = (0..flow.classes.len()).filter(|c| flow.class(*c) == *c);
    flow.classes.iter().any(named)
        || finalizers.into_iter().any(computed)
        || live.any(|c| flow.is_weak(c))
}

/// An expression, a loop's end, or a `for`'s iterator: a place where something may happen.
pub struct Site<'a> {
    pub site: usize,
    pub expr: Option<&'a Expr>,
    pub is_loop: bool,
}

/// Lists the sites of a block in order, and those inside each loop.
fn sites_of<'a>(block: &'a Block, out: &mut Vec<Site<'a>>, loops: &mut Vec<(usize, Vec<usize>)>) {
    fn expr<'a>(e: &'a Expr, out: &mut Vec<Site<'a>>) {
        e.children(&mut |child| expr(child, out));
        out.push(Site {
            site: e.id,
            expr: Some(e),
            is_loop: false,
        });
    }
    let mut ends = Vec::new();
    for (i, statement) in block.statements.iter().enumerate() {
        let from = out.len();
        ends.extend(block.loop_at(i).map(|id| (id, from)));
        statement.parts(&mut |part| match part {
            Part::Expr(e) => expr(e, out),
            Part::Block(b) => {
                // The iterator is called before each round of the body.
                if let Stat::GenericFor { step, .. } = statement {
                    out.push(Site {
                        site: *step,
                        expr: None,
                        is_loop: false,
                    });
                }
                sites_of(b, out, loops);
            }
        });
        if let Stat::While { id, .. }
        | Stat::Repeat { id, .. }
        | Stat::NumericFor { id, .. }
        | Stat::GenericFor { id, .. } = statement
        {
            end_loop((*id, from), out, loops);
        }
    }
    ends.into_iter().for_each(|end| end_loop(end, out, loops));
}

fn end_loop(
    (id, from): (usize, usize),
    out: &mut Vec<Site<'_>>,
    loops: &mut Vec<(usize, Vec<usize>)>,
) {
    loops.push((id, out[from..].iter().map(|s| s.site).collect()));
    out.push(Site {
        site: id,
        expr: None,
        is_loop: true,
    });
}

/// Whether an expression by itself may make text.
fn writes_at(flow: &Flow<'_>, e: &Expr) -> bool {
    match &e.kind {
        Kind::Concat(_) => true,
        Kind::Call(callee, _) => calls_builtin(&flow.types[callee.id]),
        Kind::Method(..) => flow.callees.get(&e.id).is_some_and(calls_builtin),
        _ => false,
    }
}

fn calls_builtin(callee: &Ty) -> bool {
    let mut builtins = callee.functions().iter().filter(|f| **f >= BUILTIN);
    builtins.any(|f| match lib::describe(Value::func(f - BUILTIN)) {
        // Numbers in, numbers out, but for one that writes digits.
        Some(("bit", name)) => name == "tohex",
        Some(("math", _)) => false,
        Some((
            _,
            "type" | "rawequal" | "rawget" | "ipairs" | "pairs" | "next" | "select" | "byte"
            | "len",
        )) => false,
        _ => true,
    })
}

/// The calls of `coroutine.yield` that can be of nothing else.
fn waits_in_sight(flow: &Flow<'_>) -> HashSet<usize> {
    let mut sites = Vec::new();
    for func in &flow.hir.funcs {
        sites_of(&func.body, &mut sites, &mut Vec::new());
    }
    let calls = sites.iter().filter_map(|site| {
        let callee = match &site.expr?.kind {
            Kind::Call(callee, _) => &flow.types[callee.id],
            Kind::Method(..) => flow.callees.get(&site.site)?,
            _ => return None,
        };
        let function = callee.without(NIL).single()?.checked_sub(BUILTIN)?;
        let waits = lib::coroutine::waits(Value::func(function));
        (waits && !flow.is_untold(site.site)).then_some(site.site)
    });
    calls.collect()
}

/// Whether an expression itself runs the collector, or code the analysis does not follow call by call.
fn collects_at(flow: &Flow<'_>, e: &Site<'_>) -> bool {
    flow.yields.contains(&e.site) || flow.collects.contains(&e.site)
}

/// Options controlling when [`Lives`] extends a variable's live range until the end of its block.
struct Hold<'a> {
    lexical: Option<&'a [Var]>,
    looks: Option<&'a [usize]>,
    only_losable: Option<&'a [VarPlan]>,
}

/// From where to where each variable of a function is needed, in expression numbers.
struct Lives<'a> {
    funcs: &'a [Func],
    vars: HashMap<VarId, (usize, usize)>,
    /// The last expression passed.
    now: usize,
    /// The program's variables, when each is needed until its block ends or an assignment replaces it.
    lexical: Option<&'a [Var]>,
    /// The operations in which somebody may see what the collector took, in ascending order; any if not given.
    looks: Option<&'a [usize]>,
    /// When set, lexical holding extends only variables that a weak table or finalizer can observe collected.
    only_losable: Option<&'a [VarPlan]>,
}

impl Lives<'_> {
    fn declare(&mut self, var: VarId) {
        self.vars.insert(var, (self.now, self.now));
    }

    fn expr(&mut self, e: &Expr) {
        let used = match &e.kind {
            Kind::Var(var) => std::slice::from_ref(var),
            // A closure takes what it captures when it is made.
            Kind::Func(f) => &self.funcs[*f].captures,
            _ => &[],
        };
        for var in used {
            if let Some((_, end)) = self.vars.get_mut(var) {
                *end = (*end).max(e.id);
            }
        }
        e.children(&mut |child| self.expr(child));
        self.now = self.now.max(e.id);
    }

    fn block(&mut self, block: &Block) {
        let mut loops = Vec::new();
        for (i, statement) in block.statements.iter().enumerate() {
            loops.extend(block.loop_at(i).map(|id| (id, self.now)));
            self.statement(statement);
        }
        for (id, before) in loops {
            self.end_loop(id, before);
        }
        let Some(all) = self.lexical else {
            return;
        };
        // Where a value goes with an assignment, a new variable begins.
        let mut ends: HashMap<VarId, usize> = HashMap::default();
        for statement in block.statements.iter().rev() {
            if let Stat::Local { vars, .. } = statement {
                for var in vars.iter().rev() {
                    let end = ends.remove(var).unwrap_or(self.now + 1);
                    self.hold(*var, end);
                    let start = self.vars[var].0;
                    ends.extend(all[*var].replaces.map(|old| (old, start)));
                }
            }
        }
        // Those the block itself did not declare: parameters, and what a loop counts.
        for (var, end) in ends {
            self.hold(var, end);
        }
    }

    /// Has a variable's value stay until some time, if somebody may look between its last use and that.
    fn hold(&mut self, var: VarId, until: usize) {
        if let Some(plans) = self.only_losable
            && !plans[var].ty.may_be_lost()
        {
            return;
        }
        let Some((_, end)) = self.vars.get_mut(&var) else {
            return;
        };
        let looked_at = self.looks.is_none_or(|looks| {
            let next = looks.partition_point(|look| look < end);
            looks.get(next).is_some_and(|look| *look < until)
        });
        if looked_at {
            *end = until;
        }
    }

    fn statement(&mut self, statement: &Stat) {
        let before = self.now;
        match statement {
            Stat::Local { vars, values } => {
                values.iter().for_each(|e| self.expr(e));
                vars.iter().for_each(|v| self.declare(*v));
            }
            Stat::NumericFor {
                var,
                range,
                body,
                id,
                ..
            } => {
                range.iter().for_each(|e| self.expr(e));
                self.declare(*var);
                self.block(body);
                self.end_loop(*id, before);
            }
            Stat::GenericFor {
                vars,
                values,
                body,
                step,
                id,
                ..
            } => {
                values.iter().for_each(|e| self.expr(e));
                self.now = *step;
                vars.iter().for_each(|v| self.declare(*v));
                self.block(body);
                self.end_loop(*id, before);
            }
            _ => {
                statement.parts(&mut |part| match part {
                    Part::Block(b) => self.block(b),
                    Part::Expr(e) => self.expr(e),
                });
                if let Stat::While { id, .. } | Stat::Repeat { id, .. } = statement {
                    self.end_loop(*id, before);
                }
            }
        }
    }

    /// What a loop reads of the variables around it, it reads again after it goes back.
    fn end_loop(&mut self, id: usize, before: usize) {
        self.now = id;
        for (start, end) in self.vars.values_mut() {
            if *start <= before && *end > before {
                *end = self.now;
            }
        }
    }
}
