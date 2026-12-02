//! Deterministic `kividbio/kividb` Lua scripting & parallel-script test suite over `luagee_mlua`.
//!
//! Zero upstream AGPL code is vendored into git or any Cargo package: this runner dynamically parses
//! the real upstream Lua scripts, `SCRIPT_REPLIES` (RESP2 + RESP3 wire assertions), and `parallel_scripts.rs`
//! script constants directly out of the SHA-256-verified files fetched into gitignored `temp/suites/kividb/`
//! by `tools/suites/fetch_kividb.sh`.
//!
//! Runs against a pure-Rust zero-dependency deterministic mock KV-store host built over `luagee_mlua`
//! (`Send` `Lua`, `UserData`, `Function`, `Table`, `RegistryKey`, `AppData`, `GcStress`), exercising:
//!   1. All pure Lua 5.1 entries of upstream `SCRIPT_REPLIES` (exact byte-for-byte RESP2 & RESP3 checks)
//!   2. Real upstream `luascripting.rs` scenarios (`SELECT` DB isolation, reentrant `__index` metamethod
//!      calling `redis.call`, `FUNCTION LOAD`/`FCALL`/`REPLACE`/flags, `SCRIPT LOAD`/`EVALSHA`/`EXISTS`,
//!      `EVAL_RO`, `cjson`, `struct`, `redis.sha1hex`)
//!   3. All 16 pure-KV real upstream `parallel_scripts.rs` scripts across 4 hash-tag shards, migrating live
//!      `luagee_mlua::Lua` states, `RegistryKey` caches, and `UserData` handles across OS worker threads
//!      via `std::thread::scope` (`Send`)!
//!
//! Verifies AND pins golden SHA-256 determinism hashes across all 4 invariants:
//!   - Single-threaded vs multi-threaded (`Send` across worker threads) -> bit-identical SHA-256 & fuel
//!   - `Keys::hash` Seed A vs Seed B -> bit-identical SHA-256 & fuel
//!   - `GcStress::Off` vs `GcStress::Incremental` -> bit-identical SHA-256
//!   - Native x86-64 vs `wasm32-wasip1` (single-threaded WASI under `wasmtime`) -> bit-identical SHA-256 & fuel
//!
//! Usage:
//!   kividb_suite [--verify-all | --bench] <kividb-dir>

#![forbid(unsafe_code)]
#![allow(clippy::float_arithmetic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use luagee_mlua::prelude::*;
use luagee_mlua::{GcStress, Keys, Limits, MathMode};

const KIVI_LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(1 << 28)
    .with_fuel_per_tick(1 << 30)
    .with_memory(64 << 20)
    .with_scripts_size(16 << 20)
    .with_math_mode(MathMode::Deterministic);

const HASH_A: [u64; 2] = [0x4b49_5649_4442_5f41, 0x0123_4567_89ab_cdef];
const HASH_B: [u64; 2] = [0xfeed_face_dead_beef, 0xcafe_babe_1337_c0de];
const RANDOM_SEED: u64 = 0x6b69_7669_6462_0001;

/// Pinned golden hashes verified across single-thread, multi-thread `Send`, Seed A/B, GcStress::Incremental, and `wasm32-wasip1`.
const GOLDEN_TRANSCRIPT_SHA256: &str =
    "15ae776c7501b8cf9ea8b901932724ecbcd0db4263ea8f9379a8ee6cb466fb41";
const GOLDEN_FUEL: u64 = 19_446;

// =================================================================================================
// Runtime Parser for Upstream `temp/suites/kividb/tests/{luascripting,parallel_scripts}.rs`
// =================================================================================================

struct ScriptReplyCase {
    index: usize,
    script: String,
    resp2: Vec<u8>,
    resp3: Vec<u8>,
}

struct ParsedKividb {
    script_replies: Vec<ScriptReplyCase>,
    skipped_lua54: usize,
    skipped_os_clock: usize,
    fn_scripts: BTreeMap<String, Vec<String>>,
    parallel_consts: BTreeMap<String, String>,
}

fn parse_kividb_dir(root: &Path) -> Result<ParsedKividb, String> {
    let lua_src = std::fs::read_to_string(root.join("tests/luascripting.rs"))
        .map_err(|e| format!("read tests/luascripting.rs: {e}"))?;
    let par_src = std::fs::read_to_string(root.join("tests/parallel_scripts.rs"))
        .map_err(|e| format!("read tests/parallel_scripts.rs: {e}"))?;

    let (script_replies, skipped_lua54, skipped_os_clock) = parse_script_replies(&lua_src)?;
    let fn_scripts = parse_named_test_literals(&lua_src);
    let parallel_consts = parse_str_consts(&par_src);

    Ok(ParsedKividb {
        script_replies,
        skipped_lua54,
        skipped_os_clock,
        fn_scripts,
        parallel_consts,
    })
}

/// Parses `const SCRIPT_REPLIES: &[(&str, &[u8], &[u8])] = &[ ... ];` respecting Rust string/comment syntax.
fn parse_script_replies(src: &str) -> Result<(Vec<ScriptReplyCase>, usize, usize), String> {
    let start = src
        .find("const SCRIPT_REPLIES:")
        .ok_or("SCRIPT_REPLIES not found in luascripting.rs")?;
    let bytes = src.as_bytes();
    let mut i = src[start..]
        .find("= &[")
        .map(|off| start + off + 4)
        .ok_or("SCRIPT_REPLIES slice start not found")?;

    let mut cases = Vec::new();
    let mut skipped_lua54 = 0usize;
    let mut skipped_os_clock = 0usize;
    let mut index = 0usize;

    while i < bytes.len() {
        skip_ws_and_comments(bytes, &mut i);
        if i >= bytes.len() || bytes[i] == b']' {
            break;
        }
        if bytes[i] != b'(' {
            i += 1;
            continue;
        }
        i += 1; // '('
        skip_ws_and_comments(bytes, &mut i);
        let script = parse_rust_str_lit(bytes, &mut i)
            .ok_or_else(|| format!("SCRIPT_REPLIES[{index}]: expected script string literal"))?;
        skip_ws_and_comments(bytes, &mut i);
        if bytes.get(i) == Some(&b',') {
            i += 1;
        }
        skip_ws_and_comments(bytes, &mut i);
        let resp2 = parse_rust_byte_lit(bytes, &mut i)
            .ok_or_else(|| format!("SCRIPT_REPLIES[{index}]: expected resp2 byte literal"))?;
        skip_ws_and_comments(bytes, &mut i);
        if bytes.get(i) == Some(&b',') {
            i += 1;
        }
        skip_ws_and_comments(bytes, &mut i);
        let resp3 = parse_rust_byte_lit(bytes, &mut i)
            .ok_or_else(|| format!("SCRIPT_REPLIES[{index}]: expected resp3 byte literal"))?;
        skip_ws_and_comments(bytes, &mut i);
        if bytes.get(i) == Some(&b',') {
            i += 1;
        }
        skip_ws_and_comments(bytes, &mut i);
        if bytes.get(i) == Some(&b')') {
            i += 1;
        }
        skip_ws_and_comments(bytes, &mut i);
        if bytes.get(i) == Some(&b',') {
            i += 1;
        }

        // Filter out Lua 5.4-only syntax (`//` floor division, `math.mininteger`) and host-clock `os.clock()`.
        if script.contains("//")
            || script.contains("math.mininteger")
            || script.contains("math.maxinteger")
        {
            skipped_lua54 += 1;
        } else if script.contains("os.clock") {
            skipped_os_clock += 1;
        } else {
            cases.push(ScriptReplyCase {
                index,
                script,
                resp2,
                resp3,
            });
        }
        index += 1;
    }

    Ok((cases, skipped_lua54, skipped_os_clock))
}

/// Extracts string literals belonging to each top-level `fn <name>()` in `tests/luascripting.rs`.
fn parse_named_test_literals(src: &str) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Look for `\nfn <ident>(`
        if let Some(pos) = src[i..].find("\nfn ") {
            let fn_start = i + pos + 4;
            let mut end_name = fn_start;
            while end_name < bytes.len()
                && (bytes[end_name].is_ascii_alphanumeric() || bytes[end_name] == b'_')
            {
                end_name += 1;
            }
            let name = src[fn_start..end_name].to_owned();
            // Find opening `{`
            let mut brace = end_name;
            while brace < bytes.len() && bytes[brace] != b'{' {
                brace += 1;
            }
            if brace >= bytes.len() {
                break;
            }
            let body_start = brace + 1;
            let mut depth = 1i32;
            let mut j = body_start;
            let mut lits = Vec::new();
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'/' && bytes.get(j + 1) == Some(&b'/') {
                    while j < bytes.len() && bytes[j] != b'\n' {
                        j += 1;
                    }
                    continue;
                }
                if bytes[j] == b'"'
                    || (bytes[j] == b'r' && matches!(bytes.get(j + 1), Some(b'"' | b'#')))
                {
                    let save = j;
                    if let Some(s) = parse_rust_str_lit(bytes, &mut j) {
                        lits.push(s);
                        continue;
                    }
                    j = save + 1;
                    continue;
                }
                if bytes[j] == b'\'' {
                    // char literal or lifetime
                    if bytes.get(j + 1) == Some(&b'\\') {
                        j += 3;
                        while j < bytes.len() && bytes[j] != b'\'' {
                            j += 1;
                        }
                        j = (j + 1).min(bytes.len());
                        continue;
                    } else if bytes.get(j + 2) == Some(&b'\'') {
                        j += 3;
                        continue;
                    }
                }
                if bytes[j] == b'{' {
                    depth += 1;
                } else if bytes[j] == b'}' {
                    depth -= 1;
                }
                j += 1;
            }
            map.insert(name, lits);
            i = j;
        } else {
            break;
        }
    }
    map
}

/// Extracts `const NAME: &str = "...";` string constants from `tests/parallel_scripts.rs`.
fn parse_str_consts(src: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while let Some(pos) = src[i..].find("const ") {
        let name_start = i + pos + 6;
        let mut name_end = name_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'_')
        {
            name_end += 1;
        }
        let name = src[name_start..name_end].to_owned();
        let mut j = name_end;
        skip_ws_and_comments(bytes, &mut j);
        if src[j..].starts_with(": &str") {
            j += 6;
            skip_ws_and_comments(bytes, &mut j);
            if bytes.get(j) == Some(&b'=') {
                j += 1;
                skip_ws_and_comments(bytes, &mut j);
                if let Some(val) = parse_rust_str_lit(bytes, &mut j) {
                    if !val.starts_with("@env:") {
                        map.insert(name, val);
                    }
                }
            }
        }
        i = j.max(name_start + 1);
    }
    map
}

fn skip_ws_and_comments(bytes: &[u8], i: &mut usize) {
    loop {
        while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
        if *i + 1 < bytes.len() && bytes[*i] == b'/' && bytes[*i + 1] == b'/' {
            while *i < bytes.len() && bytes[*i] != b'\n' {
                *i += 1;
            }
            continue;
        }
        if *i + 1 < bytes.len() && bytes[*i] == b'/' && bytes[*i + 1] == b'*' {
            *i += 2;
            while *i + 1 < bytes.len() && !(bytes[*i] == b'*' && bytes[*i + 1] == b'/') {
                *i += 1;
            }
            *i = (*i + 2).min(bytes.len());
            continue;
        }
        break;
    }
}

