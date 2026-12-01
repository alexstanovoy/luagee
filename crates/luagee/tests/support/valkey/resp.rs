//! RESP2 / RESP3 value representation and Lua <-> Valkey conversion.
//!
//! Conversion from Lua tables uses raw table operations only (`raw_get` / `raw_next`), matching Valkey's
//! security guarantee that returning a table with `__index` metamethods cannot execute Lua or call the server.

use luagee::{LuaError, TableId, Value, Vm};

/// Maximum nesting depth when converting Lua tables to RESP replies (matches Valkey's Lua stack limit guard).
const MAX_LUA_TO_RESP_DEPTH: usize = 64;

/// A Valkey RESP2 / RESP3 protocol value.
#[derive(Clone, Debug, PartialEq)]
pub enum RespValue {
    SimpleString(Vec<u8>),
    Error(Vec<u8>),
    Integer(i64),
    BulkString(Vec<u8>),
    Null,
    Array(Vec<RespValue>),
    Map(Vec<(RespValue, RespValue)>),
    Set(Vec<RespValue>),
    Double(f64),
    Bool(bool),
    BigNumber(Vec<u8>),
    Verbatim {
        format: [u8; 3],
        data: Vec<u8>,
    },
    Attribute {
        attrs: Vec<(RespValue, RespValue)>,
        value: Box<RespValue>,
    },
}

impl RespValue {
    pub fn ok() -> Self {
        Self::SimpleString(b"OK".to_vec())
    }

    pub fn pong() -> Self {
        Self::SimpleString(b"PONG".to_vec())
    }

    pub fn err(msg: impl Into<Vec<u8>>) -> Self {
        Self::Error(sanitize_single_line(&msg.into()))
    }

    pub fn bulk(bytes: impl Into<Vec<u8>>) -> Self {
        Self::BulkString(bytes.into())
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }

    /// Extracts the leading Valkey error code (e.g. `ERR`, `OOM`, `WRONGTYPE`, `NOSCRIPT`).
    pub fn error_code(&self) -> Option<String> {
        let Self::Error(bytes) = self else {
            return None;
        };
        let bytes = bytes.strip_prefix(b"-").unwrap_or(bytes);
        let end = bytes
            .iter()
            .position(|&b| b == b' ' || b == b'\r' || b == b'\n')
            .unwrap_or(bytes.len());
        let code = &bytes[..end];
        if code.is_empty() {
            None
        } else {
            Some(String::from_utf8_lossy(code).into_owned())
        }
    }
}

/// Replaces CR and LF bytes with ASCII space so single-line RESP replies cannot inject protocol frames.
pub fn sanitize_single_line(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .map(|&b| if b == b'\r' || b == b'\n' { b' ' } else { b })
        .collect()
}

