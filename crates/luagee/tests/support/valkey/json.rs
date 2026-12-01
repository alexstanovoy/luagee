//! Compact pure-Rust `cjson` Lua library matching Valkey's `lua_cjson` behavior.

use std::sync::{Arc, Mutex};

use luagee::{Error, Lua, LuaError, TableId, Value, Vm};

/// Marker userdata type for `cjson.null`.
struct JsonNull;

#[derive(Clone, Copy)]
enum InvalidNumbers {
    Reject,
    Allow,
    Null,
}

#[derive(Clone, Copy)]
struct JsonConfig {
    encode_keep_buffer: bool,
    encode_max_depth: usize,
    decode_max_depth: usize,
    encode_invalid_numbers: InvalidNumbers,
    decode_invalid_numbers: bool,
    encode_sparse_convert: bool,
    encode_sparse_ratio: usize,
    encode_sparse_safe: usize,
}

impl Default for JsonConfig {
    fn default() -> Self {
        Self {
            encode_keep_buffer: true,
            encode_max_depth: 1000,
            decode_max_depth: 1000,
            encode_invalid_numbers: InvalidNumbers::Reject,
            decode_invalid_numbers: true,
            encode_sparse_convert: false,
            encode_sparse_ratio: 2,
            encode_sparse_safe: 10,
        }
    }
}

/// Builds the `cjson` table (not yet wrapped in readonly protection).
pub fn build_table(lua: &mut Lua) -> Result<(TableId, Value), Error> {
    let config = Arc::new(Mutex::new(JsonConfig::default()));
    let null = lua.userdata(Box::new(JsonNull), None)?;
    lua.pin(null)?;

    let table = lua.vm().new_table().map_err(map_setup_err)?;
    lua.pin(Value::Table(table))?;

    let c = Arc::clone(&config);
    let encode = lua.function(
        "cjson.encode",
        Arc::new(move |vm, args| {
            let val = vm.arg(args, 0);
            let cfg = *c.lock().unwrap();
            let mut out = Vec::new();
            encode_value(vm, val, 0, &cfg, &mut out)?;
            let s = vm.new_string(&out)?;
            vm.results(&[s])
        }),
    )?;

    let c = Arc::clone(&config);
    let decode = lua.function(
        "cjson.decode",
        Arc::new(move |vm, args| {
            let s = vm.check_string(args, 0)?;
            let bytes = vm.bytes(Value::String(s)).unwrap_or_default().to_vec();
            vm.charge_fuel(1 + (bytes.len() / 8) as u64)?;
            let cfg = *c.lock().unwrap();
            let mut parser = Parser {
                bytes: &bytes,
                pos: 0,
                max_depth: cfg.decode_max_depth,
                allow_invalid_numbers: cfg.decode_invalid_numbers,
                null,
            };
            let val = parser.parse_value(vm, 0)?;
            parser.skip_ws();
            if parser.pos != parser.bytes.len() {
                return Err(vm.error("Expected the end but found trailing data"));
            }
            vm.results(&[val])
        }),
    )?;

    let c = Arc::clone(&config);
    let encode_keep_buffer = lua.function(
        "cjson.encode_keep_buffer",
        Arc::new(move |vm, args| {
            let mut cfg = c.lock().unwrap();
            if !args.is_empty() {
                cfg.encode_keep_buffer = vm.arg(args, 0).is_truthy();
            }
            vm.results(&[Value::Boolean(cfg.encode_keep_buffer)])
        }),
    )?;

    let c = Arc::clone(&config);
    let encode_max_depth = lua.function(
        "cjson.encode_max_depth",
        Arc::new(move |vm, args| {
            let mut cfg = c.lock().unwrap();
            if !args.is_empty() {
                let n = vm.check_integer(args, 0)?;
                if n < 1 {
                    return Err(vm.error("bad argument #1 to 'encode_max_depth' (invalid depth)"));
                }
                cfg.encode_max_depth = n as usize;
            }
            vm.results(&[Value::Number(cfg.encode_max_depth as f64)])
        }),
    )?;

    let c = Arc::clone(&config);
    let decode_max_depth = lua.function(
        "cjson.decode_max_depth",
        Arc::new(move |vm, args| {
            let mut cfg = c.lock().unwrap();
            if !args.is_empty() {
                let n = vm.check_integer(args, 0)?;
                if n < 1 {
                    return Err(vm.error("bad argument #1 to 'decode_max_depth' (invalid depth)"));
                }
                cfg.decode_max_depth = n as usize;
            }
            vm.results(&[Value::Number(cfg.decode_max_depth as f64)])
        }),
    )?;

    let c = Arc::clone(&config);
    let encode_invalid_numbers = lua.function(
        "cjson.encode_invalid_numbers",
        Arc::new(move |vm, args| {
            let mut cfg = c.lock().unwrap();
            if !args.is_empty() {
                match vm.arg(args, 0) {
                    Value::Boolean(b) => {
                        cfg.encode_invalid_numbers = if b {
                            InvalidNumbers::Allow
                        } else {
                            InvalidNumbers::Reject
                        };
                    }
                    v @ Value::String(_) => {
                        let s = vm.bytes(v).unwrap_or_default();
                        if s == b"null" {
                            cfg.encode_invalid_numbers = InvalidNumbers::Null;
                        } else {
                            return Err(vm.error("invalid option for encode_invalid_numbers"));
                        }
                    }
                    _ => return Err(vm.error("invalid option for encode_invalid_numbers")),
                }
            }
            let out = match cfg.encode_invalid_numbers {
                InvalidNumbers::Reject => Value::Boolean(false),
                InvalidNumbers::Allow => Value::Boolean(true),
                InvalidNumbers::Null => vm.new_string(b"null")?,
            };
            vm.results(&[out])
        }),
    )?;

    let c = Arc::clone(&config);
    let decode_invalid_numbers = lua.function(
        "cjson.decode_invalid_numbers",
        Arc::new(move |vm, args| {
            let mut cfg = c.lock().unwrap();
            if !args.is_empty() {
                cfg.decode_invalid_numbers = vm.arg(args, 0).is_truthy();
            }
            vm.results(&[Value::Boolean(cfg.decode_invalid_numbers)])
        }),
    )?;

    let c = Arc::clone(&config);
    let encode_sparse_array = lua.function(
        "cjson.encode_sparse_array",
        Arc::new(move |vm, args| {
            let mut cfg = c.lock().unwrap();
            if !args.is_empty() && !matches!(vm.arg(args, 0), Value::Nil) {
                cfg.encode_sparse_convert = vm.arg(args, 0).is_truthy();
            }
            if args.len() >= 2 && !matches!(vm.arg(args, 1), Value::Nil) {
                cfg.encode_sparse_ratio = vm.check_integer(args, 1)?.max(0) as usize;
            }
            if args.len() >= 3 && !matches!(vm.arg(args, 2), Value::Nil) {
                cfg.encode_sparse_safe = vm.check_integer(args, 2)?.max(0) as usize;
            }
            vm.results(&[
                Value::Boolean(cfg.encode_sparse_convert),
                Value::Number(cfg.encode_sparse_ratio as f64),
                Value::Number(cfg.encode_sparse_safe as f64),
            ])
        }),
    )?;

    let entries: &[(&[u8], Value)] = &[
        (b"encode", encode),
        (b"decode", decode),
        (b"encode_keep_buffer", encode_keep_buffer),
        (b"encode_max_depth", encode_max_depth),
        (b"decode_max_depth", decode_max_depth),
        (b"encode_invalid_numbers", encode_invalid_numbers),
        (b"decode_invalid_numbers", decode_invalid_numbers),
        (b"encode_sparse_array", encode_sparse_array),
        (b"null", null),
    ];
    for &(name, val) in entries {
        lua.vm()
            .raw_set_field(table, name, val)
            .map_err(map_setup_err)?;
    }
    lua.unpin(Value::Table(table))?;
    Ok((table, null))
}

