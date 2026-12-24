//! What the ahead-of-time compiler (`luagee_aot`) shares with the interpreter: the parser and its tree, and the pure
//! kernels of the standard library (patterns, number formatting, UTF-8, the random stream,
//! the binary form of values). Internal to this
//! workspace: no part of the public API, and free to change in any release.

pub use crate::ast::{BinOp, Block, Expr, ExprKind, Field, FunctionBody, Name, Statement, UnOp};
pub use crate::module_name::shown;
pub use crate::stdlib::Random;
pub use crate::stdlib::base::{chunk_id, module_name, parse_in_base};
pub use crate::stdlib::pattern::{
    Capture, CaptureBuf, FirstItem, ItemPred, Matcher, PatternError, is_plain,
};
pub use crate::stdlib::string::{
    Rendered, Spec, knuth_morris_pratt, parse_spec, quoted_byte, render_number, run_find,
};
pub use crate::stdlib::utf8::{CHAR_PATTERN, is_cont, posrelat, utf8_decode};
pub use crate::stdlib::wire;

use crate::fuel::Fuel;
use crate::parser::ParseError;
use crate::{Limit, Limits};

/// A chunk's tree.
pub struct Tree {
    pub block: Block,
    pub end_line: u32,
    /// The bytes its nodes are counted as.
    pub size: usize,
}

/// Parses a chunk the interpreter has already accepted. Its tree may take what the limit on memory allows.
///
/// # Errors
///
/// The line and Lua's words for a source that does not parse.
pub fn parse(source: &[u8], limits: &Limits) -> Result<Tree, (u32, String)> {
    let mut fuel = Fuel {
        left: u64::MAX,
        limit: Limit::FuelPerCall,
    };
    let parsed = crate::parser::parse(
        source,
        limits.syntax_depth,
        limits.string_length,
        limits.memory,
        &mut fuel,
    );
    match parsed {
        Ok(chunk) => Ok(Tree {
            block: chunk.block,
            end_line: chunk.end_line,
            size: chunk.size,
        }),
        Err(ParseError::Syntax(error)) => Err((error.line, error.message)),
        Err(ParseError::Limit(limit)) => Err((0, limit.to_string())),
    }
}
