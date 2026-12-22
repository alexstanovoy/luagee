//! What code costs in fuel: about one unit for each operation the interpreter would run an instruction for. A function
//! pays for its own code when it is entered, and a loop for its body at the end of each round; what the library does
//! in one call, the runtime charges.

use super::super::hir::{Block, Expr, Kind, Stat};

/// Making a table or a function costs as much as this many operations.
const OBJECT: u32 = 4;

/// The cost of a block's code, without the loops in it.
pub fn block(block: &Block) -> u32 {
    block.statements.iter().map(statement).sum::<u32>().max(1)
}

fn statement(statement: &Stat) -> u32 {
    match statement {
        // One arm runs: the dearest stands for it.
        Stat::If { arms, otherwise } => {
            let tests: u32 = arms.iter().map(|(test, _)| 1 + expression(test)).sum();
            let blocks = arms.iter().map(|(_, block)| block).chain(otherwise);
            tests + blocks.map(block).max().unwrap_or(0)
        }
        Stat::Do(inner) => block(inner),
        Stat::While { .. } | Stat::Repeat { .. } | Stat::Label { .. } => 0,
        Stat::NumericFor { range: values, .. }
        | Stat::GenericFor { values, .. }
        | Stat::Return(values, _) => 1 + list(values),
        Stat::Local { values, .. } => list(values).max(1),
        // An operation leaves its result in the variable it is for.
        Stat::Assign {
            targets, values, ..
        } => (list(targets) + list(values)).max(1),
        Stat::Call(call) => expression(call),
        Stat::Break | Stat::Goto(_) => 1,
    }
}

fn list(expressions: &[Expr]) -> u32 {
    expressions.iter().map(expression).sum()
}

/// The cost of an expression. Constants and variables are where they are needed.
pub fn expression(e: &Expr) -> u32 {
    let own = match e.kind {
        Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_) | Kind::Var(_) | Kind::One(_) => 0,
        Kind::Table(_) | Kind::Func(_) => OBJECT,
        _ => 1,
    };
    let mut inner = 0;
    e.children(&mut |child| inner += expression(child));
    own + inner
}