fn map_setup_err(err: LuaError) -> Error {
    match err {
        LuaError::Limit(limit) => Error::Limit(limit),
        LuaError::Runtime(_) => Error::Runtime {
            message: "cjson setup failed".to_owned(),
            traceback: Vec::new(),
        },
    }
}

fn encode_value(
    vm: &mut Vm,
    val: Value,
    depth: usize,
    cfg: &JsonConfig,
    out: &mut Vec<u8>,
) -> Result<(), LuaError> {
    vm.charge_fuel(2)?;
    match val {
        Value::Nil => out.extend_from_slice(b"null"),
        Value::Boolean(b) => out.extend_from_slice(if b { b"true" } else { b"false" }),
        Value::Number(n) => encode_number(vm, n, cfg, out)?,
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default().to_vec();
            vm.charge_fuel((bytes.len() / 16) as u64)?;
            encode_string(&bytes, out);
        }
        Value::Userdata(_) if vm.userdata_ref::<JsonNull>(val).is_some() => {
            out.extend_from_slice(b"null");
        }
        Value::Table(t) => encode_table(vm, t, depth, cfg, out)?,
        other => {
            return Err(vm.error(format!(
                "Cannot serialise {}: type not supported",
                other.type_name()
            )));
        }
    }
    Ok(())
}

