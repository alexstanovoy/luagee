//! Source text to tokens, as LuaJIT reads Lua 5.1: its number syntax, its string escapes (`\x`, `\z`, `\u{...}`)
//! and `goto`.

use luagee_core::work::{Work, WorkSink};
use luagee_core::{number, shown};

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Name(Box<[u8]>),
    String(Box<[u8]>),
    Number(f64),
    And,
    Break,
    Do,
    Else,
    Elseif,
    End,
    False,
    For,
    Function,
    If,
    In,
    Local,
    Nil,
    Not,
    Or,
    Repeat,
    Return,
    Then,
    True,
    Until,
    While,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Hash,
    Equal,
    NotEqual,
    LessEqual,
    GreaterEqual,
    Less,
    Greater,
    Assign,
    LeftParen,
    RightParen,
    LeftBrace,
    RightBrace,
    LeftBracket,
    RightBracket,
    DoubleColon,
    Semicolon,
    Colon,
    Comma,
    Dot,
    Concat,
    Dots,
    Eof,
}

/// A syntax error: the line and Lua's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub line: u32,
    pub message: String,
}

pub struct Lexer<'a> {
    source: &'a [u8],
    at: usize,
    pub line: u32,
    /// Where the token read last begins in the source.
    pub start: usize,
    /// The longest string literal or identifier the lexer may build, in bytes.
    max_string: usize,
    /// Peak byte length of any identifier or string literal scanned so far.
    pub max_string_seen: usize,
    /// Pending `(len, line)` frontier entries since the parser last drained them.
    string_events: Vec<(usize, u32)>,
    /// Whether to record string-length frontier entries (enabled only for ahead-of-time compilation).
    pub(crate) records: bool,
}

fn keyword(name: &[u8]) -> Option<Token> {
    Some(match name {
        b"and" => Token::And,
        b"break" => Token::Break,
        b"do" => Token::Do,
        b"else" => Token::Else,
        b"elseif" => Token::Elseif,
        b"end" => Token::End,
        b"false" => Token::False,
        b"for" => Token::For,
        b"function" => Token::Function,
        b"if" => Token::If,
        b"in" => Token::In,
        b"local" => Token::Local,
        b"nil" => Token::Nil,
        b"not" => Token::Not,
        b"or" => Token::Or,
        b"repeat" => Token::Repeat,
        b"return" => Token::Return,
        b"then" => Token::Then,
        b"true" => Token::True,
        b"until" => Token::Until,
        b"while" => Token::While,
        _ => return None,
    })
}

/// LuaJIT's identifier characters: ASCII letters, digits, `_`, and every byte from 0x80 (UTF-8 in names).
fn is_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

impl<'a> Lexer<'a> {
    #[must_use]
    pub fn new(source: &'a [u8], max_string: usize) -> Lexer<'a> {
        // LuaJIT skips a leading UTF-8 BOM before looking for a shebang.
        let mut at = if source.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        };
        if source[at..].starts_with(b"#!") {
            at += source[at..]
                .iter()
                .position(|&c| matches!(c, b'\n' | b'\r'))
                .unwrap_or(source.len() - at);
        }
        Lexer {
            source,
            at,
            line: 1,
            start: at,
            max_string,
            max_string_seen: 0,
            string_events: Vec::new(),
            records: false,
        }
    }

    /// Drains any new string-length frontier `(len, line)` entries recorded since the last drain.
    pub fn take_string_events(&mut self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.string_events.drain(..)
    }

    fn record_string_len(&mut self, len: usize) {
        if len > self.max_string_seen {
            self.max_string_seen = len;
            if !self.records {
                return;
            }
            let line = self.line;
            if let Some(last) = self.string_events.last_mut()
                && last.1 == line
            {
                last.0 = len;
            } else {
                self.string_events.push((len, line));
            }
        }
    }