/// Converts a Valkey RESP reply to a Lua value according to the script's configured RESP version (2 or 3).
pub fn resp_to_lua(vm: &mut Vm, val: &RespValue, resp_ver: u8) -> Result<Value, LuaError> {
    vm.charge_fuel(2)?;
    match val {
        RespValue::Attribute { value, .. } => resp_to_lua(vm, value, resp_ver),
        RespValue::SimpleString(s) => {
            let t = vm.new_table()?;
            let v = vm.new_string(s)?;
            vm.raw_set_field(t, b"ok", v)?;
            Ok(Value::Table(t))
        }
        RespValue::Error(e) => {
            let msg = e.strip_prefix(b"-").unwrap_or(e);
            let t = vm.new_table()?;
            let v = vm.new_string(msg)?;
            vm.raw_set_field(t, b"err", v)?;
            Ok(Value::Table(t))
        }
        RespValue::Integer(n) => Ok(Value::Number(*n as f64)),
        RespValue::BulkString(b) => vm.new_string(b),
        RespValue::Null => {
            if resp_ver >= 3 {
                Ok(Value::Nil)
            } else {
                Ok(Value::Boolean(false))
            }
        }
        RespValue::Bool(b) => {
            if resp_ver >= 3 {
                Ok(Value::Boolean(*b))
            } else {
                Ok(Value::Number(if *b { 1.0 } else { 0.0 }))
            }
        }
        RespValue::Double(d) => {
            if resp_ver >= 3 {
                let t = vm.new_table()?;
                vm.raw_set_field(t, b"double", Value::Number(*d))?;
                Ok(Value::Table(t))
            } else {
                let text = format_resp_double(*d);
                vm.new_string(text.as_bytes())
            }
        }
        RespValue::BigNumber(s) => {
            if resp_ver >= 3 {
                let t = vm.new_table()?;
                let v = vm.new_string(s)?;
                vm.raw_set_field(t, b"big_number", v)?;
                Ok(Value::Table(t))
            } else {
                vm.new_string(s)
            }
        }
        RespValue::Verbatim { format, data } => {
            if resp_ver >= 3 {
                let inner = vm.new_table()?;
                let fmt = vm.new_string(format)?;
                let body = vm.new_string(data)?;
                vm.raw_set_field(inner, b"format", fmt)?;
                vm.raw_set_field(inner, b"string", body)?;
                let outer = vm.new_table()?;
                vm.raw_set_field(outer, b"verbatim_string", Value::Table(inner))?;
                Ok(Value::Table(outer))
            } else {
                vm.new_string(data)
            }
        }
        RespValue::Array(items) => {
            let t = vm.new_table()?;
            for (i, item) in items.iter().enumerate() {
                let v = resp_to_lua(vm, item, resp_ver)?;
                if !matches!(v, Value::Nil) {
                    vm.raw_set(t, Value::Number((i + 1) as f64), v)?;
                }
            }
            Ok(Value::Table(t))
        }
        RespValue::Map(pairs) => {
            if resp_ver >= 3 {
                let inner = vm.new_table()?;
                for (k, v) in pairs {
                    let lk = resp_to_lua(vm, k, resp_ver)?;
                    let lv = resp_to_lua(vm, v, resp_ver)?;
                    if !matches!(lk, Value::Nil) && !matches!(lv, Value::Nil) {
                        vm.raw_set(inner, lk, lv)?;
                    }
                }
                let outer = vm.new_table()?;
                vm.raw_set_field(outer, b"map", Value::Table(inner))?;
                Ok(Value::Table(outer))
            } else {
                let t = vm.new_table()?;
                let mut idx = 1usize;
                for (k, v) in pairs {
                    let lk = resp_to_lua(vm, k, resp_ver)?;
                    if !matches!(lk, Value::Nil) {
                        vm.raw_set(t, Value::Number(idx as f64), lk)?;
                    }
                    idx += 1;
                    let lv = resp_to_lua(vm, v, resp_ver)?;
                    if !matches!(lv, Value::Nil) {
                        vm.raw_set(t, Value::Number(idx as f64), lv)?;
                    }
                    idx += 1;
                }
                Ok(Value::Table(t))
            }
        }
        RespValue::Set(items) => {
            if resp_ver >= 3 {
                let inner = vm.new_table()?;
                for item in items {
                    let lk = resp_to_lua(vm, item, resp_ver)?;
                    if !matches!(lk, Value::Nil) {
                        vm.raw_set(inner, lk, Value::Boolean(true))?;
                    }
                }
                let outer = vm.new_table()?;
                vm.raw_set_field(outer, b"set", Value::Table(inner))?;
                Ok(Value::Table(outer))
            } else {
                let t = vm.new_table()?;
                for (i, item) in items.iter().enumerate() {
                    let v = resp_to_lua(vm, item, resp_ver)?;
                    if !matches!(v, Value::Nil) {
                        vm.raw_set(t, Value::Number((i + 1) as f64), v)?;
                    }
                }
                Ok(Value::Table(t))
            }
        }
    }
}

/// Converts a Lua return value to a Valkey RESP reply using raw table reads only.
pub fn lua_to_resp(vm: &mut Vm, val: Value, resp_ver: u8) -> Result<RespValue, LuaError> {
    lua_to_resp_depth(vm, val, resp_ver, 0)
}