fn parse_rust_str_lit(bytes: &[u8], i: &mut usize) -> Option<String> {
    if bytes.get(*i) == Some(&b'r') {
        let mut j = *i + 1;
        let mut hashes = 0usize;
        while bytes.get(j) == Some(&b'#') {
            hashes += 1;
            j += 1;
        }
        if bytes.get(j) != Some(&b'"') {
            return None;
        }
        j += 1;
        let content_start = j;
        while j < bytes.len() {
            if bytes[j] == b'"' {
                let mut ok = true;
                for h in 0..hashes {
                    if bytes.get(j + 1 + h) != Some(&b'#') {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    let s = std::str::from_utf8(&bytes[content_start..j])
                        .ok()?
                        .to_owned();
                    *i = j + 1 + hashes;
                    return Some(s);
                }
            }
            j += 1;
        }
        return None;
    }
    if bytes.get(*i) != Some(&b'"') {
        return None;
    }
    let raw = parse_quoted_bytes(bytes, i)?;
    String::from_utf8(raw).ok()
}

fn parse_rust_byte_lit(bytes: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    if bytes.get(*i) != Some(&b'b') || bytes.get(*i + 1) != Some(&b'"') {
        return None;
    }
    *i += 1;
    parse_quoted_bytes(bytes, i)
}

fn parse_quoted_bytes(bytes: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    if bytes.get(*i) != Some(&b'"') {
        return None;
    }
    *i += 1;
    let mut out = Vec::new();
    while *i < bytes.len() {
        let c = bytes[*i];
        *i += 1;
        if c == b'"' {
            return Some(out);
        }
        if c == b'\\' {
            if *i >= bytes.len() {
                return None;
            }
            let esc = bytes[*i];
            *i += 1;
            match esc {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'\'' => out.push(b'\''),
                b'0' => out.push(0),
                b'x' => {
                    let h1 = *bytes.get(*i)?;
                    let h2 = *bytes.get(*i + 1)?;
                    *i += 2;
                    let hex = [h1, h2];
                    let val = u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?;
                    out.push(val);
                }
                b'\n' => {
                    while *i < bytes.len() && (bytes[*i] == b' ' || bytes[*i] == b'\t') {
                        *i += 1;
                    }
                }
                b'\r' => {
                    if bytes.get(*i) == Some(&b'\n') {
                        *i += 1;
                    }
                    while *i < bytes.len() && (bytes[*i] == b' ' || bytes[*i] == b'\t') {
                        *i += 1;
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    None
}

// =================================================================================================
// Pure-Rust Deterministic Mock KV Store + RESP2/RESP3 Protocol + `luagee_mlua` Host
// =================================================================================================

#[derive(Clone, Debug, PartialEq)]
enum Resp {
    SimpleStr(String),
    Error(String),
    Integer(i64),
    Bulk(Vec<u8>),
    Null,
    Bool(bool),
    Double(f64),
    BigNumber(String),
    Verbatim { format: String, data: Vec<u8> },
    Array(Vec<Resp>),
    Map(Vec<(Resp, Resp)>),
    Set(Vec<Resp>),
}

impl Resp {
    fn encode_wire(&self, resp3: bool, out: &mut Vec<u8>) {
        match self {
            Resp::SimpleStr(s) => {
                out.push(b'+');
                out.extend_from_slice(s.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Resp::Error(s) => {
                out.push(b'-');
                out.extend_from_slice(s.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Resp::Integer(n) => {
                out.extend_from_slice(format!(":{n}\r\n").as_bytes());
            }
            Resp::Bulk(b) => {
                out.extend_from_slice(format!("${}\r\n", b.len()).as_bytes());
                out.extend_from_slice(b);
                out.extend_from_slice(b"\r\n");
            }
            Resp::Null => {
                if resp3 {
                    out.extend_from_slice(b"_\r\n");
                } else {
                    out.extend_from_slice(b"$-1\r\n");
                }
            }
            Resp::Bool(b) => {
                if resp3 {
                    out.extend_from_slice(if *b { b"#t\r\n" } else { b"#f\r\n" });
                } else {
                    out.extend_from_slice(if *b { b":1\r\n" } else { b":0\r\n" });
                }
            }
            Resp::Double(d) => {
                let text = format_resp_double(*d);
                if resp3 {
                    out.extend_from_slice(format!(",{text}\r\n").as_bytes());
                } else {
                    out.extend_from_slice(format!("${}\r\n{text}\r\n", text.len()).as_bytes());
                }
            }
            Resp::BigNumber(s) => {
                if resp3 {
                    out.extend_from_slice(format!("({s}\r\n").as_bytes());
                } else {
                    out.extend_from_slice(format!("${}\r\n{s}\r\n", s.len()).as_bytes());
                }
            }
            Resp::Verbatim { format, data } => {
                if resp3 {
                    let total = format.len() + 1 + data.len();
                    out.extend_from_slice(format!("={total}\r\n{format}:").as_bytes());
                    out.extend_from_slice(data);
                    out.extend_from_slice(b"\r\n");
                } else {
                    out.extend_from_slice(format!("${}\r\n", data.len()).as_bytes());
                    out.extend_from_slice(data);
                    out.extend_from_slice(b"\r\n");
                }
            }
            Resp::Array(items) => {
                out.extend_from_slice(format!("*{}\r\n", items.len()).as_bytes());
                for item in items {
                    item.encode_wire(resp3, out);
                }
            }
            Resp::Map(pairs) => {
                if resp3 {
                    out.extend_from_slice(format!("%{}\r\n", pairs.len()).as_bytes());
                } else {
                    out.extend_from_slice(format!("*{}\r\n", pairs.len() * 2).as_bytes());
                }
                for (k, v) in pairs {
                    k.encode_wire(resp3, out);
                    v.encode_wire(resp3, out);
                }
            }
            Resp::Set(items) => {
                if resp3 {
                    out.extend_from_slice(format!("~{}\r\n", items.len()).as_bytes());
                } else {
                    out.extend_from_slice(format!("*{}\r\n", items.len()).as_bytes());
                }
                for item in items {
                    item.encode_wire(resp3, out);
                }
            }
        }
    }

    fn to_wire(&self, resp3: bool) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_wire(resp3, &mut out);
        out
    }
}

fn format_resp_double(d: f64) -> String {
    if d.is_nan() {
        "nan".to_owned()
    } else if d.is_infinite() {
        if d.is_sign_positive() {
            "inf".to_owned()
        } else {
            "-inf".to_owned()
        }
    } else if d == 0.0 {
        "0".to_owned()
    } else {
        luagee::number::format(d)
    }
}

#[derive(Clone, Debug)]
enum KvEntry {
    Str(Vec<u8>),
    List(Vec<Vec<u8>>),
    Hash(BTreeMap<Vec<u8>, Vec<u8>>),
    Set(BTreeSet<Vec<u8>>),
    ZSet(BTreeMap<Vec<u8>, f64>),
}

impl KvEntry {
    fn type_name(&self) -> &'static str {
        match self {
            KvEntry::Str(_) => "string",
            KvEntry::List(_) => "list",
            KvEntry::Hash(_) => "hash",
            KvEntry::Set(_) => "set",
            KvEntry::ZSet(_) => "zset",
        }
    }
}

#[derive(Default)]
struct KvDb {
    dbs: BTreeMap<usize, BTreeMap<Vec<u8>, KvEntry>>,
}

impl KvDb {
    fn db(&self, idx: usize) -> Option<&BTreeMap<Vec<u8>, KvEntry>> {
        self.dbs.get(&idx)
    }

    fn db_mut(&mut self, idx: usize) -> &mut BTreeMap<Vec<u8>, KvEntry> {
        self.dbs.entry(idx).or_default()
    }

    fn exec_command(
        &mut self,
        db_idx: &mut usize,
        read_only: bool,
        cmd_raw: &[u8],
        args: &[Vec<u8>],
    ) -> Resp {
        let cmd = String::from_utf8_lossy(cmd_raw).to_ascii_uppercase();
        let is_write = matches!(
            cmd.as_str(),
            "SET"
                | "DEL"
                | "INCR"
                | "INCRBY"
                | "DECR"
                | "DECRBY"
                | "RPUSH"
                | "LPUSH"
                | "LPOP"
                | "RPOP"
                | "BLPOP"
                | "BRPOP"
                | "HSET"
                | "HDEL"
                | "SADD"
                | "SREM"
                | "ZADD"
                | "FLUSHALL"
                | "FLUSHDB"
        );
        if read_only && is_write {
            return Resp::Error(
                "ERR Write commands are not allowed from read-only scripts.".to_owned(),
            );
        }
        match cmd.as_str() {
            "PING" => {
                if args.is_empty() {
                    Resp::SimpleStr("PONG".to_owned())
                } else {
                    Resp::Bulk(args[0].clone())
                }
            }
            "ECHO" => {
                if args.len() != 1 {
                    return Resp::Error("ERR wrong number of args for 'echo' command".to_owned());
                }
                Resp::Bulk(args[0].clone())
            }
            "FLUSHALL" | "FLUSHDB" => {
                self.dbs.clear();
                Resp::SimpleStr("OK".to_owned())
            }
            "SELECT" => {
                if args.len() != 1 {
                    return Resp::Error("ERR wrong number of args for 'select' command".to_owned());
                }
                let Ok(s) = std::str::from_utf8(&args[0]) else {
                    return Resp::Error("ERR value is not an integer or out of range".to_owned());
                };
                let Ok(idx) = s.parse::<usize>() else {
                    return Resp::Error("ERR value is not an integer or out of range".to_owned());
                };
                *db_idx = idx;
                Resp::SimpleStr("OK".to_owned())
            }
            "DBSIZE" => {
                let len = self.db(*db_idx).map_or(0, BTreeMap::len);
                Resp::Integer(len as i64)
            }
            "TIME" => {
                // Deterministic mock clock for reproducible hashing across all runs/platforms.
                Resp::Array(vec![
                    Resp::Bulk(b"1700000000".to_vec()),
                    Resp::Bulk(b"123456".to_vec()),
                ])
            }
            "SET" => {
                if args.len() < 2 {
                    return Resp::Error("ERR wrong number of args for 'set' command".to_owned());
                }
                self.db_mut(*db_idx)
                    .insert(args[0].clone(), KvEntry::Str(args[1].clone()));
                Resp::SimpleStr("OK".to_owned())
            }
            "GET" => {
                if args.len() != 1 {
                    return Resp::Error("ERR wrong number of args for 'get' command".to_owned());
                }
                match self.db(*db_idx).and_then(|d| d.get(&args[0])) {
                    Some(KvEntry::Str(v)) => Resp::Bulk(v.clone()),
                    Some(_) => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                    None => Resp::Null,
                }
            }
            "MGET" => {
                if args.is_empty() {
                    return Resp::Error("ERR wrong number of args for 'mget' command".to_owned());
                }
                let items = args
                    .iter()
                    .map(|k| match self.db(*db_idx).and_then(|d| d.get(k)) {
                        Some(KvEntry::Str(v)) => Resp::Bulk(v.clone()),
                        _ => Resp::Null,
                    })
                    .collect();
                Resp::Array(items)
            }
            "DEL" => {
                let mut removed = 0i64;
                let db = self.db_mut(*db_idx);
                for k in args {
                    if db.remove(k).is_some() {
                        removed += 1;
                    }
                }
                Resp::Integer(removed)
            }
            "EXISTS" => {
                let mut count = 0i64;
                if let Some(db) = self.db(*db_idx) {
                    for k in args {
                        if db.contains_key(k) {
                            count += 1;
                        }
                    }
                }
                Resp::Integer(count)
            }
            "TYPE" => {
                if args.len() != 1 {
                    return Resp::Error("ERR wrong number of args for 'type' command".to_owned());
                }
                let ty = self
                    .db(*db_idx)
                    .and_then(|d| d.get(&args[0]))
                    .map_or("none", KvEntry::type_name);
                Resp::SimpleStr(ty.to_owned())
            }
            "INCR" | "DECR" => {
                if args.len() != 1 {
                    return Resp::Error(format!(
                        "ERR wrong number of args for '{}' command",
                        cmd.to_ascii_lowercase()
                    ));
                }
                let delta = if cmd == "INCR" { 1i64 } else { -1i64 };
                self.incr_by(*db_idx, &args[0], delta)
            }
            "INCRBY" | "DECRBY" => {
                if args.len() != 2 {
                    return Resp::Error(format!(
                        "ERR wrong number of args for '{}' command",
                        cmd.to_ascii_lowercase()
                    ));
                }
                let Ok(s) = std::str::from_utf8(&args[1]) else {
                    return Resp::Error("ERR value is not an integer or out of range".to_owned());
                };
                let Ok(n) = s.parse::<i64>() else {
                    return Resp::Error("ERR value is not an integer or out of range".to_owned());
                };
                let delta = if cmd == "INCRBY" { n } else { -n };
                self.incr_by(*db_idx, &args[0], delta)
            }
            "RPUSH" => {
                if args.len() < 2 {
                    return Resp::Error("ERR wrong number of args for 'rpush' command".to_owned());
                }
                let db = self.db_mut(*db_idx);
                let entry = db
                    .entry(args[0].clone())
                    .or_insert_with(|| KvEntry::List(Vec::new()));
                match entry {
                    KvEntry::List(list) => {
                        for item in &args[1..] {
                            list.push(item.clone());
                        }
                        Resp::Integer(list.len() as i64)
                    }
                    _ => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "LRANGE" => {
                if args.len() != 3 {
                    return Resp::Error("ERR wrong number of args for 'lrange' command".to_owned());
                }
                let Some(entry) = self.db(*db_idx).and_then(|d| d.get(&args[0])) else {
                    return Resp::Array(Vec::new());
                };
                let KvEntry::List(list) = entry else {
                    return Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    );
                };
                let len = list.len() as i64;
                let mut start: i64 = std::str::from_utf8(&args[1])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let mut stop: i64 = std::str::from_utf8(&args[2])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(-1);
                if start < 0 {
                    start = (len + start).max(0);
                }
                if stop < 0 {
                    stop += len;
                }
                if start >= len || stop < start {
                    return Resp::Array(Vec::new());
                }
                let stop = stop.min(len - 1);
                let out = list[start as usize..=stop as usize]
                    .iter()
                    .map(|b| Resp::Bulk(b.clone()))
                    .collect();
                Resp::Array(out)
            }
            "LLEN" => {
                if args.len() != 1 {
                    return Resp::Error("ERR wrong number of args for 'llen' command".to_owned());
                }
                match self.db(*db_idx).and_then(|d| d.get(&args[0])) {
                    Some(KvEntry::List(list)) => Resp::Integer(list.len() as i64),
                    None => Resp::Integer(0),
                    Some(_) => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "LPOP" => {
                if args.len() != 1 {
                    return Resp::Error("ERR wrong number of args for 'lpop' command".to_owned());
                }
                let db = self.db_mut(*db_idx);
                let popped = match db.get_mut(&args[0]) {
                    Some(KvEntry::List(list)) if !list.is_empty() => Some(list.remove(0)),
                    Some(KvEntry::List(_)) | None => None,
                    Some(_) => {
                        return Resp::Error(
                            "WRONGTYPE Operation against a key holding the wrong kind of value"
                                .to_owned(),
                        );
                    }
                };
                if let Some(KvEntry::List(list)) = db.get(&args[0]) {
                    if list.is_empty() {
                        db.remove(&args[0]);
                    }
                }
                match popped {
                    Some(b) => Resp::Bulk(b),
                    None => Resp::Null,
                }
            }
            "HSET" => {
                if args.len() < 3 || (args.len() - 1) % 2 != 0 {
                    return Resp::Error("ERR wrong number of args for 'hset' command".to_owned());
                }
                let db = self.db_mut(*db_idx);
                let entry = db
                    .entry(args[0].clone())
                    .or_insert_with(|| KvEntry::Hash(BTreeMap::new()));
                match entry {
                    KvEntry::Hash(map) => {
                        let mut added = 0i64;
                        for pair in args[1..].chunks_exact(2) {
                            if map.insert(pair[0].clone(), pair[1].clone()).is_none() {
                                added += 1;
                            }
                        }
                        Resp::Integer(added)
                    }
                    _ => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "HGET" => {
                if args.len() != 2 {
                    return Resp::Error("ERR wrong number of args for 'hget' command".to_owned());
                }
                match self.db(*db_idx).and_then(|d| d.get(&args[0])) {
                    Some(KvEntry::Hash(map)) => match map.get(&args[1]) {
                        Some(v) => Resp::Bulk(v.clone()),
                        None => Resp::Null,
                    },
                    None => Resp::Null,
                    Some(_) => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "HMGET" => {
                if args.len() < 2 {
                    return Resp::Error("ERR wrong number of args for 'hmget' command".to_owned());
                }
                match self.db(*db_idx).and_then(|d| d.get(&args[0])) {
                    Some(KvEntry::Hash(map)) => Resp::Array(
                        args[1..]
                            .iter()
                            .map(|f| match map.get(f) {
                                Some(v) => Resp::Bulk(v.clone()),
                                None => Resp::Null,
                            })
                            .collect(),
                    ),
                    None => Resp::Array(vec![Resp::Null; args.len() - 1]),
                    Some(_) => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "HGETALL" => {
                if args.len() != 1 {
                    return Resp::Error(
                        "ERR wrong number of args for 'hgetall' command".to_owned(),
                    );
                }
                match self.db(*db_idx).and_then(|d| d.get(&args[0])) {
                    Some(KvEntry::Hash(map)) => Resp::Map(
                        map.iter()
                            .map(|(k, v)| (Resp::Bulk(k.clone()), Resp::Bulk(v.clone())))
                            .collect(),
                    ),
                    None => Resp::Map(Vec::new()),
                    Some(_) => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "SADD" => {
                if args.len() < 2 {
                    return Resp::Error("ERR wrong number of args for 'sadd' command".to_owned());
                }
                let db = self.db_mut(*db_idx);
                let entry = db
                    .entry(args[0].clone())
                    .or_insert_with(|| KvEntry::Set(BTreeSet::new()));
                match entry {
                    KvEntry::Set(set) => {
                        let mut added = 0i64;
                        for m in &args[1..] {
                            if set.insert(m.clone()) {
                                added += 1;
                            }
                        }
                        Resp::Integer(added)
                    }
                    _ => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "SMEMBERS" => {
                if args.len() != 1 {
                    return Resp::Error(
                        "ERR wrong number of args for 'smembers' command".to_owned(),
                    );
                }
                match self.db(*db_idx).and_then(|d| d.get(&args[0])) {
                    Some(KvEntry::Set(set)) => {
                        Resp::Set(set.iter().map(|m| Resp::Bulk(m.clone())).collect())
                    }
                    None => Resp::Set(Vec::new()),
                    Some(_) => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "ZADD" => {
                if args.len() < 3 || (args.len() - 1) % 2 != 0 {
                    return Resp::Error("ERR wrong number of args for 'zadd' command".to_owned());
                }
                let db = self.db_mut(*db_idx);
                let entry = db
                    .entry(args[0].clone())
                    .or_insert_with(|| KvEntry::ZSet(BTreeMap::new()));
                match entry {
                    KvEntry::ZSet(zset) => {
                        let mut added = 0i64;
                        for pair in args[1..].chunks_exact(2) {
                            let Ok(s) = std::str::from_utf8(&pair[0]) else {
                                return Resp::Error("ERR value is not a valid float".to_owned());
                            };
                            let Ok(score) = s.parse::<f64>() else {
                                return Resp::Error("ERR value is not a valid float".to_owned());
                            };
                            if zset.insert(pair[1].clone(), score).is_none() {
                                added += 1;
                            }
                        }
                        Resp::Integer(added)
                    }
                    _ => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "ZSCORE" => {
                if args.len() != 2 {
                    return Resp::Error("ERR wrong number of args for 'zscore' command".to_owned());
                }
                match self.db(*db_idx).and_then(|d| d.get(&args[0])) {
                    Some(KvEntry::ZSet(zset)) => match zset.get(&args[1]) {
                        Some(&score) => Resp::Double(score),
                        None => Resp::Null,
                    },
                    None => Resp::Null,
                    Some(_) => Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    ),
                }
            }
            "ZRANGE" => {
                if args.len() < 3 {
                    return Resp::Error("ERR wrong number of args for 'zrange' command".to_owned());
                }
                let withscores = args
                    .get(3)
                    .is_some_and(|a| a.eq_ignore_ascii_case(b"WITHSCORES"));
                let Some(entry) = self.db(*db_idx).and_then(|d| d.get(&args[0])) else {
                    return Resp::Array(Vec::new());
                };
                let KvEntry::ZSet(zset) = entry else {
                    return Resp::Error(
                        "WRONGTYPE Operation against a key holding the wrong kind of value"
                            .to_owned(),
                    );
                };
                let mut sorted: Vec<(&Vec<u8>, f64)> = zset.iter().map(|(m, &s)| (m, s)).collect();
                sorted.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(b.0)));
                let len = sorted.len() as i64;
                let mut start: i64 = std::str::from_utf8(&args[1])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let mut stop: i64 = std::str::from_utf8(&args[2])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(-1);
                if start < 0 {
                    start = (len + start).max(0);
                }
                if stop < 0 {
                    stop += len;
                }
                if start >= len || stop < start {
                    return Resp::Array(Vec::new());
                }
                let stop = stop.min(len - 1);
                let mut out = Vec::new();
                for (m, score) in &sorted[start as usize..=stop as usize] {
                    out.push(Resp::Bulk((*m).clone()));
                    if withscores {
                        out.push(Resp::Bulk(format_resp_double(*score).into_bytes()));
                    }
                }
                Resp::Array(out)
            }
            other => Resp::Error(format!(
                "ERR unknown command '{}'",
                other.to_ascii_lowercase()
            )),
        }
    }

    fn incr_by(&mut self, db_idx: usize, key: &[u8], delta: i64) -> Resp {
        let db = self.db_mut(db_idx);
        let cur = match db.get(key) {
            None => 0i64,
            Some(KvEntry::Str(b)) => {
                let Ok(s) = std::str::from_utf8(b) else {
                    return Resp::Error("ERR value is not an integer or out of range".to_owned());
                };
                let Ok(v) = s.parse::<i64>() else {
                    return Resp::Error("ERR value is not an integer or out of range".to_owned());
                };
                v
            }
            Some(_) => {
                return Resp::Error(
                    "WRONGTYPE Operation against a key holding the wrong kind of value".to_owned(),
                );
            }
        };
        let Some(next) = cur.checked_add(delta) else {
            return Resp::Error("ERR increment or decrement would overflow".to_owned());
        };
        db.insert(key.to_vec(), KvEntry::Str(next.to_string().into_bytes()));
        Resp::Integer(next)
    }
}

/// Shared execution context stored in `Lua::set_app_data` so Rust callbacks (`redis.call`, `redis.pcall`,
/// `redis.setresp`, `redis.register_function`) can access the active KV store, DB selection, and RESP mode.
struct HostCtx {
    db: Arc<Mutex<KvDb>>,
    active_db: Mutex<usize>,
    resp_ver: Mutex<u8>,
    read_only: Mutex<bool>,
    /// Active library registration buffer during `FUNCTION LOAD`.
    pending_funcs: Mutex<Option<Vec<(String, LuaRegistryKey, bool)>>>,
}

/// UserData handle representing a hash-tag shard passed into parallel scripts to exercise `UserData` + `Send`.
#[derive(Clone)]
struct ShardHandle {
    tag: String,
    ops: Arc<Mutex<u64>>,
}

impl LuaUserData for ShardHandle {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("tag", |_, this| Ok(this.tag.clone()));
        fields.add_field_method_get("ops", |_, this| Ok(*this.ops.lock().unwrap()));
    }

    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("record", |_, this, delta: u64| {
            let mut g = this.ops.lock().unwrap();
            *g += delta;
            Ok(*g)
        });
    }
}

struct RegisteredFunction {
    library: String,
    key: LuaRegistryKey,
    no_writes: bool,
}

/// Deterministic KV scripting engine built over `luagee_mlua::Lua` (`Send`!).
struct KiviHost {
    lua: Lua,
    db: Arc<Mutex<KvDb>>,
    caller_db: usize,
    script_cache: BTreeMap<String, LuaRegistryKey>,
    functions: BTreeMap<String, RegisteredFunction>,
    libraries: BTreeMap<String, Vec<String>>,
    trampoline: LuaRegistryKey,
    fuel_spent: u64,
}

impl KiviHost {
    fn new(db: Arc<Mutex<KvDb>>, hash: [u64; 2], gc_stress: GcStress) -> LuaResult<Self> {
        let keys = Keys {
            hash,
            random: RANDOM_SEED,
        };
        let lua = Lua::new_with_limits_and_keys(KIVI_LIMITS, keys)?;
        lua.set_gc_stress(gc_stress);
        lua.set_app_data(HostCtx {
            db: Arc::clone(&db),
            active_db: Mutex::new(0),
            resp_ver: Mutex::new(2),
            read_only: Mutex::new(false),
            pending_funcs: Mutex::new(None),
        });

        let trampoline_fn: LuaFunction = lua
            .load(
                r#"
                local xpcall, type, tostring = xpcall, type, tostring
                local traceback = debug.traceback
                return function(fn, pass_args, keys, argv)
                    local err_obj, err_tb
                    local ok, res = xpcall(function()
                        if pass_args then
                            return fn(keys, argv)
                        else
                            return fn()
                        end
                    end, function(e)
                        err_obj = e
                        err_tb = traceback("", 2)
                        return e
                    end)
                    if ok then
                        return true, res, nil, nil
                    end
                    return false, err_obj, type(err_obj), err_tb
                end
                "#,
            )
            .set_name("kivi_trampoline")
            .eval()?;
        let trampoline = lua.create_registry_value(trampoline_fn)?;

        install_redis_api(&lua)?;
        install_cjson_api(&lua)?;
        install_struct_api(&lua)?;
        install_global_guard(&lua)?;

        Ok(Self {
            lua,
            db,
            caller_db: 0,
            script_cache: BTreeMap::new(),
            functions: BTreeMap::new(),
            libraries: BTreeMap::new(),
            trampoline,
            fuel_spent: 0,
        })
    }

    fn cmd(&mut self, args: &[&[u8]]) -> Resp {
        let mut db = self.db.lock().unwrap();
        let rest: Vec<Vec<u8>> = args[1..].iter().map(|a| a.to_vec()).collect();
        db.exec_command(&mut self.caller_db, false, args[0], &rest)
    }

    fn script_load(&mut self, script: &str) -> Result<String, Resp> {
        let sha = sha1_hex(script.as_bytes());
        if self.script_cache.contains_key(&sha) {
            return Ok(sha);
        }
        self.lua.begin_tick();
        let before = self.lua.tick_fuel_left();
        let func = self
            .lua
            .load(script.as_bytes())
            .set_name("user_script")
            .into_function();
        self.fuel_spent = self
            .fuel_spent
            .saturating_add(before.saturating_sub(self.lua.tick_fuel_left()));
        match func {
            Ok(f) => {
                let key = self
                    .lua
                    .create_registry_value(f)
                    .map_err(|e| Resp::Error(format!("ERR {e}")))?;
                self.script_cache.insert(sha.clone(), key);
                Ok(sha)
            }
            Err(e) => Err(Resp::Error(format!("ERR Error compiling script: {e}"))),
        }
    }

    fn script_exists(&self, shas: &[&str]) -> Resp {
        Resp::Array(
            shas.iter()
                .map(|s| Resp::Integer(i64::from(self.script_cache.contains_key(*s))))
                .collect(),
        )
    }

    fn eval(&mut self, script: &str, keys: &[&str], argv: &[&str], read_only: bool) -> Resp {
        let sha = match self.script_load(script) {
            Ok(s) => s,
            Err(err) => return err,
        };
        self.evalsha(&sha, keys, argv, read_only)
    }

    fn evalsha(&mut self, sha: &str, keys: &[&str], argv: &[&str], read_only: bool) -> Resp {
        let Some(reg_key) = self.script_cache.get(sha) else {
            return Resp::Error("NOSCRIPT No matching script. Please use EVAL.".to_owned());
        };
        let func: LuaFunction = match self.lua.registry_value(reg_key) {
            Ok(f) => f,
            Err(e) => return Resp::Error(format!("ERR {e}")),
        };
        self.run_script_fn(func, sha, keys, argv, read_only, false)
    }

    fn function_load(&mut self, code: &str, replace: bool) -> Resp {
        let Some(first_line) = code.lines().next() else {
            return Resp::Error("ERR Missing library metadata".to_owned());
        };
        let Some(meta) = first_line.strip_prefix("#!lua") else {
            return Resp::Error("ERR Missing library metadata".to_owned());
        };
        let Some(lib_name) = meta
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix("name="))
        else {
            return Resp::Error("ERR Library name was not given".to_owned());
        };
        if self.libraries.contains_key(lib_name) && !replace {
            return Resp::Error(format!("ERR Library '{lib_name}' already exists"));
        }

        // Prepare pending registration buffer.
        {
            let ctx = self.lua.app_data_ref::<HostCtx>().expect("ctx");
            *ctx.pending_funcs.lock().unwrap() = Some(Vec::new());
        }

        // Skip `#!lua ...` header line while keeping line numbers intact by replacing header with `--`.
        let body = format!("--{}", &code[2..]);
        self.lua.begin_tick();
        let before = self.lua.tick_fuel_left();
        let res = self
            .lua
            .load(body.as_bytes())
            .set_name(format!("user_function:{lib_name}"))
            .exec();
        self.fuel_spent = self
            .fuel_spent
            .saturating_add(before.saturating_sub(self.lua.tick_fuel_left()));

        let pending = {
            let ctx = self.lua.app_data_ref::<HostCtx>().expect("ctx");
            ctx.pending_funcs.lock().unwrap().take().unwrap_or_default()
        };

        if let Err(err) = res {
            return Resp::Error(format!("ERR {err}"));
        }
        if pending.is_empty() {
            return Resp::Error("ERR No functions registered".to_owned());
        }

        // Check for duplicate function names across other libraries before committing atomically.
        for (fname, _, _) in &pending {
            if let Some(existing) = self.functions.get(fname) {
                if existing.library != lib_name {
                    return Resp::Error(format!("ERR Function {fname} already exists"));
                }
            }
        }

        // If replacing an existing library, remove its old functions first.
        if let Some(old_funcs) = self.libraries.remove(lib_name) {
            for old in old_funcs {
                self.functions.remove(&old);
            }
        }
        let mut names = Vec::with_capacity(pending.len());
        for (fname, key, no_writes) in pending {
            names.push(fname.clone());
            self.functions.insert(
                fname,
                RegisteredFunction {
                    library: lib_name.to_owned(),
                    key,
                    no_writes,
                },
            );
        }
        self.libraries.insert(lib_name.to_owned(), names);
        Resp::Bulk(lib_name.as_bytes().to_vec())
    }

    fn function_flush(&mut self) -> Resp {
        self.functions.clear();
        self.libraries.clear();
        Resp::SimpleStr("OK".to_owned())
    }

    fn fcall(&mut self, name: &str, keys: &[&str], argv: &[&str], read_only: bool) -> Resp {
        let Some(reg) = self.functions.get(name) else {
            return Resp::Error("ERR Function not found".to_owned());
        };
        if read_only && !reg.no_writes {
            return Resp::Error(
                "ERR Can not execute a function with write flag using fcall_ro.".to_owned(),
            );
        }
        let effective_ro = read_only || reg.no_writes;
        let func: LuaFunction = match self.lua.registry_value(&reg.key) {
            Ok(f) => f,
            Err(e) => return Resp::Error(format!("ERR {e}")),
        };
        self.run_script_fn(func, name, keys, argv, effective_ro, true)
    }

    fn run_script_fn(
        &mut self,
        func: LuaFunction,
        script_id: &str,
        keys: &[&str],
        argv: &[&str],
        read_only: bool,
        pass_args: bool,
    ) -> Resp {
        // Reset per-invocation DB to caller's DB, RESP mode to 2, and read_only flag.
        {
            let ctx = self.lua.app_data_ref::<HostCtx>().expect("ctx");
            *ctx.active_db.lock().unwrap() = self.caller_db;
            *ctx.resp_ver.lock().unwrap() = 2;
            *ctx.read_only.lock().unwrap() = read_only;
        }

        let keys_tbl = match self.lua.create_sequence_from(keys.iter().copied()) {
            Ok(t) => t,
            Err(e) => return Resp::Error(format!("ERR {e}")),
        };
        let argv_tbl = match self.lua.create_sequence_from(argv.iter().copied()) {
            Ok(t) => t,
            Err(e) => return Resp::Error(format!("ERR {e}")),
        };
        let _ = self.lua.globals().raw_set("KEYS", keys_tbl.clone());
        let _ = self.lua.globals().raw_set("ARGV", argv_tbl.clone());

        self.lua.begin_tick();
        let before = self.lua.tick_fuel_left();
        let trampoline: LuaFunction = match self.lua.registry_value(&self.trampoline) {
            Ok(f) => f,
            Err(e) => return Resp::Error(format!("ERR {e}")),
        };
        let outcome: LuaResult<(bool, LuaValue, Option<String>, Option<String>)> =
            trampoline.call((func, pass_args, keys_tbl, argv_tbl));
        self.fuel_spent = self
            .fuel_spent
            .saturating_add(before.saturating_sub(self.lua.tick_fuel_left()));

        let resp_ver = {
            let ctx = self.lua.app_data_ref::<HostCtx>().expect("ctx");
            *ctx.resp_ver.lock().unwrap()
        };

        match outcome {
            Ok((true, val, _, _)) => match lua_to_resp(&val, resp_ver) {
                Ok(r) => r,
                Err(msg) => Resp::Error(msg),
            },
            Ok((false, err_val, err_ty, err_tb)) => {
                let tb = err_tb.unwrap_or_default();
                let line_num = extract_line_from_tb(&tb).unwrap_or(1);
                // Case 1: `error({ err = "..." })` table error object (Redis/Valkey/KiviDB convention).
                if let LuaValue::Table(ref tbl) = err_val {
                    if let Ok(LuaValue::String(es)) = tbl.raw_get::<_, LuaValue>("err") {
                        let msg = sanitize_single_line(&es.to_string_lossy());
                        let with_code = if has_redis_err_code(&msg) {
                            msg
                        } else {
                            format!("ERR {msg}")
                        };
                        return Resp::Error(format!(
                            "{with_code} script: {script_id}, on @user_script:{line_num}."
                        ));
                    }
                }
                // Case 2: String error (either direct redis.call error or Lua runtime error).
                let raw = match &err_val {
                    LuaValue::String(s) => s.to_string_lossy().into_owned(),
                    LuaValue::Number(n) => format_resp_double(*n),
                    LuaValue::Integer(i) => i.to_string(),
                    _ => format!(
                        "user_script:{line_num}: (error object is a {} value)",
                        err_ty.as_deref().unwrap_or("nil")
                    ),
                };
                let first_line = raw.lines().next().unwrap_or(&raw).trim();
                if let Some(idx) = first_line.find("ERR ") {
                    if !first_line.contains("Script attempted") {
                        return Resp::Error(first_line[idx..].to_owned());
                    }
                }
                if let Some(idx) = first_line.find("WRONGTYPE ") {
                    return Resp::Error(first_line[idx..].to_owned());
                }
                let err_line = extract_line_number(first_line).unwrap_or(line_num);
                Resp::Error(format!(
                    "ERR {first_line} script: {script_id}, on @user_script:{err_line}."
                ))
            }
            Err(err) => Resp::Error(format!("ERR {err}")),
        }
    }
}

fn has_redis_err_code(msg: &str) -> bool {
    let first = msg.split_whitespace().next().unwrap_or("");
    !first.is_empty()
        && msg.contains(' ')
        && first
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn extract_line_from_tb(tb: &str) -> Option<u32> {
    for line in tb.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("user_script:") {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(n) = digits.parse() {
                return Some(n);
            }
        }
    }
    None
}

fn extract_line_number(msg: &str) -> Option<u32> {
    let rest = msg.strip_prefix("user_script:")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn sanitize_single_line(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect()
}

fn f64_to_redis_int(n: f64) -> i64 {
    if n.is_nan()
        || !n.is_finite()
        || n >= 9_223_372_036_854_775_808.0
        || n < -9_223_372_036_854_775_808.0
    {
        i64::MIN
    } else {
        n.trunc() as i64
    }
}

fn lua_to_resp(val: &LuaValue, resp_ver: u8) -> Result<Resp, String> {
    match val {
        LuaValue::Nil => Ok(Resp::Null),
        LuaValue::Boolean(b) => {
            if resp_ver == 3 {
                Ok(Resp::Bool(*b))
            } else if *b {
                Ok(Resp::Integer(1))
            } else {
                Ok(Resp::Null)
            }
        }
        LuaValue::Integer(i) => Ok(Resp::Integer(*i)),
        LuaValue::Number(n) => Ok(Resp::Integer(f64_to_redis_int(*n))),
        LuaValue::String(s) => Ok(Resp::Bulk(s.as_bytes().to_vec())),
        LuaValue::Table(t) => table_to_resp(t, resp_ver),
        _ => Ok(Resp::Null),
    }
}

fn table_to_resp(t: &LuaTable, resp_ver: u8) -> Result<Resp, String> {
    if let Ok(LuaValue::String(ok_s)) = t.raw_get::<_, LuaValue>("ok") {
        return Ok(Resp::SimpleStr(sanitize_single_line(
            &ok_s.to_string_lossy(),
        )));
    }
    if let Ok(LuaValue::String(err_s)) = t.raw_get::<_, LuaValue>("err") {
        return Ok(Resp::Error(sanitize_single_line(&err_s.to_string_lossy())));
    }
    if let Ok(LuaValue::Table(map_t)) = t.raw_get::<_, LuaValue>("map") {
        let mut pairs = Vec::new();
        for pair in map_t.pairs::<LuaValue, LuaValue>() {
            let (k, v) = pair.map_err(|e| format!("ERR {e}"))?;
            pairs.push((lua_to_resp(&k, resp_ver)?, lua_to_resp(&v, resp_ver)?));
        }
        return Ok(Resp::Map(pairs));
    }
    if let Ok(LuaValue::Table(set_t)) = t.raw_get::<_, LuaValue>("set") {
        let mut items = Vec::new();
        for pair in set_t.pairs::<LuaValue, LuaValue>() {
            let (k, _) = pair.map_err(|e| format!("ERR {e}"))?;
            items.push(lua_to_resp(&k, resp_ver)?);
        }
        return Ok(Resp::Set(items));
    }
    if let Ok(val) = t.raw_get::<_, LuaValue>("double") {
        if let Some(d) = val.as_number() {
            return Ok(Resp::Double(d));
        }
    }
    if let Ok(LuaValue::String(bn)) = t.raw_get::<_, LuaValue>("big_number") {
        return Ok(Resp::BigNumber(bn.to_string_lossy().into_owned()));
    }
    if let Ok(LuaValue::Table(vs)) = t.raw_get::<_, LuaValue>("verbatim_string") {
        let fmt_val = vs
            .raw_get::<_, LuaValue>("format")
            .map_err(|e| format!("ERR {e}"))?;
        let LuaValue::String(fmt_s) = fmt_val else {
            return Err("ERR verbatim_string.format must be a string".to_owned());
        };
        let str_val = vs
            .raw_get::<_, LuaValue>("string")
            .map_err(|e| format!("ERR {e}"))?;
        let LuaValue::String(data_s) = str_val else {
            return Err("ERR verbatim_string.string must be a string".to_owned());
        };
        return Ok(Resp::Verbatim {
            format: fmt_s.to_string_lossy().into_owned(),
            data: data_s.as_bytes().to_vec(),
        });
    }

    // Sequential array conversion: stop at first `nil`.
    let mut items = Vec::new();
    let mut idx = 1i64;
    loop {
        let v = t
            .raw_get::<i64, LuaValue>(idx)
            .map_err(|e| format!("ERR {e}"))?;
        if v.is_nil() {
            break;
        }
        items.push(lua_to_resp(&v, resp_ver)?);
        idx += 1;
    }
    Ok(Resp::Array(items))
}

fn resp_to_lua(lua: &Lua, resp: &Resp, resp_ver: u8) -> LuaResult<LuaValue> {
    match resp {
        Resp::SimpleStr(s) => {
            let t = lua.create_table()?;
            t.raw_set("ok", s.as_str())?;
            Ok(LuaValue::Table(t))
        }
        Resp::Error(e) => {
            let t = lua.create_table()?;
            t.raw_set("err", e.as_str())?;
            Ok(LuaValue::Table(t))
        }
        Resp::Integer(n) => Ok(LuaValue::Integer(*n)),
        Resp::Bulk(b) => Ok(LuaValue::String(lua.create_string(b)?)),
        Resp::Null => {
            if resp_ver == 3 {
                Ok(LuaValue::Nil)
            } else {
                Ok(LuaValue::Boolean(false))
            }
        }
        Resp::Bool(b) => Ok(LuaValue::Boolean(*b)),
        Resp::Double(d) => {
            if resp_ver == 3 {
                let t = lua.create_table()?;
                t.raw_set("double", *d)?;
                Ok(LuaValue::Table(t))
            } else {
                Ok(LuaValue::String(
                    lua.create_string(format_resp_double(*d).as_bytes())?,
                ))
            }
        }
        Resp::BigNumber(s) => {
            if resp_ver == 3 {
                let t = lua.create_table()?;
                t.raw_set("big_number", s.as_str())?;
                Ok(LuaValue::Table(t))
            } else {
                Ok(LuaValue::String(lua.create_string(s.as_bytes())?))
            }
        }
        Resp::Verbatim { format, data } => {
            if resp_ver == 3 {
                let inner = lua.create_table()?;
                inner.raw_set("format", format.as_str())?;
                inner.raw_set("string", lua.create_string(data)?)?;
                let outer = lua.create_table()?;
                outer.raw_set("verbatim_string", inner)?;
                Ok(LuaValue::Table(outer))
            } else {
                Ok(LuaValue::String(lua.create_string(data)?))
            }
        }
        Resp::Array(items) => {
            let t = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, item) in items.iter().enumerate() {
                t.raw_set((i + 1) as i64, resp_to_lua(lua, item, resp_ver)?)?;
            }
            Ok(LuaValue::Table(t))
        }
        Resp::Map(pairs) => {
            if resp_ver == 3 {
                let m = lua.create_table_with_capacity(0, pairs.len())?;
                for (k, v) in pairs {
                    m.raw_set(
                        resp_to_lua(lua, k, resp_ver)?,
                        resp_to_lua(lua, v, resp_ver)?,
                    )?;
                }
                let outer = lua.create_table()?;
                outer.raw_set("map", m)?;
                Ok(LuaValue::Table(outer))
            } else {
                let flat = lua.create_table_with_capacity(pairs.len() * 2, 0)?;
                let mut idx = 1i64;
                for (k, v) in pairs {
                    flat.raw_set(idx, resp_to_lua(lua, k, resp_ver)?)?;
                    idx += 1;
                    flat.raw_set(idx, resp_to_lua(lua, v, resp_ver)?)?;
                    idx += 1;
                }
                Ok(LuaValue::Table(flat))
            }
        }
        Resp::Set(items) => {
            if resp_ver == 3 {
                let s = lua.create_table_with_capacity(0, items.len())?;
                for item in items {
                    s.raw_set(resp_to_lua(lua, item, resp_ver)?, true)?;
                }
                let outer = lua.create_table()?;
                outer.raw_set("set", s)?;
                Ok(LuaValue::Table(outer))
            } else {
                let arr = lua.create_table_with_capacity(items.len(), 0)?;
                for (i, item) in items.iter().enumerate() {
                    arr.raw_set((i + 1) as i64, resp_to_lua(lua, item, resp_ver)?)?;
                }
                Ok(LuaValue::Table(arr))
            }
        }
    }
}

fn lua_arg_to_bytes(v: &LuaValue) -> LuaResult<Vec<u8>> {
    match v {
        LuaValue::String(s) => Ok(s.as_bytes().to_vec()),
        LuaValue::Integer(i) => Ok(i.to_string().into_bytes()),
        LuaValue::Number(n) => Ok(format_resp_double(*n).into_bytes()),
        _ => Err(LuaError::runtime(
            "Lua redis() command arguments must be strings or integers",
        )),
    }
}

fn install_redis_api(lua: &Lua) -> LuaResult<()> {
    let redis = lua.create_table()?;

    let dispatch = |lua: &Lua, args: LuaMultiValue, raise_on_err: bool| -> LuaResult<LuaValue> {
        let mut iter = args.into_iter();
        let Some(cmd_val) = iter.next() else {
            return Err(LuaError::runtime(
                "Please specify at least one argument for redis.call()",
            ));
        };
        let cmd_bytes = lua_arg_to_bytes(&cmd_val)?;
        let mut arg_bytes = Vec::new();
        for a in iter {
            arg_bytes.push(lua_arg_to_bytes(&a)?);
        }
        let (reply, resp_ver) = {
            let ctx = lua.app_data_ref::<HostCtx>().expect("ctx");
            let mut db = ctx.db.lock().unwrap();
            let mut active_db = ctx.active_db.lock().unwrap();
            let read_only = *ctx.read_only.lock().unwrap();
            let ver = *ctx.resp_ver.lock().unwrap();
            let r = db.exec_command(&mut active_db, read_only, &cmd_bytes, &arg_bytes);
            (r, ver)
        };
        if let Resp::Error(ref msg) = reply {
            if raise_on_err {
                return Err(LuaError::runtime(msg.clone()));
            }
        }
        resp_to_lua(lua, &reply, resp_ver)
    };

    redis.raw_set(
        "call",
        lua.create_function(move |lua, args: LuaMultiValue| dispatch(lua, args, true))?,
    )?;
    redis.raw_set(
        "pcall",
        lua.create_function(move |lua, args: LuaMultiValue| dispatch(lua, args, false))?,
    )?;
    redis.raw_set(
        "setresp",
        lua.create_function(|lua, ver: i64| {
            if ver != 2 && ver != 3 {
                return Err(LuaError::runtime("RESP version must be 2 or 3."));
            }
            let ctx = lua.app_data_ref::<HostCtx>().expect("ctx");
            *ctx.resp_ver.lock().unwrap() = ver as u8;
            Ok(())
        })?,
    )?;
    redis.raw_set(
        "status_reply",
        lua.create_function(|lua, msg: String| {
            let t = lua.create_table()?;
            t.raw_set("ok", msg)?;
            Ok(t)
        })?,
    )?;
    redis.raw_set(
        "error_reply",
        lua.create_function(|lua, msg: String| {
            let t = lua.create_table()?;
            let formatted = if msg.contains(' ') {
                msg
            } else {
                format!("ERR {msg}")
            };
            t.raw_set("err", formatted)?;
            Ok(t)
        })?,
    )?;
    redis.raw_set(
        "sha1hex",
        lua.create_function(|_, input: LuaValue| {
            let bytes = lua_arg_to_bytes(&input)?;
            Ok(sha1_hex(&bytes))
        })?,
    )?;
    redis.raw_set(
        "register_function",
        lua.create_function(|lua, args: LuaMultiValue| {
            let mut it = args.into_iter();
            let first = it
                .next()
                .ok_or_else(|| LuaError::runtime("wrong number of arguments"))?;
            let (name, cb, no_writes) = match first {
                LuaValue::String(s) => {
                    let cb_val = it
                        .next()
                        .ok_or_else(|| LuaError::runtime("missing callback"))?;
                    let LuaValue::Function(cb) = cb_val else {
                        return Err(LuaError::runtime("callback must be a function"));
                    };
                    (s.to_str()?.to_owned(), cb, false)
                }
                LuaValue::Table(spec) => {
                    let name: String = spec.raw_get("function_name")?;
                    let cb: LuaFunction = spec.raw_get("callback")?;
                    let mut no_writes = false;
                    if let Ok(LuaValue::Table(flags)) = spec.raw_get::<_, LuaValue>("flags") {
                        for item in flags.sequence_values::<String>() {
                            if item? == "no-writes" {
                                no_writes = true;
                            }
                        }
                    }
                    (name, cb, no_writes)
                }
                _ => return Err(LuaError::runtime("invalid register_function arguments")),
            };
            let reg_key = lua.create_registry_value(cb)?;
            let ctx = lua.app_data_ref::<HostCtx>().expect("ctx");
            let mut guard = ctx.pending_funcs.lock().unwrap();
            let Some(vec) = guard.as_mut() else {
                return Err(LuaError::runtime(
                    "register_function may only be called during FUNCTION LOAD",
                ));
            };
            vec.push((name, reg_key, no_writes));
            Ok(())
        })?,
    )?;

    lua.globals().raw_set("redis", redis)?;
    Ok(())
}

fn install_global_guard(lua: &Lua) -> LuaResult<()> {
    let mt = lua.create_table()?;
    mt.raw_set(
        "__index",
        lua.create_function(
            |_, (_g, name): (LuaTable, LuaValue)| -> LuaResult<LuaValue> {
                Err(LuaError::runtime(format!(
                    "Script attempted to access nonexistent global variable '{name}'"
                )))
            },
        )?,
    )?;
    mt.raw_set(
        "__newindex",
        lua.create_function(
            |_, (_g, _name, _v): (LuaTable, LuaValue, LuaValue)| -> LuaResult<()> {
                Err(LuaError::runtime("Attempt to modify a readonly table"))
            },
        )?,
    )?;
    lua.globals().set_metatable(Some(mt))?;
    Ok(())
}

// =================================================================================================
// Minimal Zero-Dependency `cjson` & `struct` Libraries over `luagee_mlua`
// =================================================================================================

fn install_cjson_api(lua: &Lua) -> LuaResult<()> {
    let cjson = lua.create_table()?;
    cjson.raw_set(
        "encode",
        lua.create_function(|_, val: LuaValue| {
            let mut out = String::new();
            json_encode(&val, &mut out)?;
            Ok(out)
        })?,
    )?;
    cjson.raw_set(
        "decode",
        lua.create_function(|lua, text: String| {
            let mut p = JsonParser {
                src: text.as_bytes(),
                pos: 0,
            };
            p.parse_value(lua)
        })?,
    )?;
    lua.globals().raw_set("cjson", cjson)?;
    Ok(())
}

fn json_encode(val: &LuaValue, out: &mut String) -> LuaResult<()> {
    match val {
        LuaValue::Nil => out.push_str("null"),
        LuaValue::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        LuaValue::Integer(i) => out.push_str(&i.to_string()),
        LuaValue::Number(n) => {
            if !n.is_finite() {
                return Err(LuaError::runtime("Cannot serialise NaN/Inf to JSON"));
            }
            out.push_str(&format_resp_double(*n));
        }
        LuaValue::String(s) => {
            out.push('"');
            for ch in s.to_string_lossy().chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        LuaValue::Table(t) => {
            // Check whether table is a pure 1..=N array.
            let mut is_array = true;
            let mut max_idx = 0i64;
            let mut count = 0usize;
            for pair in t.pairs::<LuaValue, LuaValue>() {
                let (k, _) = pair?;
                count += 1;
                if let Some(i) = k.as_integer() {
                    if i >= 1 {
                        max_idx = max_idx.max(i);
                        continue;
                    }
                }
                is_array = false;
                break;
            }
            if is_array && count > 0 && max_idx as usize == count {
                out.push('[');
                for idx in 1..=max_idx {
                    if idx > 1 {
                        out.push(',');
                    }
                    let v: LuaValue = t.raw_get(idx)?;
                    json_encode(&v, out)?;
                }
                out.push(']');
            } else {
                out.push('{');
                let mut first = true;
                for pair in t.pairs::<LuaValue, LuaValue>() {
                    let (k, v) = pair?;
                    if !first {
                        out.push(',');
                    }
                    first = false;
                    let key_str = k.to_string();
                    out.push('"');
                    out.push_str(&key_str.replace('\\', "\\\\").replace('"', "\\\""));
                    out.push_str("\":");
                    json_encode(&v, out)?;
                }
                out.push('}');
            }
        }
        other => {
            return Err(LuaError::runtime(format!(
                "Cannot serialise {} to JSON",
                other.type_name()
            )));
        }
    }
    Ok(())
}

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl JsonParser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self, lua: &Lua) -> LuaResult<LuaValue> {
        self.skip_ws();
        let Some(&b) = self.src.get(self.pos) else {
            return Err(LuaError::runtime("Expected JSON value"));
        };
        match b {
            b'{' => {
                self.pos += 1;
                let tbl = lua.create_table()?;
                self.skip_ws();
                if self.src.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                    return Ok(LuaValue::Table(tbl));
                }
                loop {
                    self.skip_ws();
                    let key = self.parse_string()?;
                    self.skip_ws();
                    if self.src.get(self.pos) != Some(&b':') {
                        return Err(LuaError::runtime("Expected ':' in JSON object"));
                    }
                    self.pos += 1;
                    let val = self.parse_value(lua)?;
                    tbl.raw_set(key, val)?;
                    self.skip_ws();
                    match self.src.get(self.pos) {
                        Some(&b',') => self.pos += 1,
                        Some(&b'}') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err(LuaError::runtime("Expected ',' or '}' in JSON object")),
                    }
                }
                Ok(LuaValue::Table(tbl))
            }
            b'[' => {
                self.pos += 1;
                let tbl = lua.create_table()?;
                self.skip_ws();
                if self.src.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                    return Ok(LuaValue::Table(tbl));
                }
                let mut idx = 1i64;
                loop {
                    let val = self.parse_value(lua)?;
                    tbl.raw_set(idx, val)?;
                    idx += 1;
                    self.skip_ws();
                    match self.src.get(self.pos) {
                        Some(&b',') => self.pos += 1,
                        Some(&b']') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err(LuaError::runtime("Expected ',' or ']' in JSON array")),
                    }
                }
                Ok(LuaValue::Table(tbl))
            }
            b'"' => {
                let s = self.parse_string()?;
                Ok(LuaValue::String(lua.create_string(s)?))
            }
            b't' if self.src[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Ok(LuaValue::Boolean(true))
            }
            b'f' if self.src[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Ok(LuaValue::Boolean(false))
            }
            b'n' if self.src[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(LuaValue::Nil)
            }
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                while self.pos < self.src.len()
                    && matches!(
                        self.src[self.pos],
                        b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                    )
                {
                    self.pos += 1;
                }
                let text = std::str::from_utf8(&self.src[start..self.pos])
                    .map_err(|e| LuaError::runtime(e.to_string()))?;
                let num: f64 = text
                    .parse()
                    .map_err(|_| LuaError::runtime(format!("invalid JSON number {text}")))?;
                Ok(LuaValue::Number(num))
            }
            _ => Err(LuaError::runtime("Unexpected character in JSON")),
        }
    }

    fn parse_string(&mut self) -> LuaResult<String> {
        if self.src.get(self.pos) != Some(&b'"') {
            return Err(LuaError::runtime("Expected '\"'"));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let esc = *self
                    .src
                    .get(self.pos)
                    .ok_or_else(|| LuaError::runtime("Unexpected EOF in JSON string"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    other => out.push(other as char),
                }
            } else {
                out.push(b as char);
            }
        }
        Err(LuaError::runtime("Unterminated JSON string"))
    }
}

fn install_struct_api(lua: &Lua) -> LuaResult<()> {
    let st = lua.create_table()?;
    st.raw_set(
        "pack",
        lua.create_function(|lua, args: LuaMultiValue| {
            let mut it = args.into_iter();
            let fmt_val = it
                .next()
                .ok_or_else(|| LuaError::runtime("missing format"))?;
            let LuaValue::String(fmt_s) = fmt_val else {
                return Err(LuaError::runtime("format must be string"));
            };
            let fmt = fmt_s.to_str()?;
            let mut big_endian = false;
            let mut out = Vec::new();
            let chars: Vec<char> = fmt.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                match chars[i] {
                    '>' => big_endian = true,
                    '<' => big_endian = false,
                    ' ' | '\t' => {}
                    'b' | 'B' => {
                        let v = it.next().and_then(|v| v.as_integer()).unwrap_or(0);
                        out.push(v as u8);
                    }
                    'h' | 'H' => {
                        let v = it.next().and_then(|v| v.as_integer()).unwrap_or(0) as u16;
                        out.extend_from_slice(&if big_endian {
                            v.to_be_bytes()
                        } else {
                            v.to_le_bytes()
                        });
                    }
                    'i' | 'I' => {
                        let v = it.next().and_then(|v| v.as_integer()).unwrap_or(0) as u32;
                        out.extend_from_slice(&if big_endian {
                            v.to_be_bytes()
                        } else {
                            v.to_le_bytes()
                        });
                    }
                    'l' | 'L' | 'T' => {
                        let v = it.next().and_then(|v| v.as_integer()).unwrap_or(0) as u64;
                        out.extend_from_slice(&if big_endian {
                            v.to_be_bytes()
                        } else {
                            v.to_le_bytes()
                        });
                    }
                    'f' => {
                        let v = it.next().and_then(|v| v.as_number()).unwrap_or(0.0) as f32;
                        out.extend_from_slice(&if big_endian {
                            v.to_be_bytes()
                        } else {
                            v.to_le_bytes()
                        });
                    }
                    'd' => {
                        let v = it.next().and_then(|v| v.as_number()).unwrap_or(0.0);
                        out.extend_from_slice(&if big_endian {
                            v.to_be_bytes()
                        } else {
                            v.to_le_bytes()
                        });
                    }
                    's' => {
                        let v = it
                            .next()
                            .ok_or_else(|| LuaError::runtime("missing string arg"))?;
                        let b = lua_arg_to_bytes(&v)?;
                        out.extend_from_slice(&b);
                        out.push(0);
                    }
                    'c' => {
                        i += 1;
                        let mut n = 0usize;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            n = n * 10 + (chars[i] as usize - '0' as usize);
                            i += 1;
                        }
                        let v = it
                            .next()
                            .ok_or_else(|| LuaError::runtime("missing string arg"))?;
                        let b = lua_arg_to_bytes(&v)?;
                        for k in 0..n {
                            out.push(*b.get(k).unwrap_or(&0));
                        }
                        continue;
                    }
                    other => {
                        return Err(LuaError::runtime(format!(
                            "invalid struct option '{other}'"
                        )));
                    }
                }
                i += 1;
            }
            lua.create_string(&out)
        })?,
    )?;
    st.raw_set(
        "unpack",
        lua.create_function(
            |lua, (fmt, data, start): (String, LuaString, Option<usize>)| {
                let bytes = data.as_bytes();
                let mut pos = start.unwrap_or(1).saturating_sub(1);
                let mut big_endian = false;
                let mut results = LuaMultiValue::new();
                let chars: Vec<char> = fmt.chars().collect();
                let mut i = 0;
                while i < chars.len() {
                    match chars[i] {
                        '>' => big_endian = true,
                        '<' => big_endian = false,
                        ' ' | '\t' => {}
                        'b' => {
                            let v = *bytes
                                .get(pos)
                                .ok_or_else(|| LuaError::runtime("data too short"))?
                                as i8;
                            pos += 1;
                            results.push_back(LuaValue::Integer(i64::from(v)));
                        }
                        'B' => {
                            let v = *bytes
                                .get(pos)
                                .ok_or_else(|| LuaError::runtime("data too short"))?;
                            pos += 1;
                            results.push_back(LuaValue::Integer(i64::from(v)));
                        }
                        'h' | 'H' => {
                            let sl = bytes
                                .get(pos..pos + 2)
                                .ok_or_else(|| LuaError::runtime("data too short"))?;
                            pos += 2;
                            let arr = [sl[0], sl[1]];
                            let val = if chars[i] == 'h' {
                                i64::from(if big_endian {
                                    i16::from_be_bytes(arr)
                                } else {
                                    i16::from_le_bytes(arr)
                                })
                            } else {
                                i64::from(if big_endian {
                                    u16::from_be_bytes(arr)
                                } else {
                                    u16::from_le_bytes(arr)
                                })
                            };
                            results.push_back(LuaValue::Integer(val));
                        }
                        'i' | 'I' => {
                            let sl = bytes
                                .get(pos..pos + 4)
                                .ok_or_else(|| LuaError::runtime("data too short"))?;
                            pos += 4;
                            let arr = [sl[0], sl[1], sl[2], sl[3]];
                            let val = if chars[i] == 'i' {
                                i64::from(if big_endian {
                                    i32::from_be_bytes(arr)
                                } else {
                                    i32::from_le_bytes(arr)
                                })
                            } else {
                                i64::from(if big_endian {
                                    u32::from_be_bytes(arr)
                                } else {
                                    u32::from_le_bytes(arr)
                                })
                            };
                            results.push_back(LuaValue::Integer(val));
                        }
                        'l' | 'L' | 'T' => {
                            let sl = bytes
                                .get(pos..pos + 8)
                                .ok_or_else(|| LuaError::runtime("data too short"))?;
                            pos += 8;
                            let arr = [sl[0], sl[1], sl[2], sl[3], sl[4], sl[5], sl[6], sl[7]];
                            let val = if big_endian {
                                i64::from_be_bytes(arr)
                            } else {
                                i64::from_le_bytes(arr)
                            };
                            results.push_back(LuaValue::Integer(val));
                        }
                        'f' => {
                            let sl = bytes
                                .get(pos..pos + 4)
                                .ok_or_else(|| LuaError::runtime("data too short"))?;
                            pos += 4;
                            let arr = [sl[0], sl[1], sl[2], sl[3]];
                            let val = if big_endian {
                                f32::from_be_bytes(arr)
                            } else {
                                f32::from_le_bytes(arr)
                            };
                            results.push_back(LuaValue::Number(f64::from(val)));
                        }
                        'd' => {
                            let sl = bytes
                                .get(pos..pos + 8)
                                .ok_or_else(|| LuaError::runtime("data too short"))?;
                            pos += 8;
                            let arr = [sl[0], sl[1], sl[2], sl[3], sl[4], sl[5], sl[6], sl[7]];
                            let val = if big_endian {
                                f64::from_be_bytes(arr)
                            } else {
                                f64::from_le_bytes(arr)
                            };
                            results.push_back(LuaValue::Number(val));
                        }
                        's' => {
                            let end = bytes[pos..]
                                .iter()
                                .position(|&b| b == 0)
                                .ok_or_else(|| LuaError::runtime("unfinished string"))?;
                            let s = lua.create_string(&bytes[pos..pos + end])?;
                            pos += end + 1;
                            results.push_back(LuaValue::String(s));
                        }
                        'c' => {
                            i += 1;
                            let mut n = 0usize;
                            while i < chars.len() && chars[i].is_ascii_digit() {
                                n = n * 10 + (chars[i] as usize - '0' as usize);
                                i += 1;
                            }
                            let sl = bytes
                                .get(pos..pos + n)
                                .ok_or_else(|| LuaError::runtime("data too short"))?;
                            pos += n;
                            results.push_back(LuaValue::String(lua.create_string(sl)?));
                            continue;
                        }
                        other => {
                            return Err(LuaError::runtime(format!(
                                "invalid struct option '{other}'"
                            )));
                        }
                    }
                    i += 1;
                }
                results.push_back(LuaValue::Integer((pos + 1) as i64));
                Ok(results)
            },
        )?,
    )?;
    st.raw_set(
        "size",
        lua.create_function(|_, fmt: String| {
            let mut total = 0i64;
            let chars: Vec<char> = fmt.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                match chars[i] {
                    '>' | '<' | ' ' | '\t' => {}
                    'b' | 'B' => total += 1,
                    'h' | 'H' => total += 2,
                    'i' | 'I' | 'f' => total += 4,
                    'l' | 'L' | 'T' | 'd' => total += 8,
                    'c' => {
                        i += 1;
                        let mut n = 0i64;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            n = n * 10 + (chars[i] as i64 - '0' as i64);
                            i += 1;
                        }
                        total += n;
                        continue;
                    }
                    other => {
                        return Err(LuaError::runtime(format!(
                            "invalid struct option '{other}'"
                        )));
                    }
                }
                i += 1;
            }
            Ok(total)
        })?,
    )?;
    lua.globals().raw_set("struct", st)?;
    Ok(())
}

// =================================================================================================
// Suite Runner: `SCRIPT_REPLIES` + Named `luascripting.rs` Cases + Parallel `Send` Shards
// =================================================================================================

struct SuiteSummary {
    transcript_sha256: String,
    script_replies_passed: usize,
    skipped_lua54: usize,
    skipped_os_clock: usize,
    feature_cases_passed: usize,
    parallel_scripts_run: usize,
    fuel_spent: u64,
    elapsed_ms: u128,
}

fn find_lit<'a>(parsed: &'a ParsedKividb, fn_name: &str, needle: &str) -> Result<&'a str, String> {
    let lits = parsed
        .fn_scripts
        .get(fn_name)
        .ok_or_else(|| format!("missing upstream test function {fn_name}"))?;
    lits.iter()
        .find(|s| s.contains(needle))
        .map(String::as_str)
        .ok_or_else(|| format!("missing script containing {needle:?} in {fn_name}"))
}

#[derive(Clone, Copy)]
enum ShardExecution {
    Local,
    Send,
    Parallel,
}

fn run_suite(
    parsed: &ParsedKividb,
    hash: [u64; 2],
    gc_stress: GcStress,
    execution: ShardExecution,
) -> Result<SuiteSummary, String> {
    let began = Instant::now();
    let mut hasher = Sha256::new();
    let mut total_fuel = 0u64;

    // ---------------------------------------------------------------------------------------------
    // Part 1: Execute ALL pure Lua 5.1 entries of upstream `SCRIPT_REPLIES` in BOTH RESP2 & RESP3!
    // ---------------------------------------------------------------------------------------------
    let db = Arc::new(Mutex::new(KvDb::default()));
    let mut host = KiviHost::new(Arc::clone(&db), hash, gc_stress)
        .map_err(|e| format!("KiviHost::new: {e}"))?;
    let mut script_replies_passed = 0usize;

    for case in &parsed.script_replies {
        for (resp3, expected) in [(false, &case.resp2), (true, &case.resp3)] {
            host.cmd(&[b"FLUSHALL"]);
            host.cmd(&[b"SET", b"fz:str", b"abc"]);
            host.cmd(&[b"RPUSH", b"fz:l", b"a", b"b", b""]);
            host.cmd(&[b"HSET", b"fz:h", b"a", b"1"]);
            host.cmd(&[b"SADD", b"fz:s1", b"m"]);
            host.cmd(&[b"ZADD", b"fz:z", b"1.5", b"a"]);
            host.cmd(&[b"SET", b"fz:n", b"0"]);

            let reply = host.eval(&case.script, &["fz:k"], &["argv1", "argv2"], false);
            let got = reply.to_wire(resp3);
            if got != *expected {
                return Err(format!(
                    "SCRIPT_REPLIES[{}] (resp3={resp3}) mismatch for {:?}:\n  got:  {:?}\n  want: {:?}",
                    case.index,
                    case.script,
                    String::from_utf8_lossy(&got),
                    String::from_utf8_lossy(expected),
                ));
            }
            hasher.update(format!("SR:{}:{}:", case.index, u8::from(resp3)).as_bytes());
            hasher.update(&got);
        }
        script_replies_passed += 1;
    }

    // ---------------------------------------------------------------------------------------------
    // Part 2: Run real upstream `luascripting.rs` scenarios parsed at runtime from `luascripting.rs`!
    // ---------------------------------------------------------------------------------------------
    let mut feature_cases_passed = 0usize;
    let mut record = |label: &str, resp: &Resp| {
        hasher.update(format!("FEAT:{label}:").as_bytes());
        hasher.update(&resp.to_wire(false));
    };

    // 2.1 test_eval_select_does_not_leak_db
    {
        host.cmd(&[b"FLUSHALL"]);
        host.caller_db = 0;
        host.cmd(&[b"SET", b"sentinel", b"db0_value"]);
        let sc = find_lit(parsed, "test_eval_select_does_not_leak_db", "SELECT")?;
        let r = host.eval(sc, &[], &[], false);
        record("eval_select", &r);
        assert_eq!(
            host.cmd(&[b"GET", b"sentinel"]),
            Resp::Bulk(b"db0_value".to_vec())
        );
        host.cmd(&[b"SELECT", b"9"]);
        assert_eq!(
            host.cmd(&[b"GET", b"sentinel"]),
            Resp::Bulk(b"db9_value".to_vec())
        );
        host.cmd(&[b"SELECT", b"0"]);
        feature_cases_passed += 1;
    }

    // 2.2 test_fcall_select_does_not_leak_db
    {
        host.cmd(&[b"FLUSHALL"]);
        host.function_flush();
        host.cmd(&[b"SET", b"sentinel", b"db0_value"]);
        let lib = find_lit(parsed, "test_fcall_select_does_not_leak_db", "#!lua")?;
        let load_r = host.function_load(lib, false);
        assert_eq!(load_r, Resp::Bulk(b"dbtest".to_vec()));
        let call_r = host.fcall("selecttest", &[], &[], false);
        assert_eq!(call_r, Resp::Integer(1));
        assert_eq!(
            host.cmd(&[b"GET", b"sentinel"]),
            Resp::Bulk(b"db0_value".to_vec())
        );
        record("fcall_select", &call_r);
        feature_cases_passed += 1;
    }

    // 2.3 test_metamethod_can_call_redis (reentrant Lua __index -> Rust redis.call)
    {
        host.cmd(&[b"FLUSHALL"]);
        host.cmd(&[b"SET", b"counter", b"0"]);
        let sc = find_lit(parsed, "test_metamethod_can_call_redis", "mt.__index")?;
        let r = host.eval(sc, &[], &[], false);
        assert_eq!(r, Resp::Integer(1));
        assert_eq!(host.cmd(&[b"GET", b"counter"]), Resp::Bulk(b"1".to_vec()));
        record("metamethod_redis", &r);
        feature_cases_passed += 1;
    }

    // 2.4 test_function_load_and_fcall + replace + duplicate + flush + keys_and_argv + flags
    {
        host.cmd(&[b"FLUSHALL"]);
        host.function_flush();
        let lib = find_lit(parsed, "test_function_load_and_fcall", "#!lua")?;
        let loaded = host.function_load(lib, false);
        record("fn_load", &loaded);
        assert_eq!(loaded, Resp::Bulk(b"mylib".to_vec()));
        let dup = host.function_load(lib, false);
        assert!(matches!(dup, Resp::Error(_)));
        let rep = host.function_load(lib, true);
        assert_eq!(rep, loaded);
        let myfn_r = host.fcall("myfn", &[], &["hello"], false);
        assert_eq!(myfn_r, Resp::Bulk(b"hello".to_vec()));
        record("fn_fcall", &myfn_r);
        feature_cases_passed += 1;

        host.cmd(&[b"SET", b"mykey", b"myvalue"]);
        let keys_lib = find_lit(parsed, "test_function_keys_and_argv", "#!lua")?;
        let klib_r = host.function_load(keys_lib, true);
        assert_eq!(klib_r, Resp::Bulk(b"klib".to_vec()));
        let getkey_r = host.fcall("getkey", &["mykey"], &[], false);
        assert_eq!(getkey_r, Resp::Bulk(b"myvalue".to_vec()));
        record("fn_keys_argv", &getkey_r);
        feature_cases_passed += 1;

        let flags_lib = find_lit(parsed, "test_function_flags", "#!lua")?;
        host.function_flush();
        assert_eq!(
            host.function_load(flags_lib, false),
            Resp::Bulk(b"flagged".to_vec())
        );
        host.cmd(&[b"SET", b"fk", b"hello"]);
        let rd = host.fcall("reads", &["fk"], &[], true);
        assert_eq!(rd, Resp::Bulk(b"hello".to_vec()));
        let lie = host.fcall("lies", &["fk"], &[], true);
        assert!(matches!(lie, Resp::Error(_)));
        let wr_ro = host.fcall("writes", &["fk"], &[], true);
        assert!(matches!(wr_ro, Resp::Error(_)));
        let wr = host.fcall("writes", &["fk"], &[], false);
        assert_eq!(wr, Resp::SimpleStr("OK".to_owned()));
        record("fn_flags", &rd);
        feature_cases_passed += 1;
    }

    // 2.5 test_script_load_and_evalsha + noscript + script_exists
    {
        let sc = find_lit(parsed, "test_script_load_and_evalsha", "return")?;
        let sha = host
            .script_load(sc)
            .map_err(|e| format!("script_load: {e:?}"))?;
        assert_eq!(sha.len(), 40);
        let exists = host.script_exists(&[&sha, "0000000000000000000000000000000000000000"]);
        assert_eq!(
            exists,
            Resp::Array(vec![Resp::Integer(1), Resp::Integer(0)])
        );
        let r = host.evalsha(&sha, &[], &[], false);
        assert_eq!(r, Resp::Bulk(b"loaded".to_vec()));
        record("evalsha", &r);
        let miss = host.evalsha("0000000000000000000000000000000000000000", &[], &[], false);
        assert!(matches!(miss, Resp::Error(ref m) if m.starts_with("NOSCRIPT")));
        feature_cases_passed += 1;
    }

    // 2.6 test_cjson_encode_decode_roundtrip + test_cjson_decode_array
    {
        let sc1 = find_lit(parsed, "test_cjson_encode_decode_roundtrip", "cjson.encode")?;
        let r1 = host.eval(sc1, &[], &[], false);
        assert_eq!(r1, Resp::Bulk(b"kivi".to_vec()));
        record("cjson_roundtrip", &r1);
        let sc2 = find_lit(parsed, "test_cjson_decode_array", "cjson.decode")?;
        let r2 = host.eval(sc2, &[], &[], false);
        assert_eq!(r2, Resp::Integer(2));
        record("cjson_array", &r2);
        feature_cases_passed += 2;
    }

    // 2.7 test_redis_sha1hex
    {
        let sc = find_lit(parsed, "test_redis_sha1hex", "sha1hex")?;
        let r = host.eval(sc, &[], &[], false);
        assert_eq!(
            r,
            Resp::Bulk(b"da39a3ee5e6b4b0d3255bfef95601890afd80709".to_vec())
        );
        record("sha1hex", &r);
        feature_cases_passed += 1;
    }

    // 2.8 test_eval_ro_blocks_write_commands & test_eval_ro_allows_read_commands
    {
        host.cmd(&[b"FLUSHALL"]);
        host.cmd(&[b"SET", b"ro_key", b"ro_val"]);
        let block_sc = find_lit(parsed, "test_eval_ro_blocks_write_commands", "SET")?;
        let err = host.eval(block_sc, &[], &[], true);
        assert!(matches!(err, Resp::Error(_)));
        let allow_sc = find_lit(parsed, "test_eval_ro_allows_read_commands", "GET")?;
        let ok = host.eval(allow_sc, &[], &[], true);
        assert_eq!(ok, Resp::Bulk(b"ro_val".to_vec()));
        record("eval_ro", &ok);
        feature_cases_passed += 2;
    }

    // 2.9 the_struct_library_packs_and_unpacks_as_redis_s
    {
        for needle in [
            "struct.pack('>I'",
            "struct.pack('<HH'",
            "struct.unpack('<HH'",
            "struct.size('>iHd')",
            "struct.size('lLT')",
            "struct.pack('s'",
        ] {
            let sc = find_lit(
                parsed,
                "the_struct_library_packs_and_unpacks_as_redis_s",
                needle,
            )?;
            let r = host.eval(sc, &[], &[], false);
            assert!(
                !matches!(r, Resp::Error(_)),
                "struct script failed: {sc} -> {r:?}"
            );
            record(needle, &r);
        }
        feature_cases_passed += 1;
    }

    total_fuel = total_fuel.saturating_add(host.fuel_spent);

    // ---------------------------------------------------------------------------------------------
    // Part 3: Real `parallel_scripts.rs` Lua scripts executed across 4 hash-tag shards via `Send`!
    //         Migrates live `luagee_mlua::Lua` instances + `RegistryKey` caches + `ShardHandle`
    //         `UserData` across OS threads in the threaded modes (single-threaded on WASI).
    // ---------------------------------------------------------------------------------------------
    let parallel_names = [
        "SETS_A_KEY",
        "SETS_A_KEY_DIRECT",
        "READS_A_KEY",
        "COUNTS",
        "CALLS_ARGV",
        "COUNTS_ALL",
        "TRANSFERS",
        "THREE_KEYS",
        "THREE_KEYS_DIRECT",
        "APPEND",
        "COMPARE_AND_DELETE",
        "CHECK_THEN_SET",
        "BOTH_UP",
        "HALF",
        "MAKES_AND_DROPS",
        "WEIGHT",
    ];
    let mut par_scripts: Vec<(String, String)> = Vec::new();
    for name in parallel_names {
        let src = parsed
            .parallel_consts
            .get(name)
            .ok_or_else(|| format!("missing parallel_scripts.rs const {name}"))?;
        par_scripts.push((name.to_owned(), src.clone()));
    }

    // Create 4 independent shard hosts on the main thread, preload all 16 scripts into `RegistryKey`
    // caches AND attach a `ShardHandle` `UserData` on each `Lua`, THEN migrate them across threads!
    let mut shards: Vec<(usize, KiviHost, ShardHandle)> = Vec::new();
    for shard_id in 0..4usize {
        let shard_db = Arc::new(Mutex::new(KvDb::default()));
        let mut h = KiviHost::new(shard_db, hash, gc_stress)
            .map_err(|e| format!("shard {shard_id} init: {e}"))?;
        let handle = ShardHandle {
            tag: format!("{{shard{shard_id}}}"),
            ops: Arc::new(Mutex::new(0)),
        };
        let ud = h
            .lua
            .create_userdata(handle.clone())
            .map_err(|e| format!("shard userdata: {e}"))?;
        h.lua
            .globals()
            .raw_set("SHARD", ud)
            .map_err(|e| format!("set SHARD: {e}"))?;
        for (_, script) in &par_scripts {
            h.script_load(script)
                .map_err(|e| format!("preload parallel script: {e:?}"))?;
        }
        shards.push((shard_id, h, handle));
    }

    let run_shard = |(shard_id, mut h, handle): (usize, KiviHost, ShardHandle)| -> Result<(usize, Vec<u8>, u64), String> {
        let tag = format!("{{shard{shard_id}}}");
        let k1 = format!("{tag}:a");
        let k2 = format!("{tag}:b");
        let k3 = format!("{tag}:c");
        let k_lock = format!("{tag}:lock");
        let k_list = format!("{tag}:list");
        let mut out = Vec::new();

        let mut step = |h: &mut KiviHost, label: &str, name: &str, keys: &[&str], argv: &[&str]| -> Result<(), String> {
            let src = parsed.parallel_consts.get(name).unwrap();
            let sha = sha1_hex(src.as_bytes());
            let reply = h.evalsha(&sha, keys, argv, false);
            if let Resp::Error(ref msg) = reply {
                return Err(format!(
                    "shard {shard_id} step {label} ({name}) returned error: {msg}"
                ));
            }
            out.extend_from_slice(format!("P:{shard_id}:{label}:").as_bytes());
            reply.encode_wire(false, &mut out);
            // Exercise ShardHandle UserData method inside Lua on the worker thread too!
            let ops_after: u64 = h
                .lua
                .load("return SHARD:record(1)")
                .eval()
                .map_err(|e| format!("SHARD:record failed: {e}"))?;
            out.extend_from_slice(format!(":{ops_after};").as_bytes());
            Ok(())
        };

        step(&mut h, "set1", "SETS_A_KEY", &[&k1], &["10"])?;
        step(&mut h, "set2", "SETS_A_KEY_DIRECT", &[&k2], &["20"])?;
        step(&mut h, "read1", "READS_A_KEY", &[&k1], &[&k1])?;
        step(&mut h, "counts", "COUNTS", &[&k3], &["25", "counted"])?;
        step(&mut h, "calls_argv", "CALLS_ARGV", &[&k1], &["GET", &k1])?;
        step(&mut h, "counts_all", "COUNTS_ALL", &[&k1, &k2], &["15", "50"])?;
        step(&mut h, "transfers", "TRANSFERS", &[&k1, &k2], &["tx1"])?;
        step(&mut h, "three_keys", "THREE_KEYS", &[&k1, &k2, &k3], &[])?;
        step(&mut h, "three_direct", "THREE_KEYS_DIRECT", &[&k1, &k2, &k3], &[])?;
        step(&mut h, "append1", "APPEND", &[&k_list], &["item1"])?;
        step(&mut h, "append2", "APPEND", &[&k_list], &["item2"])?;
        step(&mut h, "lock_set", "SETS_A_KEY", &[&k_lock], &["tokA"])?;
        step(&mut h, "cas_miss", "CHECK_THEN_SET", &[&k_lock], &["wrong", "tokB"])?;
        step(&mut h, "cas_hit", "CHECK_THEN_SET", &[&k_lock], &["tokA", "tokB"])?;
        step(&mut h, "cad_miss", "COMPARE_AND_DELETE", &[&k_lock], &["tokA"])?;
        step(&mut h, "cad_hit", "COMPARE_AND_DELETE", &[&k_lock], &["tokB"])?;
        step(&mut h, "both_up", "BOTH_UP", &[&k1, &k2], &[])?;
        step(&mut h, "half", "HALF", &[&k3], &["10", "done"])?;
        step(&mut h, "makes_drops", "MAKES_AND_DROPS", &[&k_lock], &["10"])?;
        step(&mut h, "weight", "WEIGHT", &[&k3], &[])?;

        assert_eq!(*handle.ops.lock().unwrap(), 20);
        // Also record final DB state for this shard deterministically.
        for key in [&k1, &k2, &k3, &k_lock] {
            let v = h.cmd(&[b"GET", key.as_bytes()]);
            out.extend_from_slice(format!("FINAL:{key}:").as_bytes());
            v.encode_wire(false, &mut out);
        }
        let log = h.cmd(&[b"LRANGE", k_list.as_bytes(), b"0", b"-1"]);
        out.extend_from_slice(b"LIST:");
        log.encode_wire(false, &mut out);

        Ok((shard_id, out, h.fuel_spent))
    };

    let mut shard_outputs: Vec<(usize, Vec<u8>, u64)> = match execution {
        ShardExecution::Send if !cfg!(target_arch = "wasm32") => std::thread::scope(|scope| {
            // Migrate the live hosts and their pinned handles with one active worker.
            scope
                .spawn(move || {
                    shards
                        .into_iter()
                        .map(run_shard)
                        .collect::<Result<Vec<_>, String>>()
                })
                .join()
                .expect("shard worker thread did not panic")
        })?,
        ShardExecution::Parallel if !cfg!(target_arch = "wasm32") => std::thread::scope(|scope| {
            let handles: Vec<_> = shards
                .into_iter()
                .map(|shard| scope.spawn(move || run_shard(shard)))
                .collect();
            handles
                .into_iter()
                .map(|jh| jh.join().expect("shard worker thread did not panic"))
                .collect::<Result<Vec<_>, String>>()
        })?,
        _ => shards
            .into_iter()
            .map(run_shard)
            .collect::<Result<Vec<_>, String>>()?,
    };

    // Sort by shard_id for deterministic transcript hashing independent of OS thread scheduling.
    shard_outputs.sort_by_key(|(id, _, _)| *id);
    for (_, bytes, fuel) in shard_outputs {
        hasher.update(&bytes);
        total_fuel = total_fuel.saturating_add(fuel);
    }

    Ok(SuiteSummary {
        transcript_sha256: hasher.finalize_hex(),
        script_replies_passed,
        skipped_lua54: parsed.skipped_lua54,
        skipped_os_clock: parsed.skipped_os_clock,
        feature_cases_passed,
        parallel_scripts_run: par_scripts.len() * 4,
        fuel_spent: total_fuel,
        elapsed_ms: began.elapsed().as_millis(),
    })
}

fn check_golden(s: &SuiteSummary, check_fuel: bool) -> Result<(), String> {
    if !GOLDEN_TRANSCRIPT_SHA256.is_empty() && s.transcript_sha256 != GOLDEN_TRANSCRIPT_SHA256 {
        return Err(format!(
            "golden transcript_sha256 mismatch: got {}, expected {GOLDEN_TRANSCRIPT_SHA256}",
            s.transcript_sha256
        ));
    }
    if check_fuel && GOLDEN_FUEL != 0 && s.fuel_spent != GOLDEN_FUEL {
        return Err(format!(
            "golden fuel mismatch: got {}, expected {GOLDEN_FUEL}",
            s.fuel_spent
        ));
    }
    Ok(())
}

fn print_summary(label: &str, s: &SuiteSummary) {
    println!(
        "{label}: transcript_sha256={} script_replies={} skipped_lua54={} skipped_os_clock={} feature_cases={} parallel_runs={} fuel={} elapsed_ms={}",
        s.transcript_sha256,
        s.script_replies_passed,
        s.skipped_lua54,
        s.skipped_os_clock,
        s.feature_cases_passed,
        s.parallel_scripts_run,
        s.fuel_spent,
        s.elapsed_ms,
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut verify_all = false;
    let mut benchmark = false;
    let mut positional = Vec::new();
    for a in args {
        if a == "--verify-all" {
            verify_all = true;
        } else if a == "--bench" {
            benchmark = true;
        } else if a.starts_with("--") {
            eprintln!("kividb_suite: unknown option {a}");
            return ExitCode::FAILURE;
        } else {
            positional.push(a);
        }
    }
    if positional.len() != 1 || (verify_all && benchmark) {
        eprintln!("usage: kividb_suite [--verify-all | --bench] <kividb-dir>");
        return ExitCode::FAILURE;
    }

    let parsed = match parse_kividb_dir(Path::new(&positional[0])) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("kividb_suite: parse failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if !verify_all {
        let execution = if benchmark {
            ShardExecution::Send
        } else {
            ShardExecution::Local
        };
        match run_suite(&parsed, HASH_A, GcStress::Off, execution) {
            Ok(s) => {
                let tag = if cfg!(target_os = "wasi") {
                    "wasm32-wasip1"
                } else {
                    "native"
                };
                print_summary(tag, &s);
                if let Err(e) = check_golden(&s, !benchmark) {
                    eprintln!("kividb_suite: {e}");
                    return ExitCode::FAILURE;
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("kividb_suite: FAILED: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let single = match run_suite(&parsed, HASH_A, GcStress::Off, ShardExecution::Local) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kividb_suite: single-thread seed A failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-single-seed-A", &single);
    if let Err(e) = check_golden(&single, true) {
        eprintln!("kividb_suite: {e}");
        return ExitCode::FAILURE;
    }

    let threaded = match run_suite(&parsed, HASH_A, GcStress::Off, ShardExecution::Parallel) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kividb_suite: multi-thread Send failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-mt-send-seed-A", &threaded);
    if single.transcript_sha256 != threaded.transcript_sha256
        || single.fuel_spent != threaded.fuel_spent
    {
        eprintln!("kividb_suite: SINGLE-THREAD vs MULTI-THREAD SEND DETERMINISM FAILED");
        return ExitCode::FAILURE;
    }

    let seed_b = match run_suite(&parsed, HASH_B, GcStress::Off, ShardExecution::Parallel) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kividb_suite: seed B failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-mt-send-seed-B", &seed_b);
    if single.transcript_sha256 != seed_b.transcript_sha256
        || single.fuel_spent != seed_b.fuel_spent
    {
        eprintln!("kividb_suite: HASH-KEY INDEPENDENCE FAILED");
        return ExitCode::FAILURE;
    }

    let gc_inc = match run_suite(
        &parsed,
        HASH_A,
        GcStress::Incremental,
        ShardExecution::Local,
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kividb_suite: GcStress::Incremental failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    print_summary("native-gc-stress-inc", &gc_inc);
    if single.transcript_sha256 != gc_inc.transcript_sha256 {
        eprintln!("kividb_suite: GC STRESS DETERMINISM FAILED");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

// =================================================================================================
// Zero-Dependency SHA-1 (for Redis `EVALSHA` / `redis.sha1hex`) & SHA-256 (for Golden Pins)
// =================================================================================================

fn sha1_hex(data: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc_u32),
                _ => (b ^ c ^ d, 0xca62_c1d6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(40);
    for word in [h0, h1, h2, h3, h4] {
        for byte in word.to_be_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&ki, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ki)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        let pad_zeros = if self.buf_len <= 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let zeros = [0u8; 64];
        let mut left = pad_zeros;
        while left > 0 {
            let step = left.min(64);
            self.update(&zeros[..step]);
            left -= step;
        }
        self.update(&bit_len.to_be_bytes());

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for word in self.state {
            for byte in word.to_be_bytes() {
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
        out
    }
}
