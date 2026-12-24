//! What a chunk that was loaded at run time is made into: instructions for a stack machine.
//!
//! A function's variables and the operands of its expressions lie on the runtime's own stack, one above the other, and
//! the number of those below is known at each instruction. So the collector sees all of them at any time, a coroutine
//! can be suspended at any call, and no source, however deeply its expressions nest, needs native stack to run.

use super::super::{Op as Arithmetic, Site, Value};

/// A place on the stack, counted from the function's first variable.
pub(super) type Place = u32;
/// An instruction, by its number.
pub(super) type Target = u32;

/// How many values a list is to have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Want {
    Exactly(u32),
    All,
}

/// Each takes its operands off the stack and leaves its result there, but for the variables, which stay.
#[derive(Clone, Copy, Debug)]
pub(super) enum Op {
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
    /// Puts the values above a table into it, from this number on.
    Items(Place, u32),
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
}

/// Where a new function finds what it captures: among the variables of the one that makes it, or among what that
/// captured itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Capture {
    Local(Place),
    Captured(u32),
}

#[derive(Debug, Default)]
pub(super) struct Function {
    pub ops: Box<[Op]>,
    /// Where each is, and how its operands are written.
    pub sites: Box<[Site]>,
    pub params: u32,
    pub vararg: bool,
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
}

/// What a text takes besides its bytes, and a function besides its instructions: the same on every platform.
const TEXT: usize = 16;
const FUNCTION: usize = 64;

/// What the unit itself takes, where it is shared.
const UNIT: usize = 80;

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Box<[u8]>>() == TEXT);
    assert!(size_of::<Function>() == FUNCTION);
    assert!(size_of::<Unit>() + 2 * size_of::<usize>() == UNIT);
};

impl Unit {
    /// All its bytes but those of its strings, which are objects of their own.
    pub(super) fn size(&self) -> usize {
        let texts = self.texts.iter().map(|text| TEXT + text.len());
        let functions = self.functions.iter().map(|f| {
            FUNCTION
                + f.ops.len() * (size_of::<Op>() + size_of::<Site>())
                + f.captures.len() * size_of::<Capture>()
        });
        UNIT + self.constants.len() * size_of::<Value>()
            + texts.sum::<usize>()
            + functions.sum::<usize>()
    }

    /// What only this keeps alive.
    pub(in super::super) fn children(&self) -> impl Iterator<Item = Value> + '_ {
        self.constants.iter().copied().chain([self.source])
    }
}