    /// The source text of the token read last.
    #[must_use]
    pub fn text(&self) -> &'a [u8] {
        &self.source[self.start..self.at]
    }

    fn peek(&self) -> u8 {
        self.source.get(self.at).copied().unwrap_or(0)
    }

    fn peek_at(&self, offset: usize) -> u8 {
        self.source.get(self.at + offset).copied().unwrap_or(0)
    }

    fn at_end(&self) -> bool {
        self.at >= self.source.len()
    }

    fn error(&self, message: impl Into<String>) -> SyntaxError {
        SyntaxError {
            line: self.line,
            message: message.into(),
        }
    }

    /// Consumes a newline (`\n`, `\r`, `\n\r` or `\r\n`) and counts the line.
    fn newline(&mut self) {
        let first = self.peek();
        self.at += 1;
        let second = self.peek();
        if (second == b'\n' || second == b'\r') && second != first {
            self.at += 1;
        }
        self.line += 1;
    }

    /// The next token. It is counted as work (at the fuel a token is paid) where it is read, so that a token read
    /// without being paid for would show in the tests.
    pub fn next_token(&mut self, work: &mut impl WorkSink) -> Result<Token, SyntaxError> {
        let token = self.scan()?;
        work.visit(Work::Steps, crate::parser::TOKEN_FUEL as usize);
        Ok(token)
    }

    fn scan(&mut self) -> Result<Token, SyntaxError> {
        loop {
            self.start = self.at;
            if self.at_end() {
                return Ok(Token::Eof);
            }
            let c = self.peek();
            match c {
                b'\n' | b'\r' => self.newline(),
                b' ' | b'\t' | 0x0b | 0x0c => self.at += 1,
                b'-' if self.peek_at(1) == b'-' => {
                    self.at += 2;
                    if self.peek() == b'[' {
                        if let Some(level) = self.long_bracket_level() {
                            self.long_string(level, false)?;
                            continue;
                        }
                    }
                    while !self.at_end() && self.peek() != b'\n' && self.peek() != b'\r' {
                        self.at += 1;
                    }
                }
                b'[' => {
                    return match self.long_bracket_level() {
                        Some(level) => Ok(Token::String(self.long_string(level, true)?.into())),
                        None if self.peek_at(1) == b'=' => {
                            Err(self.error("invalid long string delimiter"))
                        }
                        None => {
                            self.at += 1;
                            Ok(Token::LeftBracket)
                        }
                    };
                }
                b'"' | b'\'' => return self.short_string(c).map(|s| Token::String(s.into())),
                b'0'..=b'9' => return self.number(),
                b'.' if self.peek_at(1).is_ascii_digit() => return self.number(),
                c if is_name(c) => {
                    let start = self.at;
                    while is_name(self.peek()) && !self.at_end() {
                        self.at += 1;
                    }
                    let name = &self.source[start..self.at];
                    if name.len() > self.max_string {
                        return Err(self.error("string too long"));
                    }
                    self.record_string_len(name.len());
                    return Ok(keyword(name).unwrap_or_else(|| Token::Name(name.into())));
                }
                _ => return self.symbol(),
            }
        }
    }

    fn symbol(&mut self) -> Result<Token, SyntaxError> {
        let c = self.peek();
        let next = self.peek_at(1);
        let (token, length) = match (c, next) {
            (b'=', b'=') => (Token::Equal, 2),
            (b'~', b'=') => (Token::NotEqual, 2),
            (b'<', b'=') => (Token::LessEqual, 2),
            (b'>', b'=') => (Token::GreaterEqual, 2),
            (b':', b':') => (Token::DoubleColon, 2),
            (b'.', b'.') if self.peek_at(2) == b'.' => (Token::Dots, 3),
            (b'.', b'.') => (Token::Concat, 2),
            (b'+', _) => (Token::Plus, 1),
            (b'-', _) => (Token::Minus, 1),
            (b'*', _) => (Token::Star, 1),
            (b'/', _) => (Token::Slash, 1),
            (b'%', _) => (Token::Percent, 1),
            (b'^', _) => (Token::Caret, 1),
            (b'#', _) => (Token::Hash, 1),
            (b'<', _) => (Token::Less, 1),
            (b'>', _) => (Token::Greater, 1),
            (b'=', _) => (Token::Assign, 1),
            (b'(', _) => (Token::LeftParen, 1),
            (b')', _) => (Token::RightParen, 1),
            (b'{', _) => (Token::LeftBrace, 1),
            (b'}', _) => (Token::RightBrace, 1),
            (b']', _) => (Token::RightBracket, 1),
            (b';', _) => (Token::Semicolon, 1),
            (b':', _) => (Token::Colon, 1),
            (b',', _) => (Token::Comma, 1),
            (b'.', _) => (Token::Dot, 1),
            _ => return Err(self.error(format!("unexpected symbol near '{}'", c.escape_ascii()))),
        };
        self.at += length;
        Ok(token)
    }

    /// At `[`: the level of a long bracket `[==[` (and consumes it), or None (consuming nothing).
    fn long_bracket_level(&mut self) -> Option<usize> {
        let mut level = 0;
        while self.peek_at(1 + level) == b'=' {
            level += 1;
        }
        if self.peek_at(1 + level) == b'[' {
            self.at += level + 2;
            Some(level)
        } else {
            None
        }
    }

    fn long_string(&mut self, level: usize, keep: bool) -> Result<Vec<u8>, SyntaxError> {
        let start_line = self.line;
        let mut out = Vec::new();
        if self.peek() == b'\n' || self.peek() == b'\r' {
            self.newline();
        }
        loop {
            if self.at_end() {
                let what = if keep { "string" } else { "comment" };
                return Err(SyntaxError {
                    line: self.line,
                    message: format!(
                        "unfinished long {what} (starting at line {start_line}) near '<eof>'"
                    ),
                });
            }
            let c = self.peek();
            if c == b']'
                && (0..level).all(|i| self.peek_at(1 + i) == b'=')
                && self.peek_at(1 + level) == b']'
            {
                self.at += level + 2;
                return Ok(out);
            }
            if c == b'\n' || c == b'\r' {
                self.newline();
                if keep {
                    out.push(b'\n');
                }
            } else {
                self.at += 1;
                if keep {
                    out.push(c);
                }
            }
            if out.len() > self.max_string {
                return Err(self.error("string too long"));
            }
            self.record_string_len(out.len());
        }
    }

    fn short_string(&mut self, quote: u8) -> Result<Vec<u8>, SyntaxError> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            if out.len() > self.max_string {
                return Err(self.error("string too long"));
            }
            if self.at_end() {
                return Err(self.error("unfinished string near '<eof>'"));
            }
            let c = self.peek();
            match c {
                c if c == quote => {
                    self.at += 1;
                    return Ok(out);
                }
                b'\n' | b'\r' => return Err(self.error("unfinished string")),
                b'\\' => {
                    self.at += 1;
                    self.escape(&mut out)?;
                    self.record_string_len(out.len());
                }
                _ => {
                    out.push(c);
                    self.at += 1;
                    self.record_string_len(out.len());
                }
            }
        }
    }

    fn escape(&mut self, out: &mut Vec<u8>) -> Result<(), SyntaxError> {
        let c = self.peek();
        let simple = match c {
            b'a' => Some(7),
            b'b' => Some(8),
            b'f' => Some(12),
            b'n' => Some(b'\n'),
            b'r' => Some(b'\r'),
            b't' => Some(b'\t'),
            b'v' => Some(11),
            b'\\' => Some(b'\\'),
            b'"' => Some(b'"'),
            b'\'' => Some(b'\''),
            _ => None,
        };
        if let Some(byte) = simple {
            out.push(byte);
            self.at += 1;
            return Ok(());
        }
        match c {
            b'\n' | b'\r' => {
                self.newline();
                out.push(b'\n');
            }
            b'x' => {
                self.at += 1;
                let mut value = 0u32;
                for _ in 0..2 {
                    let digit = (self.peek() as char)
                        .to_digit(16)
                        .ok_or_else(|| self.error("invalid escape sequence"))?;
                    value = value * 16 + digit;
                    self.at += 1;
                }
                out.push(value as u8);
            }
            b'z' => {
                self.at += 1;
                while !self.at_end() {
                    match self.peek() {
                        b'\n' | b'\r' => self.newline(),
                        b' ' | b'\t' | 0x0b | 0x0c => self.at += 1,
                        _ => break,
                    }
                }
            }
            b'u' if self.peek_at(1) == b'{' => {
                self.at += 2;
                let start = self.at;
                let mut code = 0u32;
                while let Some(digit) = (self.peek() as char).to_digit(16) {
                    code = code.saturating_mul(16).saturating_add(digit);
                    self.at += 1;
                }
                if self.at == start || self.peek() != b'}' {
                    return Err(self.error("invalid escape sequence"));
                }
                let character =
                    char::from_u32(code).ok_or_else(|| self.error("invalid escape sequence"))?;
                self.at += 1;
                out.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
            }
            b'0'..=b'9' => {
                let mut value = 0u32;
                for _ in 0..3 {
                    if !self.peek().is_ascii_digit() {
                        break;
                    }
                    value = value * 10 + u32::from(self.peek() - b'0');
                    self.at += 1;
                }
                if value > 255 {
                    return Err(self.error("invalid escape sequence"));
                }
                out.push(value as u8);
            }
            _ if self.at_end() => return Err(self.error("unfinished string near '<eof>'")),
            _ => return Err(self.error("invalid escape sequence")),
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Token, SyntaxError> {
        let start = self.at;
        // LuaJIT's lexer takes every character that can continue a number, then the scanner judges the whole.
        let hex = self.peek() == b'0' && matches!(self.peek_at(1), b'x' | b'X');
        loop {
            let c = self.peek();
            let exponent = if hex { b"pP" } else { b"eE" };
            let signed_exponent = (c == b'+' || c == b'-')
                && self.at > start
                && exponent.contains(&self.source[self.at - 1]);
            if !(signed_exponent || ((is_name(c) || c == b'.') && !self.at_end())) {
                break;
            }
            self.at += 1;
        }
        let text = &self.source[start..self.at];
        // LuaJIT's literals may group digits with underscores (`1_000`); `tonumber` does not take them.
        let digits: Vec<u8> = text.iter().copied().filter(|&c| c != b'_').collect();
        number::parse(&digits)
            .map(Token::Number)
            .ok_or_else(|| self.error(format!("malformed number near '{}'", shown(text))))
    }
}
