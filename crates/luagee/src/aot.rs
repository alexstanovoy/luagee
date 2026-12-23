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

/// Parses a chunk the interpreter has already accepted: its tree and the line it ends on.
///
/// # Errors
///
/// The line and Lua's words for a source that does not parse.
pub fn parse(source: &[u8], limits: &Limits) -> Result<(Block, u32), (u32, String)> {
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
        Ok(chunk) => Ok((chunk.block, chunk.end_line)),
        Err(ParseError::Syntax(error)) => Err((error.line, error.message)),
        Err(ParseError::Limit(limit)) => Err((0, limit.to_string())),
    }
}