fn lua_to_resp_depth(
    vm: &mut Vm,
    val: Value,
    resp_ver: u8,
    depth: usize,
) -> Result<RespValue, LuaError> {
    if depth >= MAX_LUA_TO_RESP_DEPTH {
        return Ok(RespValue::Error(b"ERR reached lua stack limit".to_vec()));
    }
    vm.charge_fuel(2)?;
    match val {
        Value::Nil => Ok(RespValue::Null),
        Value::Boolean(b) => {
            if resp_ver >= 3 {
                Ok(RespValue::Bool(b))
            } else if b {
                Ok(RespValue::Integer(1))
            } else {
                Ok(RespValue::Null)
            }
        }
        Value::Number(n) => Ok(RespValue::Integer(luagee::number::truncate(n))),
        Value::String(_) => Ok(RespValue::BulkString(
            vm.bytes(val).unwrap_or_default().to_vec(),
        )),
        Value::Table(t) => lua_table_to_resp(vm, t, resp_ver, depth),
        _ => Ok(RespValue::Null),
    }
}

fn lua_table_to_resp(
    vm: &mut Vm,
    table: TableId,
    resp_ver: u8,
    depth: usize,
) -> Result<RespValue, LuaError> {
    // Check Valkey special protocol wrapper keys using RAW lookups (never triggers __index).
    let err_v = vm.raw_get_field(table, b"err")?;
    if !matches!(err_v, Value::Nil) {
        let msg = lua_value_to_bytes(vm, err_v);
        let msg = msg.strip_prefix(b"-").unwrap_or(&msg);
        return Ok(RespValue::Error(sanitize_single_line(msg)));
    }

    let ok_v = vm.raw_get_field(table, b"ok")?;
    if !matches!(ok_v, Value::Nil) {
        let msg = lua_value_to_bytes(vm, ok_v);
        return Ok(RespValue::SimpleString(sanitize_single_line(&msg)));
    }

    let dbl_v = vm.raw_get_field(table, b"double")?;
    if let Value::Number(n) = dbl_v {
        return Ok(RespValue::Double(n));
    }

    let bn_v = vm.raw_get_field(table, b"big_number")?;
    if !matches!(bn_v, Value::Nil) {
        let msg = lua_value_to_bytes(vm, bn_v);
        return Ok(RespValue::BigNumber(sanitize_single_line(&msg)));
    }

    let map_v = vm.raw_get_field(table, b"map")?;
    if let Value::Table(map_t) = map_v {
        let mut pairs = Vec::new();
        let mut key = Value::Nil;
        while let Some((k, v)) = vm.raw_next(map_t, key)? {
            let rk = lua_to_resp_depth(vm, k, resp_ver, depth + 1)?;
            let rv = lua_to_resp_depth(vm, v, resp_ver, depth + 1)?;
            pairs.push((rk, rv));
            key = k;
        }
        return Ok(RespValue::Map(pairs));
    }

    let set_v = vm.raw_get_field(table, b"set")?;
    if let Value::Table(set_t) = set_v {
        let mut items = Vec::new();
        let mut key = Value::Nil;
        while let Some((k, _)) = vm.raw_next(set_t, key)? {
            items.push(lua_to_resp_depth(vm, k, resp_ver, depth + 1)?);
            key = k;
        }
        return Ok(RespValue::Set(items));
    }

    let verb_v = vm.raw_get_field(table, b"verbatim_string")?;
    if let Value::Table(verb_t) = verb_v {
        let fmt_v = vm.raw_get_field(verb_t, b"format")?;
        let str_v = vm.raw_get_field(verb_t, b"string")?;
        let fmt_bytes = lua_value_to_bytes(vm, fmt_v);
        let data = lua_value_to_bytes(vm, str_v);
        let mut format = *b"txt";
        if fmt_bytes.len() == 3 {
            format.copy_from_slice(&fmt_bytes);
        }
        return Ok(RespValue::Verbatim { format, data });
    }

    // Standard 1-based array conversion: stops at the first nil entry.
    let mut items = Vec::new();
    let mut idx = 1usize;
    loop {
        let v = vm.raw_get(table, Value::Number(idx as f64))?;
        if matches!(v, Value::Nil) {
            break;
        }
        items.push(lua_to_resp_depth(vm, v, resp_ver, depth + 1)?);
        idx += 1;
    }
    Ok(RespValue::Array(items))
}

