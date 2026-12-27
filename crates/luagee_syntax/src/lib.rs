//! Lua 5.1 / LuaJIT-dialect lexer, parser, syntax tree, scope index, and single-pass static validator shared by
//! `luagee`, `luagee_aot_rt` (under feature `open`), and `luagee_aot`.
#![forbid(unsafe_code)]

pub mod ast;
pub mod check;
pub mod fuel;
pub mod lexer;
pub mod parser;
pub mod scope;

pub use ast::{BinOp, Block, Expr, ExprKind, Field, FunctionBody, Name, Statement, UnOp};
pub use check::{CheckError, MAX_LOCALS, MAX_REGISTERS, parse_and_check, validate};
pub use lexer::{Lexer, SyntaxError, Token};
pub use luagee_core::Fuel;
pub use parser::{CaptureMode, ParseError, ParsedChunk, TOKEN_FUEL, parse, parse_with_work};
pub use scope::ScopeIndex;
