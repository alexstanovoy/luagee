//! What a chunk that was loaded at run time is made into: instructions for a stack machine. The program's own functions
//! are there as such, too, for when their compiled code cannot run ([`own`](super::own)).
//!
//! A function's variables and the operands of its expressions lie on the runtime's own stack, one above the other, and
//! the number of those below is known at each instruction. So the collector sees all of them at any time, a coroutine
//! can be suspended at any call, and no source, however deeply its expressions nest, needs native stack to run.

use super::super::{Op as Arithmetic, Site, Value};

/// A place on the stack, counted from the function's first variable.
pub type Place = u32;
/// An instruction, by its number.
pub type Target = u32;

/// How many values a list is to have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Want {
    Exactly(u32),
    All,
}

/// Each takes its operands off the stack and leaves its result there, but for the variables, which stay.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
    Constant(Value),
    /// The constant string of a number.
    Text(u32),
    Local(Place),
    SetLocal(Place),
    Captured(u32),
    SetCaptured(u32),
    Global(u32),
    SetGlobal(u32),
    /// The function's further arguments.
    Rest(Want),
    Index,
    /// `target[key] = value`: the target and its key lie at the first place, the value at the second. All stay.
    Store(Place, Place),
    /// The method of a name, and below it nothing but the object itself: `object` becomes `method, object`.
    Method(u32),
    Arithmetic(Arithmetic),
    Negate,
    Length,
    Not,
    Equal,
    /// `a < b`, or `a <= b`; of the operands in this order, or the other way around.
    Less {
        or_equal: bool,
        swapped: bool,
    },
    /// Joins so many.
    Concat(u32),
    Jump(Target),
    /// Goes on elsewhere if the value is false.
    Unless(Target),
    /// The value stays, and is the result, if it is this; else it goes, and the next operand decides.
    Decide(bool, Target),
    /// Everything from here on goes.
    Cut(Place),
    /// A list from here on becomes so many values.
    Adjust(Place, u32),
    Table(u32, u32),
    /// Puts the values above a table into it, from this number on (`open` = trailing multi-result).
    Items(Place, u32, bool),
    /// Sets a field of a table: the key and the value go.
    Field(Place),
    Closure(u32),
    /// Calls the function at a place with all that lies above it.
    Call(Place, Want),
    /// The same as the last a function does.
    Tail(Place),
    /// Returns all from here on.
    Return(Place),
    /// Makes numbers of a loop's start, limit and step, and leaves it if there is no round.
    Count(Place, Target),
    /// The next round, if there is one.
    Again(Place, Target),
    /// Calls a loop's iterator for so many values.
    Step(Place, u32),
    /// Leaves the loop once the first is nil; else that is what the iterator is given next.
    Leave(Place, Target),

    // What follows is only in the program's own functions, which do what their compiled code does where it shows.
    /// Pays for the code up to the next one.
    Burn(u32),
    /// Compiled code looks for garbage here.
    Poll,
    /// A variable there is one of: a static value. Where the function that has it runs again, and in what is made there,
    /// it is a variable like any other, which is where it says.
    Static(u32, Capture),
    SetStatic(u32, Capture),
    /// A captured variable all code knows the value of; what is made where it has another captures it as well.
    Fixed(Value, u32),
    /// The function itself.
    Me,
    /// The variable at a place is shared from here on.
    Share(Place),
    /// The value on top becomes that of a captured variable, by its number.
    Check(u32, Whose),
    /// All code takes the variable on top to have this value: functions made here that use it are others if it has not.
    Expect(Value),
    /// Makes one of the program's functions, by its number among those that are made here.
    Function(u32),
    /// Makes a table of the values from a place on, by the number of its form.
    Object(Place, u32),
    /// What the next call makes is of a class with a number, if it calls that function of the library.
    Tell(u32, u32),
    /// The next call is the only one there is of a function.
    Once(u32),
    /// The key below the value on top must be one a table can have.
    Key,
    /// Goes on elsewhere, where a value is that compiled code knows without asking, as long as the function goes by
    /// nothing that is true no more. Only tests leave such a function: it must cost the same then, too.
    Sound(Target),
    /// The module of a name, which its function makes if it is not loaded; for tests as well.
    Module(u32, u32),
}

/// Whose variable a function sets that others see, too.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Whose {
    Own,
    Captured,
}

/// Where a new function finds what it captures: among the variables of the one that makes it, or among what that
/// captured itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Capture {
    Local(Place),
    Captured(u32),
    /// It is the function that makes it.
    Me,
}

/// How one of the program's functions is made.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Made {
    /// Its number, and the one object it is where it is made once.
    pub function: u32,
    pub index: Option<u32>,
    /// What compiled code captures, in its order.
    pub held: Box<[Capture]>,
    /// What else it uses, for one that runs with variables of its own.
    pub others: Box<[Other]>,
}