fn lua_value_to_bytes(vm: &Vm, val: Value) -> Vec<u8> {
    match val {
        Value::String(_) => vm.bytes(val).unwrap_or_default().to_vec(),
        Value::Number(n) => luagee::number::format(n).into_bytes(),
        _ => Vec::new(),
    }
}

pub fn format_resp_double(d: f64) -> String {
    if d.is_nan() {
        "nan".to_owned()
    } else if d.is_infinite() {
        if d.is_sign_positive() {
            "inf".to_owned()
        } else {
            "-inf".to_owned()
        }
    } else {
        luagee::number::format(d)
    }
}

/// Serializes a RESP value into the sequence of CRLF-delimited wire lines returned by `r readraw 1` / `r read`.
pub fn to_raw_lines(val: &RespValue, client_resp: u8) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    emit_raw_lines(val, client_resp, &mut lines);
    lines
}

fn emit_raw_lines(val: &RespValue, client_resp: u8, lines: &mut Vec<Vec<u8>>) {
    match val {
        RespValue::Attribute { value, .. } => {
            emit_raw_lines(value, client_resp, lines);
        }
        RespValue::SimpleString(s) => {
            let mut line = Vec::with_capacity(s.len() + 1);
            line.push(b'+');
            line.extend_from_slice(s);
            lines.push(line);
        }
        RespValue::Error(e) => {
            let e = e.strip_prefix(b"-").unwrap_or(e);
            let mut line = Vec::with_capacity(e.len() + 1);
            line.push(b'-');
            line.extend_from_slice(e);
            lines.push(line);
        }
        RespValue::Integer(n) => {
            lines.push(format!(":{n}").into_bytes());
        }
        RespValue::BulkString(b) => {
            lines.push(format!("${}", b.len()).into_bytes());
            push_split_lines(b, lines);
        }
        RespValue::Null => {
            if client_resp >= 3 {
                lines.push(b"_".to_vec());
            } else {
                lines.push(b"$-1".to_vec());
            }
        }
        RespValue::Bool(b) => {
            if client_resp >= 3 {
                lines.push(if *b { b"#t".to_vec() } else { b"#f".to_vec() });
            } else {
                lines.push(if *b { b":1".to_vec() } else { b":0".to_vec() });
            }
        }
        RespValue::Double(d) => {
            let text = format_resp_double(*d);
            if client_resp >= 3 {
                lines.push(format!(",{text}").into_bytes());
            } else {
                lines.push(format!("${}", text.len()).into_bytes());
                lines.push(text.into_bytes());
            }
        }
        RespValue::BigNumber(s) => {
            if client_resp >= 3 {
                let mut line = Vec::with_capacity(s.len() + 1);
                line.push(b'(');
                line.extend_from_slice(s);
                lines.push(line);
            } else {
                lines.push(format!("${}", s.len()).into_bytes());
                lines.push(s.clone());
            }
        }
        RespValue::Verbatim { format, data } => {
            if client_resp >= 3 {
                lines.push(format!("={}", data.len() + 4).into_bytes());
                let mut full = Vec::with_capacity(data.len() + 4);
                full.extend_from_slice(format);
                full.push(b':');
                full.extend_from_slice(data);
                push_split_lines(&full, lines);
            } else {
                lines.push(format!("${}", data.len()).into_bytes());
                push_split_lines(data, lines);
            }
        }
        RespValue::Array(items) => {
            lines.push(format!("*{}", items.len()).into_bytes());
            for item in items {
                emit_raw_lines(item, client_resp, lines);
            }
        }
        RespValue::Map(pairs) => {
            if client_resp >= 3 {
                lines.push(format!("%{}", pairs.len()).into_bytes());
            } else {
                lines.push(format!("*{}", pairs.len() * 2).into_bytes());
            }
            for (k, v) in pairs {
                emit_raw_lines(k, client_resp, lines);
                emit_raw_lines(v, client_resp, lines);
            }
        }
        RespValue::Set(items) => {
            if client_resp >= 3 {
                lines.push(format!("~{}", items.len()).into_bytes());
            } else {
                lines.push(format!("*{}", items.len()).into_bytes());
            }
            for item in items {
                emit_raw_lines(item, client_resp, lines);
            }
        }
    }
}