fn encode_number(vm: &mut Vm, n: f64, cfg: &JsonConfig, out: &mut Vec<u8>) -> Result<(), LuaError> {
    if n.is_nan() || n.is_infinite() {
        match cfg.encode_invalid_numbers {
            InvalidNumbers::Reject => {
                return Err(vm.error("Cannot serialise number: must not be NaN or Infinity"));
            }
            InvalidNumbers::Null => out.extend_from_slice(b"null"),
            InvalidNumbers::Allow => {
                if n.is_nan() {
                    out.extend_from_slice(b"NaN");
                } else if n.is_sign_positive() {
                    out.extend_from_slice(b"Infinity");
                } else {
                    out.extend_from_slice(b"-Infinity");
                }
            }
        }
        return Ok(());
    }
    let formatted = luagee::number::format(n);
    out.extend_from_slice(formatted.as_bytes());
    Ok(())
}

fn encode_string(bytes: &[u8], out: &mut Vec<u8>) {
    out.push(b'"');
    for &b in bytes {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'/' => out.extend_from_slice(b"\\/"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x00..=0x1f | 0x7f => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                out.extend_from_slice(b"\\u00");
                out.push(HEX[(b >> 4) as usize]);
                out.push(HEX[(b & 0x0f) as usize]);
            }
            _ => out.push(b),
        }
    }
    out.push(b'"');
}