/// A variable that compiled code finds without looking at the function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Other {
    /// There is one of it, in a static place.
    Static(Capture),
    /// All code knows its value.
    Known(Capture, Value),
}

/// How one of the program's tables is made of the values on the stack: they lie there in the order they are written.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Form {
    /// What its class goes by, and the one table it is where it is made once.
    pub number: u32,
    pub index: Option<u32>,
    /// So many items have their room from the start, also of the list at the end.
    pub whole: u32,
    /// How many places the hash part starts with.
    pub keys: u32,
    /// Compiled code makes it of data, which shows in what is counted.
    pub data: bool,
    pub parts: Box<[Part]>,
    /// The last is a list of any length.
    pub open: bool,
}

/// A value that is an item, or one with its key before it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Item,
    Keyed,
}

#[derive(Debug, Default)]
pub struct Function {
    pub ops: Box<[Op]>,
    /// Where each is, and how its operands are written.
    pub sites: Box<[Site]>,
    /// Where among a table's hash entries each found its key the last time: most tables one meets are made alike.
    pub hints: Box<[std::sync::atomic::AtomicU32]>,
    pub params: u32,
    pub vararg: bool,
    /// Strictly frame-blind as an `xpcall` handler: zero calls, globals, metamethods, allocations, or backward jumps.
    pub frame_blind: bool,
    pub captures: Box<[Capture]>,
    /// 0 for the chunk itself.
    pub line: u32,
    pub end_line: u32,
}

/// A chunk's functions, the first of which is its own.
#[derive(Debug)]
pub struct Unit {
    /// Its number among those there are.
    pub(super) slot: u32,
    /// The chunk's name as given.
    pub(super) source: Value,
    /// The name as positions print it, and how operands are written.
    pub(super) texts: Box<[Box<[u8]>]>,
    pub(super) constants: Box<[Value]>,
    pub(super) functions: Box<[Function]>,
    /// The functions and the tables that one of the program's own makes.
    #[cfg(feature = "open")]
    pub(super) made: Box<[Made]>,
    #[cfg(feature = "open")]
    pub(super) forms: Box<[Form]>,
}

/// What a text takes besides its bytes, and a function besides its instructions: the same on every platform.
#[cfg(feature = "open")]
const TEXT: usize = 16;
pub(super) const FUNCTION: usize = 80;
/// And one of either kind of what a function makes.
pub(super) const MADE: usize = 48;

/// What the unit itself takes, where it is shared.
pub(super) const UNIT: usize = 112;

const _: () = {
    assert!(size_of::<Value>() == 8);
    assert!(size_of::<Op>() == 16);
    assert!(size_of::<Site>() == 16);
    assert!(size_of::<std::sync::atomic::AtomicU32>() == 4);
    assert!(size_of::<Capture>() == 8);
    assert!(size_of::<Other>() == 16);
    assert!(size_of::<Part>() == 1);
};

#[cfg(all(target_pointer_width = "64", feature = "open"))]
const _: () = {
    assert!(size_of::<Box<[u8]>>() == TEXT);
    assert!(size_of::<Function>() == FUNCTION);
    assert!(size_of::<Made>() <= MADE);
    assert!(size_of::<Form>() <= MADE);
    assert!(size_of::<Unit>() + 2 * size_of::<usize>() == UNIT);
};

impl Unit {
    /// All its bytes but those of its strings, which are objects of their own.
    #[cfg(feature = "open")]
    pub(super) fn size(&self) -> usize {
        let texts = self.texts.iter().map(|text| TEXT + text.len());
        let functions = self.functions.iter().map(|f| {
            FUNCTION
                + f.ops.len()
                    * (size_of::<Op>()
                        + size_of::<Site>()
                        + size_of::<std::sync::atomic::AtomicU32>())
                + f.captures.len() * size_of::<Capture>()
        });
        UNIT + self.constants.len() * size_of::<Value>()
            + texts.sum::<usize>()
            + functions.sum::<usize>()
            + self.making()
    }

    /// The same of what says how functions and tables are made.
    #[cfg(feature = "open")]
    fn making(&self) -> usize {
        let made = self.made.iter().map(|made| {
            MADE + made.held.len() * size_of::<Capture>() + made.others.len() * size_of::<Other>()
        });
        let forms = self.forms.iter();
        let forms = forms.map(|form| MADE + form.parts.len() * size_of::<Part>());
        made.sum::<usize>() + forms.sum::<usize>()
    }

    /// Whether function `index` in this unit is strictly frame-blind as an `xpcall` handler.
    pub(in super::super) fn is_frame_blind(&self, index: usize) -> bool {
        self.functions
            .get(index)
            .is_some_and(|function| function.frame_blind)
    }

    /// What only this keeps alive.
    pub(in super::super) fn children(&self) -> impl Iterator<Item = Value> + '_ {
        self.constants.iter().copied().chain([self.source])
    }
}