fn push_split_lines(data: &[u8], lines: &mut Vec<Vec<u8>>) {
    // Valkey's TCL `readraw` reads socket lines via `gets`, splitting on `\n` (stripping optional `\r`).
    for part in data.split(|&b| b == b'\n') {
        let part = part.strip_suffix(b"\r").unwrap_or(part);
        lines.push(part.to_vec());
    }
}

/// Formats a non-error RESP reply as a TCL string/list value (matching Valkey's `valkey.tcl` client).
pub fn to_tcl_value(val: &RespValue) -> Result<String, String> {
    match val {
        RespValue::Attribute { value, .. } => to_tcl_value(value),
        RespValue::Error(e) => {
            let msg = e.strip_prefix(b"-").unwrap_or(e);
            Err(bytes_to_tcl_string(msg))
        }
        RespValue::SimpleString(s) | RespValue::BulkString(s) | RespValue::BigNumber(s) => {
            Ok(bytes_to_tcl_string(s))
        }
        RespValue::Verbatim { data, .. } => Ok(bytes_to_tcl_string(data)),
        RespValue::Integer(n) => Ok(n.to_string()),
        RespValue::Double(d) => Ok(format_resp_double(*d)),
        RespValue::Null => Ok(String::new()),
        RespValue::Bool(b) => Ok(if *b { "1" } else { "0" }.to_owned()),
        RespValue::Array(items) | RespValue::Set(items) => {
            let mut elems = Vec::with_capacity(items.len());
            for item in items {
                elems.push(to_tcl_value(item)?);
            }
            Ok(format_tcl_list(&elems))
        }
        RespValue::Map(pairs) => {
            let mut elems = Vec::with_capacity(pairs.len() * 2);
            for (k, v) in pairs {
                elems.push(to_tcl_value(k)?);
                elems.push(to_tcl_value(v)?);
            }
            Ok(format_tcl_list(&elems))
        }
    }
}

/// Preserves raw single-byte values (including `\0`) using ISO-8859-1 mapping inside Rust `String`.
pub fn bytes_to_tcl_string(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// Inverse of `bytes_to_tcl_string` for strings carrying raw bytes (UTF-8 multi-byte chars encoded as UTF-8).
pub fn tcl_string_to_bytes(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if code <= 0xff {
            out.push(code as u8);
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
    out
}

/// Formats elements as a canonical TCL list string (matching `list` / `lappend` in TCL).
pub fn format_tcl_list(items: &[String]) -> String {
    let mut out = String::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&format_tcl_element(item));
    }
    out
}

pub fn format_tcl_element(s: &str) -> String {
    if s.is_empty() {
        return "{}".to_owned();
    }
    let needs_braces = s.starts_with('{')
        || s.starts_with('"')
        || s.starts_with('#')
        || s.bytes().any(|b| {
            matches!(
                b,
                b' ' | b'\t' | b'\n' | b'\r' | b'\\' | b';' | b'$' | b'[' | b']'
            )
        });
    if !needs_braces && balanced_braces(s) {
        return s.to_owned();
    }
    if balanced_braces(s) && !s.ends_with('\\') {
        return format!("{{{s}}}");
    }
    let mut escaped = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        if matches!(
            ch,
            ' ' | '\t' | '\n' | '\r' | '\\' | '{' | '}' | '[' | ']' | '$' | ';' | '"'
        ) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn balanced_braces(s: &str) -> bool {
    let mut depth = 0i32;
    let mut escaped = false;
    for b in s.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}