fn encode_table(
    vm: &mut Vm,
    table: TableId,
    depth: usize,
    cfg: &JsonConfig,
    out: &mut Vec<u8>,
) -> Result<(), LuaError> {
    let next_depth = depth + 1;
    if next_depth > cfg.encode_max_depth {
        return Err(vm.error(format!(
            "Cannot serialise, excessive nesting ({next_depth})"
        )));
    }

    let mut entries = Vec::new();
    let mut key = Value::Nil;
    let mut all_pos_int = true;
    let mut max_index: usize = 0;

    while let Some((k, v)) = vm.raw_next(table, key)? {
        match k {
            Value::Number(n) => {
                if let Some(i) = luagee::number::to_integer(n) {
                    if i >= 1 {
                        let idx = i as usize;
                        if idx > max_index {
                            max_index = idx;
                        }
                    } else {
                        all_pos_int = false;
                    }
                } else {
                    all_pos_int = false;
                }
            }
            Value::String(_) => {
                all_pos_int = false;
            }
            other => {
                return Err(vm.error(format!(
                    "Cannot serialise {}: table key must be a number or string",
                    other.type_name()
                )));
            }
        }
        entries.push((k, v));
        key = k;
    }

    if entries.is_empty() {
        out.extend_from_slice(b"{}");
        return Ok(());
    }

    let is_array = all_pos_int && max_index > 0 && {
        let sparse = max_index > cfg.encode_sparse_safe
            && cfg.encode_sparse_ratio > 0
            && max_index > entries.len().saturating_mul(cfg.encode_sparse_ratio);
        if sparse && !cfg.encode_sparse_convert {
            return Err(vm.error("Cannot serialise table: excessively sparse array"));
        }
        !sparse
    };

    if is_array {
        out.push(b'[');
        for i in 1..=max_index {
            if i > 1 {
                out.push(b',');
            }
            let v = vm.raw_get(table, Value::Number(i as f64))?;
            encode_value(vm, v, next_depth, cfg, out)?;
        }
        out.push(b']');
    } else {
        out.push(b'{');
        for (idx, (k, v)) in entries.into_iter().enumerate() {
            if idx > 0 {
                out.push(b',');
            }
            match k {
                Value::String(_) => {
                    let bytes = vm.bytes(k).unwrap_or_default().to_vec();
                    encode_string(&bytes, out);
                }
                Value::Number(n) => {
                    let s = luagee::number::format(n);
                    encode_string(s.as_bytes(), out);
                }
                _ => unreachable!("checked above"),
            }
            out.push(b':');
            encode_value(vm, v, next_depth, cfg, out)?;
        }
        out.push(b'}');
    }
    Ok(())
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
    allow_invalid_numbers: bool,
    null: Value,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, vm: &mut Vm, depth: usize) -> Result<Value, LuaError> {
        vm.charge_fuel(2)?;
        self.skip_ws();
        let Some(ch) = self.peek() else {
            return Err(vm.error("Expected value but found T_END"));
        };
        match ch {
            b'{' => self.parse_object(vm, depth),
            b'[' => self.parse_array(vm, depth),
            b'"' => {
                let bytes = self.parse_string(vm)?;
                vm.new_string(&bytes)
            }
            b't' => self.parse_literal(vm, b"true", Value::Boolean(true)),
            b'f' => self.parse_literal(vm, b"false", Value::Boolean(false)),
            b'n' => self.parse_literal(vm, b"null", self.null),
            b'N' if self.allow_invalid_numbers => {
                self.parse_literal(vm, b"NaN", Value::Number(f64::NAN))
            }
            b'I' if self.allow_invalid_numbers => {
                self.parse_literal(vm, b"Infinity", Value::Number(f64::INFINITY))
            }
            b'-' | b'+' | b'0'..=b'9' => self.parse_number(vm),
            _ => Err(vm.error("Expected value but found invalid token")),
        }
    }

    fn parse_literal(&mut self, vm: &mut Vm, lit: &[u8], val: Value) -> Result<Value, LuaError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(vm.error("Invalid JSON token"))
        }
    }

    fn parse_number(&mut self, vm: &mut Vm) -> Result<Value, LuaError> {
        let start = self.pos;
        if self.allow_invalid_numbers {
            if self.bytes[self.pos..].starts_with(b"-Infinity") {
                self.pos += 9;
                return Ok(Value::Number(f64::NEG_INFINITY));
            }
            if self.bytes[self.pos..].starts_with(b"+Infinity") {
                self.pos += 9;
                return Ok(Value::Number(f64::INFINITY));
            }
            if self.bytes[self.pos..].starts_with(b"-NaN")
                || self.bytes[self.pos..].starts_with(b"+NaN")
            {
                self.pos += 4;
                return Ok(Value::Number(f64::NAN));
            }
        }
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(vm.error("Invalid JSON number"));
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(vm.error("Invalid JSON number"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(vm.error("Invalid JSON number"));
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| vm.error("Invalid JSON number"))?;
        let n: f64 = slice.parse().map_err(|_| vm.error("Invalid JSON number"))?;
        Ok(Value::Number(n))
    }

    fn parse_string(&mut self, vm: &mut Vm) -> Result<Vec<u8>, LuaError> {
        self.pos += 1; // opening '"'
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    if self.pos >= self.bytes.len() {
                        return Err(vm.error("Unterminated string escape"));
                    }
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let code = self.parse_hex4(vm)?;
                            let ch = if (0xd800..=0xdbff).contains(&code) {
                                if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    let low = self.parse_hex4(vm)?;
                                    if !(0xdc00..=0xdfff).contains(&low) {
                                        return Err(vm.error("Invalid UTF-16 surrogate pair"));
                                    }
                                    let cp = 0x10000
                                        + ((u32::from(code) - 0xd800) << 10)
                                        + (u32::from(low) - 0xdc00);
                                    char::from_u32(cp)
                                        .ok_or_else(|| vm.error("Invalid Unicode scalar"))?
                                } else {
                                    return Err(vm.error("Missing low surrogate"));
                                }
                            } else {
                                char::from_u32(u32::from(code))
                                    .ok_or_else(|| vm.error("Invalid Unicode escape"))?
                            };
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(vm.error("Invalid escape character")),
                    }
                }
                _ => out.push(b),
            }
        }
        Err(vm.error("Unterminated JSON string"))
    }

    fn parse_hex4(&mut self, vm: &mut Vm) -> Result<u16, LuaError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(vm.error("Invalid unicode escape"));
        }
        let mut val = 0u16;
        for &b in &self.bytes[self.pos..self.pos + 4] {
            let d = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => return Err(vm.error("Invalid unicode escape")),
            };
            val = (val << 4) | d;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_array(&mut self, vm: &mut Vm, depth: usize) -> Result<Value, LuaError> {
        let next_depth = depth + 1;
        if next_depth > self.max_depth {
            return Err(vm.error(format!(
                "Found too many nested data structures ({next_depth})"
            )));
        }
        self.pos += 1; // '['
        let table = vm.new_table()?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Table(table));
        }
        let mut index = 1usize;
        loop {
            let val = self.parse_value(vm, next_depth)?;
            vm.raw_set(table, Value::Number(index as f64), val)?;
            index += 1;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Table(table));
                }
                _ => return Err(vm.error("Expected comma or array end")),
            }
        }
    }

    fn parse_object(&mut self, vm: &mut Vm, depth: usize) -> Result<Value, LuaError> {
        let next_depth = depth + 1;
        if next_depth > self.max_depth {
            return Err(vm.error(format!(
                "Found too many nested data structures ({next_depth})"
            )));
        }
        self.pos += 1; // '{'
        let table = vm.new_table()?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Table(table));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(vm.error("Expected object key string"));
            }
            let key_bytes = self.parse_string(vm)?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(vm.error("Expected colon after object key"));
            }
            self.pos += 1;
            let val = self.parse_value(vm, next_depth)?;
            vm.raw_set_field(table, &key_bytes, val)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Table(table));
                }
                _ => return Err(vm.error("Expected comma or object end")),
            }
        }
    }
}
