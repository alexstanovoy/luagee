//! Deterministic pure-Rust TCL subset parser and runner for Valkey's `tests/unit/scripting.tcl`.

use std::collections::{BTreeMap, VecDeque};

use luagee::Error;

use super::engine::ValkeyEngine;
use super::kv::glob_match_bytes;
use super::resp::{
    RespValue, bytes_to_tcl_string, format_tcl_list, tcl_string_to_bytes, to_raw_lines,
    to_tcl_value,
};

/// Outcome reported for each test execution encountered in `scripting.tcl`.
pub enum TestAction {
    Run,
    Skip(usize),
    Omit,
}

/// Callback interface connecting the TCL runner to `tests/suites.rs`'s `Skips` and `Tally`.
pub trait TestObserver {
    fn decide(&mut self, name: &str) -> TestAction;
    fn record_pass(&mut self, name: &str, mode: &str, result: &str);
    fn record_reply(&mut self, _reply: &RespValue) {}
    fn record_fail(&mut self, name: &str, mode: &str, error: &str);
    fn record_skip_pass(&mut self, name: &str, line: usize, mode: &str);
}

#[derive(Debug)]
enum EvalFlow {
    Ok(String),
    Break,
    Continue,
    Return(String),
    Err(String),
}

struct ServerSlot {
    engine: ValkeyEngine,
    deferred: BTreeMap<String, VecDeque<Result<String, String>>>,
    next_defer_id: usize,
}

impl ServerSlot {
    fn new(insecure_api: bool) -> Result<Self, Error> {
        Ok(Self {
            engine: ValkeyEngine::new(insecure_api)?,
            deferred: BTreeMap::new(),
            next_defer_id: 0,
        })
    }
}

/// Runs Valkey's `scripting.tcl` verbatim against fresh in-memory `ValkeyEngine` instances.
pub fn run_scripting_tcl(source: &str, observer: &mut dyn TestObserver) -> Result<u64, String> {
    let mut runner = TclRunner {
        vars: BTreeMap::new(),
        servers: Vec::new(),
        observer,
        call_fuel: 0,
        record_replies: false,
    };
    runner.vars.insert("log_req_res".to_owned(), "0".to_owned());
    runner.vars.insert("denytags".to_owned(), String::new());
    runner.vars.insert("force_resp3".to_owned(), "0".to_owned());
    match runner.eval_script(source) {
        EvalFlow::Ok(_) | EvalFlow::Return(_) => Ok(runner.call_fuel),
        EvalFlow::Err(e) => Err(e),
        EvalFlow::Break => Err("unexpected break at top level".to_owned()),
        EvalFlow::Continue => Err("unexpected continue at top level".to_owned()),
    }
}

struct TclRunner<'a> {
    vars: BTreeMap<String, String>,
    servers: Vec<ServerSlot>,
    observer: &'a mut dyn TestObserver,
    call_fuel: u64,
    record_replies: bool,
}

impl TclRunner<'_> {
    fn mode_label(&self) -> String {
        let is_eval = self.vars.get("is_eval").map(String::as_str).unwrap_or("1");
        let api = self
            .vars
            .get("script_compatibility_api")
            .map(String::as_str)
            .unwrap_or("redis");
        let kind = if is_eval == "0" { "fcall" } else { "eval" };
        format!("{kind}/{api}")
    }

    fn get_var(&self, name: &str) -> String {
        let key = name.strip_prefix("::").unwrap_or(name);
        self.vars.get(key).cloned().unwrap_or_default()
    }

    fn set_var(&mut self, name: &str, val: String) -> String {
        let key = name.strip_prefix("::").unwrap_or(name).to_owned();
        self.vars.insert(key, val.clone());
        val
    }

    fn server_mut(&mut self, offset: isize) -> Result<&mut ServerSlot, String> {
        let len = self.servers.len() as isize;
        let idx = len - 1 + offset;
        if idx < 0 || idx >= len {
            return Err(format!("no server at offset {offset} (stack len {len})"));
        }
        Ok(&mut self.servers[idx as usize])
    }

    fn eval_script(&mut self, script: &str) -> EvalFlow {
        let commands = match parse_script(script) {
            Ok(cmds) => cmds,
            Err(e) => return EvalFlow::Err(e),
        };
        let mut last = String::new();
        for cmd in commands {
            let words = match self.expand_command(&cmd) {
                Ok(w) => w,
                Err(e) => return EvalFlow::Err(e),
            };
            if words.is_empty() {
                continue;
            }
            match self.exec_command(&words) {
                EvalFlow::Ok(val) => last = val,
                flow => return flow,
            }
        }
        EvalFlow::Ok(last)
    }

    fn expand_command(&mut self, cmd: &[Word]) -> Result<Vec<String>, String> {
        let mut out = Vec::with_capacity(cmd.len());
        for word in cmd {
            if word.expand {
                let val = self.eval_word_parts(&word.parts)?;
                let elems = parse_tcl_list(&val)?;
                out.extend(elems);
            } else {
                out.push(self.eval_word_parts(&word.parts)?);
            }
        }
        Ok(out)
    }

    fn eval_word_parts(&mut self, parts: &[Part]) -> Result<String, String> {
        let mut out = String::new();
        for part in parts {
            match part {
                Part::Lit(s) => out.push_str(s),
                Part::Var(name) => out.push_str(&self.get_var(name)),
                Part::Cmd(sub) => match self.eval_script(sub) {
                    EvalFlow::Ok(v) | EvalFlow::Return(v) => out.push_str(&v),
                    EvalFlow::Err(e) => return Err(e),
                    EvalFlow::Break | EvalFlow::Continue => {
                        return Err("unexpected loop control in command substitution".to_owned());
                    }
                },
            }
        }
        Ok(out)
    }

    fn exec_command(&mut self, words: &[String]) -> EvalFlow {
        let cmd = words[0].as_str();
        let args = &words[1..];
        match cmd {
            "proc" => EvalFlow::Ok(String::new()),
            "set" => match args.len() {
                1 => EvalFlow::Ok(self.get_var(&args[0])),
                2 => EvalFlow::Ok(self.set_var(&args[0], args[1].clone())),
                _ => EvalFlow::Err("wrong # args to set".to_owned()),
            },
            "append" => {
                if args.is_empty() {
                    return EvalFlow::Err("wrong # args to append".to_owned());
                }
                let mut cur = self.get_var(&args[0]);
                for a in &args[1..] {
                    cur.push_str(a);
                }
                EvalFlow::Ok(self.set_var(&args[0], cur))
            }
            "incr" => {
                if args.is_empty() {
                    return EvalFlow::Err("wrong # args to incr".to_owned());
                }
                let delta = args.get(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(1);
                let cur = self.get_var(&args[0]).parse::<i64>().unwrap_or(0);
                EvalFlow::Ok(self.set_var(&args[0], (cur + delta).to_string()))
            }
            "list" => EvalFlow::Ok(format_tcl_list(args)),
            "lappend" => {
                if args.is_empty() {
                    return EvalFlow::Err("wrong # args to lappend".to_owned());
                }
                let mut elems = match parse_tcl_list(&self.get_var(&args[0])) {
                    Ok(v) => v,
                    Err(e) => return EvalFlow::Err(e),
                };
                elems.extend(args[1..].iter().cloned());
                EvalFlow::Ok(self.set_var(&args[0], format_tcl_list(&elems)))
            }
            "lindex" => {
                if args.is_empty() {
                    return EvalFlow::Err("wrong # args to lindex".to_owned());
                }
                let mut cur = args[0].clone();
                for idx_s in &args[1..] {
                    let elems = match parse_tcl_list(&cur) {
                        Ok(v) => v,
                        Err(e) => return EvalFlow::Err(e),
                    };
                    let idx = parse_list_index(idx_s, elems.len());
                    cur = idx.and_then(|i| elems.get(i)).cloned().unwrap_or_default();
                }
                EvalFlow::Ok(cur)
            }
            "lrange" => {
                if args.len() != 3 {
                    return EvalFlow::Err("wrong # args to lrange".to_owned());
                }
                let elems = match parse_tcl_list(&args[0]) {
                    Ok(v) => v,
                    Err(e) => return EvalFlow::Err(e),
                };
                let len = elems.len();
                let start = parse_list_index_clamped(&args[1], len, false);
                let end = parse_list_index_clamped(&args[2], len, true);
                if start > end || start >= len {
                    EvalFlow::Ok(String::new())
                } else {
                    EvalFlow::Ok(format_tcl_list(&elems[start..=end.min(len - 1)]))
                }
            }
            "llength" => {
                if args.len() != 1 {
                    return EvalFlow::Err("wrong # args to llength".to_owned());
                }
                match parse_tcl_list(&args[0]) {
                    Ok(v) => EvalFlow::Ok(v.len().to_string()),
                    Err(e) => EvalFlow::Err(e),
                }
            }
            "lsearch" => {
                if args.len() < 2 {
                    return EvalFlow::Err("wrong # args to lsearch".to_owned());
                }
                let elems = match parse_tcl_list(&args[args.len() - 2]) {
                    Ok(v) => v,
                    Err(e) => return EvalFlow::Err(e),
                };
                let pat = &args[args.len() - 1];
                let found = elems
                    .iter()
                    .position(|e| glob_match_bytes(pat.as_bytes(), e.as_bytes()))
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                EvalFlow::Ok(found.to_string())
            }
            "lsort" => {
                let mut unique = false;
                let mut target = "";
                for a in args {
                    if a == "-unique" {
                        unique = true;
                    } else {
                        target = a.as_str();
                    }
                }
                let mut elems = match parse_tcl_list(target) {
                    Ok(v) => v,
                    Err(e) => return EvalFlow::Err(e),
                };
                elems.sort();
                if unique {
                    elems.dedup();
                }
                EvalFlow::Ok(format_tcl_list(&elems))
            }
            "dict" => {
                if args.first().map(String::as_str) == Some("create") {
                    EvalFlow::Ok(format_tcl_list(&args[1..]))
                } else {
                    EvalFlow::Err(format!("unsupported dict subcommand: {args:?}"))
                }
            }
            "string" => self.cmd_string(args),
            "format" => self.cmd_format(args),
            "expr" => {
                let joined = args.join(" ");
                match self.eval_expr(&joined) {
                    Ok(v) => EvalFlow::Ok(v),
                    Err(e) => EvalFlow::Err(e),
                }
            }
            "if" => self.cmd_if(args),
            "for" => self.cmd_for(args),
            "foreach" => self.cmd_foreach(args),
            "while" => self.cmd_while(args),
            "break" => EvalFlow::Break,
            "continue" => EvalFlow::Continue,
            "return" => EvalFlow::Return(args.last().cloned().unwrap_or_default()),
            "catch" => self.cmd_catch(args),
            "after" => {
                if let Some(ms) = args.first().and_then(|s| s.parse::<i64>().ok()) {
                    if let Ok(srv) = self.server_mut(0) {
                        let mut kv = srv.engine.kv.lock().unwrap();
                        kv.now_ms = kv.now_ms.saturating_add(ms);
                    }
                }
                EvalFlow::Ok(String::new())
            }
            "randomRange" => {
                let lo = args
                    .first()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                let hi = args
                    .get(1)
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(lo);
                EvalFlow::Ok((lo + (hi - lo) / 2).to_string())
            }
            "wait_for_condition" => self.cmd_wait_for_condition(args),
            "fail" => EvalFlow::Err(args.first().cloned().unwrap_or_else(|| "fail".to_owned())),
            "start_server" => self.cmd_start_server(args),
            "test" => self.cmd_test(args),
            "r" => self.cmd_redis_client(args),
            "run_script" => self.cmd_run_script(args, false, None),
            "run_script_ro" => self.cmd_run_script(args, true, None),
            "run_script_on_connection" => {
                if args.is_empty() {
                    return EvalFlow::Err("missing connection arg".to_owned());
                }
                let conn = args[0].clone();
                self.cmd_run_script(&args[1..], false, Some(&conn))
            }
            "valkey_deferring_client" => {
                let Ok(srv) = self.server_mut(0) else {
                    return EvalFlow::Err("no server".to_owned());
                };
                let id = format!("__defer_{}", srv.next_defer_id);
                srv.next_defer_id += 1;
                srv.deferred.insert(id.clone(), VecDeque::new());
                EvalFlow::Ok(id)
            }
            "s" => self.cmd_stat(args),
            "errorrstat" => self.cmd_errorstat(args),
            "cmdrstat" => self.cmd_cmdstat(args),
            "count_log_lines" => {
                let Ok(srv) = self.server_mut(0) else {
                    return EvalFlow::Err("no server".to_owned());
                };
                let n = srv.engine.kv.lock().unwrap().logs.len();
                EvalFlow::Ok(n.to_string())
            }
            "verify_log_message" => self.cmd_verify_log(args),
            "assert" => self.cmd_assert(args),
            "assert_equal" => self.cmd_assert_equal(args),
            "assert_match" => self.cmd_assert_match(args),
            "assert_error" => self.cmd_assert_error(args),
            "assert_morethan" => self.cmd_assert_cmp(args, |a, b| a > b, ">"),
            "assert_lessthan" => self.cmd_assert_cmp(args, |a, b| a < b, "<"),
            "assert_morethan_equal" => self.cmd_assert_cmp(args, |a, b| a >= b, ">="),
            other if other.starts_with("__defer_") => self.cmd_deferred_client(other, args),
            other => EvalFlow::Err(format!("unsupported TCL command '{other}'")),
        }
    }

    fn cmd_string(&self, args: &[String]) -> EvalFlow {
        if args.is_empty() {
            return EvalFlow::Err("wrong # args to string".to_owned());
        }
        match args[0].as_str() {
            "match" if args.len() == 3 => {
                let matched = glob_match_bytes(
                    &tcl_string_to_bytes(&args[1]),
                    &tcl_string_to_bytes(&args[2]),
                );
                EvalFlow::Ok(if matched { "1" } else { "0" }.to_owned())
            }
            "repeat" if args.len() == 3 => {
                let n = args[2].parse::<usize>().unwrap_or(0);
                EvalFlow::Ok(args[1].repeat(n))
            }
            sub => EvalFlow::Err(format!("unsupported string subcommand '{sub}'")),
        }
    }

    fn cmd_format(&self, args: &[String]) -> EvalFlow {
        if args.is_empty() {
            return EvalFlow::Err("wrong # args to format".to_owned());
        }
        let fmt = args[0].as_bytes();
        let mut out = String::new();
        let mut i = 0;
        let mut arg_i = 1;
        while i < fmt.len() {
            if fmt[i] == b'%' && i + 1 < fmt.len() {
                i += 1;
                match fmt[i] {
                    b'%' => out.push('%'),
                    b's' | b'd' => {
                        if let Some(val) = args.get(arg_i) {
                            out.push_str(val);
                            arg_i += 1;
                        }
                    }
                    other => {
                        out.push('%');
                        out.push(other as char);
                    }
                }
                i += 1;
            } else {
                out.push(fmt[i] as char);
                i += 1;
            }
        }
        EvalFlow::Ok(out)
    }

    fn cmd_if(&mut self, args: &[String]) -> EvalFlow {
        let mut i = 0;
        while i < args.len() {
            if i == 0 || args[i] == "elseif" {
                if args[i] == "elseif" {
                    i += 1;
                }
                let Some(cond) = args.get(i) else {
                    return EvalFlow::Err("missing if condition".to_owned());
                };
                i += 1;
                if args.get(i).map(String::as_str) == Some("then") {
                    i += 1;
                }
                let Some(body) = args.get(i) else {
                    return EvalFlow::Err("missing if body".to_owned());
                };
                i += 1;
                match self.eval_expr_bool(cond) {
                    Ok(true) => return self.eval_script(body),
                    Ok(false) => continue,
                    Err(e) => return EvalFlow::Err(e),
                }
            } else if args[i] == "else" {
                let Some(body) = args.get(i + 1) else {
                    return EvalFlow::Err("missing else body".to_owned());
                };
                return self.eval_script(body);
            } else {
                return self.eval_script(&args[i]);
            }
        }
        EvalFlow::Ok(String::new())
    }

    fn cmd_for(&mut self, args: &[String]) -> EvalFlow {
        if args.len() != 4 {
            return EvalFlow::Err("wrong # args to for".to_owned());
        }
        match self.eval_script(&args[0]) {
            EvalFlow::Ok(_) => {}
            flow => return flow,
        }
        loop {
            match self.eval_expr_bool(&args[1]) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => return EvalFlow::Err(e),
            }
            match self.eval_script(&args[3]) {
                EvalFlow::Ok(_) | EvalFlow::Continue => {}
                EvalFlow::Break => break,
                flow => return flow,
            }
            match self.eval_script(&args[2]) {
                EvalFlow::Ok(_) => {}
                flow => return flow,
            }
        }
        EvalFlow::Ok(String::new())
    }

    fn cmd_foreach(&mut self, args: &[String]) -> EvalFlow {
        if args.len() != 3 {
            return EvalFlow::Err("wrong # args to foreach".to_owned());
        }
        let items = match parse_tcl_list(&args[1]) {
            Ok(v) => v,
            Err(e) => return EvalFlow::Err(e),
        };
        for item in items {
            self.set_var(&args[0], item);
            match self.eval_script(&args[2]) {
                EvalFlow::Ok(_) | EvalFlow::Continue => {}
                EvalFlow::Break => break,
                flow => return flow,
            }
        }
        EvalFlow::Ok(String::new())
    }

    fn cmd_while(&mut self, args: &[String]) -> EvalFlow {
        if args.len() != 2 {
            return EvalFlow::Err("wrong # args to while".to_owned());
        }
        let mut guard = 0usize;
        loop {
            guard += 1;
            if guard > 100_000 {
                return EvalFlow::Err("TCL while loop guard exceeded".to_owned());
            }
            match self.eval_expr_bool(&args[0]) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => return EvalFlow::Err(e),
            }
            match self.eval_script(&args[1]) {
                EvalFlow::Ok(_) | EvalFlow::Continue => {}
                EvalFlow::Break => break,
                flow => return flow,
            }
        }
        EvalFlow::Ok(String::new())
    }

    fn cmd_catch(&mut self, args: &[String]) -> EvalFlow {
        if args.is_empty() || args.len() > 2 {
            return EvalFlow::Err("wrong # args to catch".to_owned());
        }
        match self.eval_script(&args[0]) {
            EvalFlow::Ok(v) | EvalFlow::Return(v) => {
                if let Some(var) = args.get(1) {
                    self.set_var(var, v);
                }
                EvalFlow::Ok("0".to_owned())
            }
            EvalFlow::Err(e) => {
                if let Some(var) = args.get(1) {
                    self.set_var(var, e);
                }
                EvalFlow::Ok("1".to_owned())
            }
            flow => flow,
        }
    }

    fn cmd_wait_for_condition(&mut self, args: &[String]) -> EvalFlow {
        if args.len() < 3 {
            return EvalFlow::Err("wrong # args to wait_for_condition".to_owned());
        }
        let max_tries = args[0].parse::<usize>().unwrap_or(10).min(100);
        let cond = &args[2];
        for _ in 0..max_tries {
            match self.eval_expr_bool(cond) {
                Ok(true) => return EvalFlow::Ok(String::new()),
                Ok(false) => continue,
                Err(e) => return EvalFlow::Err(e),
            }
        }
        if args.get(3).map(String::as_str) == Some("else") {
            if let Some(body) = args.get(4) {
                return self.eval_script(body);
            }
        }
        EvalFlow::Err("wait_for_condition timed out".to_owned())
    }

    fn cmd_start_server(&mut self, args: &[String]) -> EvalFlow {
        if args.len() < 2 {
            return EvalFlow::Err("wrong # args to start_server".to_owned());
        }
        let opts = match parse_tcl_list(&args[0]) {
            Ok(v) => v,
            Err(e) => return EvalFlow::Err(e),
        };
        let mut insecure_api = false;
        let mut i = 0;
        while i + 1 < opts.len() {
            match opts[i].as_str() {
                "overrides" => {
                    if let Ok(ov) = parse_tcl_list(&opts[i + 1]) {
                        let mut j = 0;
                        while j + 1 < ov.len() {
                            if ov[j].eq_ignore_ascii_case("lua-enable-insecure-api") {
                                insecure_api = matches!(ov[j + 1].as_str(), "yes" | "1" | "true");
                            }
                            j += 2;
                        }
                    }
                }
                "args" => {
                    if let Ok(cli) = parse_tcl_list(&opts[i + 1]) {
                        let mut j = 0;
                        while j + 1 < cli.len() {
                            if cli[j].eq_ignore_ascii_case("--lua-enable-insecure-api") {
                                insecure_api = matches!(cli[j + 1].as_str(), "yes" | "1" | "true");
                            }
                            j += 2;
                        }
                    }
                }
                _ => {}
            }
            i += 2;
        }
        let slot = match ServerSlot::new(insecure_api) {
            Ok(s) => s,
            Err(e) => return EvalFlow::Err(format!("failed to start mock server: {e}")),
        };
        self.servers.push(slot);
        let flow = self.eval_script(&args[1]);
        self.servers.pop();
        flow
    }

    fn cmd_test(&mut self, args: &[String]) -> EvalFlow {
        if args.len() < 2 {
            return EvalFlow::Err("wrong # args to test".to_owned());
        }
        let name = &args[0];
        let body = &args[1];
        let expected = args.get(2);
        let action = self.observer.decide(name);
        if matches!(action, TestAction::Omit) {
            return EvalFlow::Ok(String::new());
        }
        let mode = self.mode_label();
        let previous =
            std::mem::replace(&mut self.record_replies, matches!(action, TestAction::Run));
        let flow = self.eval_script(body);
        self.record_replies = previous;
        let outcome = match flow {
            EvalFlow::Ok(actual) | EvalFlow::Return(actual) => {
                if let Some(exp) = expected {
                    let matched = actual == *exp
                        || glob_match_bytes(
                            &tcl_string_to_bytes(exp),
                            &tcl_string_to_bytes(&actual),
                        );
                    if matched {
                        Ok(actual)
                    } else {
                        Err(format!("expected {exp:?}, got {actual:?}"))
                    }
                } else {
                    Ok(actual)
                }
            }
            EvalFlow::Err(e) => Err(e),
            EvalFlow::Break | EvalFlow::Continue => {
                Err("unexpected loop control inside test".to_owned())
            }
        };

        if outcome.is_err() {
            if let Ok(srv) = self.server_mut(0) {
                let mut kv = srv.engine.kv.lock().unwrap();
                kv.readraw = false;
                kv.raw_queue.clear();
            }
        }

        match (action, outcome) {
            (TestAction::Run, Ok(result)) => self.observer.record_pass(name, &mode, &result),
            (TestAction::Run, Err(err)) => self.observer.record_fail(name, &mode, &err),
            (TestAction::Skip(line), Ok(_)) => self.observer.record_skip_pass(name, line, &mode),
            (TestAction::Skip(_), Err(_)) => {}
            (TestAction::Omit, _) => unreachable!(),
        }
        EvalFlow::Ok(String::new())
    }

    fn cmd_redis_client(&mut self, args: &[String]) -> EvalFlow {
        if args.is_empty() {
            return EvalFlow::Err("empty r command".to_owned());
        }
        let (offset, rest) = if let Ok(n) = args[0].parse::<isize>() {
            (n, &args[1..])
        } else {
            (0, args)
        };
        if rest.is_empty() {
            return EvalFlow::Err("empty r command".to_owned());
        }
        let sub = rest[0].to_ascii_lowercase();
        if sub == "readraw" {
            let enable = rest.get(1).is_some_and(|v| v != "0");
            if let Ok(srv) = self.server_mut(offset) {
                let mut kv = srv.engine.kv.lock().unwrap();
                kv.readraw = enable;
                if !enable {
                    kv.raw_queue.clear();
                }
            }
            return EvalFlow::Ok(String::new());
        }
        if sub == "readingraw" {
            let Ok(srv) = self.server_mut(offset) else {
                return EvalFlow::Err("no server".to_owned());
            };
            let on = srv.engine.kv.lock().unwrap().readraw;
            return EvalFlow::Ok(if on { "1" } else { "0" }.to_owned());
        }
        if sub == "read" {
            let Ok(srv) = self.server_mut(offset) else {
                return EvalFlow::Err("no server".to_owned());
            };
            let line = srv
                .engine
                .kv
                .lock()
                .unwrap()
                .raw_queue
                .pop_front()
                .unwrap_or_default();
            return EvalFlow::Ok(bytes_to_tcl_string(&line));
        }
        let raw_args: Vec<Vec<u8>> = rest.iter().map(|s| tcl_string_to_bytes(s)).collect();
        match self.run_server_cmd(offset, &raw_args) {
            Ok(v) => EvalFlow::Ok(v),
            Err(e) => EvalFlow::Err(e),
        }
    }

    fn run_server_cmd(&mut self, offset: isize, raw_args: &[Vec<u8>]) -> Result<String, String> {
        let srv = self.server_mut(offset)?;
        let before = srv.engine.call_fuel;
        let reply = srv.engine.execute(raw_args);
        let spent = srv.engine.call_fuel - before;
        self.call_fuel += spent;
        let reply = reply.map_err(|e| format!("ERR {e}"))?;
        if self.record_replies {
            self.observer.record_reply(&reply);
        }
        let srv = self.server_mut(offset)?;
        let (readraw, client_resp) = {
            let kv = srv.engine.kv.lock().unwrap();
            (kv.readraw, kv.client_resp)
        };
        if readraw {
            let lines = to_raw_lines(&reply, client_resp);
            let mut iter = lines.into_iter();
            let first = iter.next().unwrap_or_default();
            let mut kv = srv.engine.kv.lock().unwrap();
            kv.raw_queue.extend(iter);
            Ok(bytes_to_tcl_string(&first))
        } else {
            to_tcl_value(&reply)
        }
    }

    fn cmd_deferred_client(&mut self, id: &str, args: &[String]) -> EvalFlow {
        if args.is_empty() {
            return EvalFlow::Err("empty deferred client command".to_owned());
        }
        match args[0].as_str() {
            "read" => {
                let Ok(srv) = self.server_mut(0) else {
                    return EvalFlow::Err("no server".to_owned());
                };
                let Some(q) = srv.deferred.get_mut(id) else {
                    return EvalFlow::Err("unknown deferred client".to_owned());
                };
                match q.pop_front() {
                    Some(Ok(v)) => EvalFlow::Ok(v),
                    Some(Err(e)) => EvalFlow::Err(e),
                    None => EvalFlow::Ok(String::new()),
                }
            }
            "close" => {
                if let Ok(srv) = self.server_mut(0) {
                    srv.deferred.remove(id);
                }
                EvalFlow::Ok(String::new())
            }
            _ => {
                let raw_args: Vec<Vec<u8>> = args.iter().map(|s| tcl_string_to_bytes(s)).collect();
                let res = self.run_server_cmd(0, &raw_args);
                if let Ok(srv) = self.server_mut(0) {
                    if let Some(q) = srv.deferred.get_mut(id) {
                        q.push_back(res);
                    }
                }
                EvalFlow::Ok(String::new())
            }
        }
    }

    fn cmd_run_script(&mut self, args: &[String], read_only: bool, conn: Option<&str>) -> EvalFlow {
        if args.is_empty() {
            return EvalFlow::Err("wrong # args to run_script".to_owned());
        }
        let api = self
            .vars
            .get("script_compatibility_api")
            .map(String::as_str)
            .unwrap_or("redis");
        let is_eval = self.vars.get("is_eval").map(String::as_str).unwrap_or("1") != "0";
        let script = if api == "server" {
            args[0].replace("redis.", "server.")
        } else {
            args[0].clone()
        };
        if is_eval {
            let mut cmd = Vec::with_capacity(args.len() + 1);
            cmd.push(if read_only { "eval_ro" } else { "eval" }.to_owned());
            cmd.push(script);
            cmd.extend(args[1..].iter().cloned());
            if let Some(id) = conn {
                self.cmd_deferred_client(id, &cmd)
            } else {
                self.cmd_redis_client(&cmd)
            }
        } else {
            let lib_src = if read_only {
                format!(
                    "#!lua name=test\n{api}.register_function{{function_name='test', callback=function(KEYS, ARGV)\n {script} \nend, flags={{'no-writes'}}}}"
                )
            } else {
                format!(
                    "#!lua name=test\n{api}.register_function('test', function(KEYS, ARGV)\n {script} \nend)"
                )
            };
            let load_cmd = vec![
                "function".to_owned(),
                "load".to_owned(),
                "replace".to_owned(),
                lib_src,
            ];
            let load_res = if let Some(id) = conn {
                self.cmd_deferred_client(id, &load_cmd)
            } else {
                self.cmd_redis_client(&load_cmd)
            };
            if let EvalFlow::Err(e) = load_res {
                return EvalFlow::Err(e);
            }
            if let Some(id) = conn {
                let _ = self.cmd_deferred_client(id, &["read".to_owned()]);
            } else if self
                .server_mut(0)
                .is_ok_and(|s| s.engine.kv.lock().unwrap().readraw)
            {
                let _ = self.cmd_redis_client(&["read".to_owned()]);
            }
            let mut fcall = Vec::with_capacity(args.len() + 2);
            fcall.push(if read_only { "fcall_ro" } else { "fcall" }.to_owned());
            fcall.push("test".to_owned());
            fcall.extend(args[1..].iter().cloned());
            if let Some(id) = conn {
                self.cmd_deferred_client(id, &fcall)
            } else {
                self.cmd_redis_client(&fcall)
            }
        }
    }

    fn cmd_stat(&mut self, args: &[String]) -> EvalFlow {
        if args.is_empty() {
            return EvalFlow::Err("wrong # args to s".to_owned());
        }
        let field = args.last().map(String::as_str).unwrap_or_default();
        let Ok(srv) = self.server_mut(0) else {
            return EvalFlow::Err("no server".to_owned());
        };
        let val = match field {
            "used_memory_lua" => {
                let _ = srv.engine.lua.collect();
                srv.engine.lua.memory().to_string()
            }
            "number_of_cached_scripts" => srv
                .engine
                .kv
                .lock()
                .unwrap()
                .cached_script_count()
                .to_string(),
            "evicted_scripts" => srv.engine.kv.lock().unwrap().evicted_scripts.to_string(),
            "total_error_replies" => srv
                .engine
                .kv
                .lock()
                .unwrap()
                .total_error_replies
                .to_string(),
            "arch_bits" => "64".to_owned(),
            "mem_allocator" => "rust-std".to_owned(),
            _ => {
                let info = srv
                    .engine
                    .kv
                    .lock()
                    .unwrap()
                    .execute_command(&[b"info".to_vec()]);
                if let RespValue::BulkString(bytes) = info {
                    let text = String::from_utf8_lossy(&bytes);
                    let prefix = format!("{field}:");
                    text.lines()
                        .find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            }
        };
        EvalFlow::Ok(val)
    }

    fn cmd_errorstat(&mut self, args: &[String]) -> EvalFlow {
        let Some(code) = args.first() else {
            return EvalFlow::Err("wrong # args to errorrstat".to_owned());
        };
        let Ok(srv) = self.server_mut(0) else {
            return EvalFlow::Err("no server".to_owned());
        };
        let count = srv.engine.kv.lock().unwrap().errorstats.get(code).copied();
        match count {
            Some(n) if n > 0 => EvalFlow::Ok(format!("count={n}")),
            _ => EvalFlow::Ok(String::new()),
        }
    }

    fn cmd_cmdstat(&mut self, args: &[String]) -> EvalFlow {
        let Some(cmd) = args.first() else {
            return EvalFlow::Err("wrong # args to cmdrstat".to_owned());
        };
        let Ok(srv) = self.server_mut(0) else {
            return EvalFlow::Err("no server".to_owned());
        };
        let key = cmd.to_ascii_lowercase();
        let stat = srv
            .engine
            .kv
            .lock()
            .unwrap()
            .cmdstats
            .get(&key)
            .cloned()
            .unwrap_or_default();
        EvalFlow::Ok(format!(
            "calls={},usec=0,usec_per_call=0.00,rejected_calls={},failed_calls={}",
            stat.calls, stat.rejected_calls, stat.failed_calls
        ))
    }

    fn cmd_verify_log(&mut self, args: &[String]) -> EvalFlow {
        if args.len() < 3 {
            return EvalFlow::Err("wrong # args to verify_log_message".to_owned());
        }
        let pat = &args[1];
        let start = args[2].parse::<usize>().unwrap_or(0);
        let Ok(srv) = self.server_mut(0) else {
            return EvalFlow::Err("no server".to_owned());
        };
        let kv = srv.engine.kv.lock().unwrap();
        let found = kv.logs.get(start..).is_some_and(|slice| {
            slice
                .iter()
                .any(|line| glob_match_bytes(pat.as_bytes(), line.as_bytes()))
        });
        if found {
            EvalFlow::Ok(String::new())
        } else {
            EvalFlow::Err(format!(
                "log pattern {pat:?} not found in {:?}",
                kv.logs.get(start..)
            ))
        }
    }

    fn cmd_assert(&mut self, args: &[String]) -> EvalFlow {
        let Some(expr) = args.first() else {
            return EvalFlow::Err("wrong # args to assert".to_owned());
        };
        match self.eval_expr(expr) {
            Ok(val) if tcl_truthy(&val) => EvalFlow::Ok(String::new()),
            Ok(val) => EvalFlow::Err(format!("assertion failed: {expr} (evaluated to {val:?})")),
            Err(e) => EvalFlow::Err(e),
        }
    }

    fn cmd_assert_equal(&self, args: &[String]) -> EvalFlow {
        if args.len() < 2 {
            return EvalFlow::Err("wrong # args to assert_equal".to_owned());
        }
        if args[0] == args[1] {
            EvalFlow::Ok(String::new())
        } else {
            EvalFlow::Err(format!(
                "assert_equal failed: {:?} != {:?}",
                args[0], args[1]
            ))
        }
    }

    fn cmd_assert_match(&self, args: &[String]) -> EvalFlow {
        if args.len() < 2 {
            return EvalFlow::Err("wrong # args to assert_match".to_owned());
        }
        if glob_match_bytes(
            &tcl_string_to_bytes(&args[0]),
            &tcl_string_to_bytes(&args[1]),
        ) {
            EvalFlow::Ok(String::new())
        } else {
            EvalFlow::Err(format!(
                "assert_match failed: {:?} does not match {:?}",
                args[1], args[0]
            ))
        }
    }

    fn cmd_assert_error(&mut self, args: &[String]) -> EvalFlow {
        if args.len() < 2 {
            return EvalFlow::Err("wrong # args to assert_error".to_owned());
        }
        let pat = &args[0];
        match self.eval_script(&args[1]) {
            EvalFlow::Err(e) => {
                if glob_match_bytes(&tcl_string_to_bytes(pat), &tcl_string_to_bytes(&e)) {
                    EvalFlow::Ok(String::new())
                } else {
                    EvalFlow::Err(format!("assert_error failed: {e:?} does not match {pat:?}"))
                }
            }
            EvalFlow::Ok(v) | EvalFlow::Return(v) => {
                EvalFlow::Err(format!("assert_error expected {pat:?}, got ok value {v:?}"))
            }
            flow => flow,
        }
    }

    fn cmd_assert_cmp(&self, args: &[String], cmp: fn(f64, f64) -> bool, op: &str) -> EvalFlow {
        if args.len() < 2 {
            return EvalFlow::Err("wrong # args to assert_cmp".to_owned());
        }
        // Valkey's TCL helpers pass single-element lists like `{1000}` to `assert_morethan` (see L2452).
        let a_s = parse_tcl_list(&args[0])
            .ok()
            .and_then(|v| v.into_iter().next())
            .unwrap_or_else(|| args[0].clone());
        let b_s = parse_tcl_list(&args[1])
            .ok()
            .and_then(|v| v.into_iter().next())
            .unwrap_or_else(|| args[1].clone());
        let (Ok(a), Ok(b)) = (a_s.trim().parse::<f64>(), b_s.trim().parse::<f64>()) else {
            return EvalFlow::Err(format!(
                "assert {op}: non-numeric operands {a_s:?} and {b_s:?}"
            ));
        };
        if cmp(a, b) {
            EvalFlow::Ok(String::new())
        } else {
            EvalFlow::Err(format!("assertion failed: {a_s} {op} {b_s}"))
        }
    }

    fn eval_expr_bool(&mut self, expr: &str) -> Result<bool, String> {
        let val = self.eval_expr(expr)?;
        Ok(tcl_truthy(&val))
    }

    fn eval_expr(&mut self, expr: &str) -> Result<String, String> {
        let tokens = tokenize_expr(expr, self)?;
        let mut parser = ExprParser {
            tokens: &tokens,
            pos: 0,
        };
        let val = parser.parse_or()?;
        if parser.pos != tokens.len() {
            return Err(format!(
                "unexpected trailing tokens in expr {expr:?}: {:?}",
                &tokens[parser.pos..]
            ));
        }
        Ok(val)
    }
}

fn tcl_truthy(s: &str) -> bool {
    let t = s.trim();
    if t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes") {
        return true;
    }
    if t.is_empty() || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("no") {
        return false;
    }
    if let Ok(i) = t.parse::<i64>() {
        return i != 0;
    }
    if let Ok(f) = t.parse::<f64>() {
        return f != 0.0;
    }
    true
}

#[derive(Debug, Clone)]
enum ExprTok {
    Val(String),
    Op(String),
    LParen,
    RParen,
}

fn tokenize_expr(expr: &str, runner: &mut TclRunner<'_>) -> Result<Vec<ExprTok>, String> {
    let bytes = expr.as_bytes();
    let mut i = 0;
    let mut toks = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let b = bytes[i];
        match b {
            b'(' => {
                toks.push(ExprTok::LParen);
                i += 1;
            }
            b')' => {
                toks.push(ExprTok::RParen);
                i += 1;
            }
            b'[' => {
                let (sub, next) = read_bracketed(expr, i)?;
                i = next;
                match runner.eval_script(&sub) {
                    EvalFlow::Ok(v) | EvalFlow::Return(v) => toks.push(ExprTok::Val(v)),
                    EvalFlow::Err(e) => return Err(e),
                    _ => return Err("unexpected control flow in expr".to_owned()),
                }
            }
            b'{' => {
                let (lit, next) = read_braced(expr, i)?;
                i = next;
                toks.push(ExprTok::Val(lit));
            }
            b'"' => {
                let (parts, next) = read_quoted(expr, i)?;
                i = next;
                let val = runner.eval_word_parts(&parts)?;
                toks.push(ExprTok::Val(val));
            }
            b'$' => {
                let (name, next) = read_var_name(expr, i);
                i = next;
                toks.push(ExprTok::Val(runner.get_var(&name)));
            }
            b'&' if bytes.get(i + 1) == Some(&b'&') => {
                toks.push(ExprTok::Op("&&".to_owned()));
                i += 2;
            }
            b'|' if bytes.get(i + 1) == Some(&b'|') => {
                toks.push(ExprTok::Op("||".to_owned()));
                i += 2;
            }
            b'=' if bytes.get(i + 1) == Some(&b'=') => {
                toks.push(ExprTok::Op("==".to_owned()));
                i += 2;
            }
            b'!' if bytes.get(i + 1) == Some(&b'=') => {
                toks.push(ExprTok::Op("!=".to_owned()));
                i += 2;
            }
            b'<' if bytes.get(i + 1) == Some(&b'=') => {
                toks.push(ExprTok::Op("<=".to_owned()));
                i += 2;
            }
            b'>' if bytes.get(i + 1) == Some(&b'=') => {
                toks.push(ExprTok::Op(">=".to_owned()));
                i += 2;
            }
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                toks.push(ExprTok::Op("<<".to_owned()));
                i += 2;
            }
            b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' => {
                toks.push(ExprTok::Op((b as char).to_string()));
                i += 1;
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(
                        bytes[i],
                        b'(' | b')'
                            | b'['
                            | b']'
                            | b'{'
                            | b'}'
                            | b'"'
                            | b'$'
                            | b'!'
                            | b'<'
                            | b'>'
                            | b'='
                            | b'&'
                            | b'|'
                            | b'+'
                            | b'-'
                            | b'*'
                            | b'/'
                    )
                {
                    i += 1;
                }
                let word = &expr[start..i];
                if matches!(word, "eq" | "ne") {
                    toks.push(ExprTok::Op(word.to_owned()));
                } else {
                    toks.push(ExprTok::Val(word.to_owned()));
                }
            }
        }
    }
    Ok(toks)
}

struct ExprParser<'a> {
    tokens: &'a [ExprTok],
    pos: usize,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&ExprTok> {
        self.tokens.get(self.pos)
    }

    fn match_op(&mut self, ops: &[&str]) -> Option<String> {
        if let Some(ExprTok::Op(op)) = self.peek() {
            if ops.contains(&op.as_str()) {
                let res = op.clone();
                self.pos += 1;
                return Some(res);
            }
        }
        None
    }

    fn parse_or(&mut self) -> Result<String, String> {
        let mut left = self.parse_and()?;
        while self.match_op(&["||"]).is_some() {
            let right = self.parse_and()?;
            left = if tcl_truthy(&left) || tcl_truthy(&right) {
                "1"
            } else {
                "0"
            }
            .to_owned();
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<String, String> {
        let mut left = self.parse_cmp()?;
        while self.match_op(&["&&"]).is_some() {
            let right = self.parse_cmp()?;
            left = if tcl_truthy(&left) && tcl_truthy(&right) {
                "1"
            } else {
                "0"
            }
            .to_owned();
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<String, String> {
        let mut left = self.parse_shift()?;
        while let Some(op) = self.match_op(&["==", "!=", "eq", "ne", "<", "<=", ">", ">="]) {
            let right = self.parse_shift()?;
            let res = match op.as_str() {
                "eq" => left == right,
                "ne" => left != right,
                "==" => cmp_tcl_eq(&left, &right),
                "!=" => !cmp_tcl_eq(&left, &right),
                "<" => cmp_tcl_ord(&left, &right, |o| o.is_lt()),
                "<=" => cmp_tcl_ord(&left, &right, |o| o.is_le()),
                ">" => cmp_tcl_ord(&left, &right, |o| o.is_gt()),
                ">=" => cmp_tcl_ord(&left, &right, |o| o.is_ge()),
                _ => unreachable!(),
            };
            left = if res { "1" } else { "0" }.to_owned();
        }
        Ok(left)
    }

    fn parse_shift(&mut self) -> Result<String, String> {
        let mut left = self.parse_add()?;
        while self.match_op(&["<<"]).is_some() {
            let right = self.parse_add()?;
            let a = left.trim().parse::<i64>().unwrap_or(0);
            let b = right.trim().parse::<u32>().unwrap_or(0);
            left = a.wrapping_shl(b).to_string();
        }
        Ok(left)
    }

    fn parse_add(&mut self) -> Result<String, String> {
        let mut left = self.parse_mul()?;
        while let Some(op) = self.match_op(&["+", "-"]) {
            let right = self.parse_mul()?;
            let a = left.trim().parse::<i64>().unwrap_or(0);
            let b = right.trim().parse::<i64>().unwrap_or(0);
            left = if op == "+" { a + b } else { a - b }.to_string();
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<String, String> {
        let mut left = self.parse_unary()?;
        while let Some(op) = self.match_op(&["*", "/"]) {
            let right = self.parse_unary()?;
            let a = left.trim().parse::<i64>().unwrap_or(0);
            let b = right.trim().parse::<i64>().unwrap_or(1);
            left = if op == "*" { a * b } else { a / b }.to_string();
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<String, String> {
        if let Some(op) = self.match_op(&["!", "-", "+"]) {
            let val = self.parse_unary()?;
            return match op.as_str() {
                "!" => Ok(if tcl_truthy(&val) { "0" } else { "1" }.to_owned()),
                "-" => Ok((-val.trim().parse::<i64>().unwrap_or(0)).to_string()),
                _ => Ok(val),
            };
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<String, String> {
        match self.peek().cloned() {
            Some(ExprTok::LParen) => {
                self.pos += 1;
                let v = self.parse_or()?;
                if matches!(self.peek(), Some(ExprTok::RParen)) {
                    self.pos += 1;
                    Ok(v)
                } else {
                    Err(format!("unclosed '(' in expr, got {:?}", self.peek()))
                }
            }
            Some(ExprTok::Val(v)) => {
                self.pos += 1;
                Ok(v)
            }
            other => Err(format!("unexpected token in expr: {other:?}")),
        }
    }
}

fn cmp_tcl_eq(a: &str, b: &str) -> bool {
    if let (Ok(ai), Ok(bi)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) {
        return ai == bi;
    }
    if let (Ok(af), Ok(bf)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        return af == bf;
    }
    a == b
}

fn cmp_tcl_ord(a: &str, b: &str, pred: fn(std::cmp::Ordering) -> bool) -> bool {
    if let (Ok(ai), Ok(bi)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) {
        return pred(ai.cmp(&bi));
    }
    if let (Ok(af), Ok(bf)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        return pred(af.total_cmp(&bf));
    }
    pred(a.cmp(b))
}

#[derive(Debug, Clone)]
struct Word {
    expand: bool,
    parts: Vec<Part>,
}

#[derive(Debug, Clone)]
enum Part {
    Lit(String),
    Var(String),
    Cmd(String),
}

fn parse_script(src: &str) -> Result<Vec<Vec<Word>>, String> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut commands = Vec::new();
    let mut current = Vec::new();

    while i < bytes.len() {
        // Skip horizontal whitespace and backslash-newline continuations.
        while i < bytes.len() {
            if matches!(bytes[i], b' ' | b'\t' | b'\r') {
                i += 1;
            } else if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                break;
            }
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'\n' | b';' => {
                if !current.is_empty() {
                    commands.push(std::mem::take(&mut current));
                }
                i += 1;
            }
            b'#' if current.is_empty() => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            _ => {
                let (word, next) = read_word(src, i)?;
                current.push(word);
                i = next;
            }
        }
    }
    if !current.is_empty() {
        commands.push(current);
    }
    Ok(commands)
}

fn read_word(src: &str, mut i: usize) -> Result<(Word, usize), String> {
    let bytes = src.as_bytes();
    let mut expand = false;
    if src[i..].starts_with("{*}")
        && bytes
            .get(i + 3)
            .is_some_and(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b';'))
    {
        expand = true;
        i += 3;
    }

    if bytes[i] == b'{' {
        let (lit, next) = read_braced(src, i)?;
        return Ok((
            Word {
                expand,
                parts: vec![Part::Lit(lit)],
            },
            next,
        ));
    }
    if bytes[i] == b'"' {
        let (parts, next) = read_quoted(src, i)?;
        return Ok((Word { expand, parts }, next));
    }

    let mut parts = Vec::new();
    let mut lit = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b';') {
            break;
        }
        match b {
            b'\\' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    // Backslash-newline inside a bare word terminates the word like whitespace.
                    break;
                }
                let (ch, next) = read_escape(src, i);
                lit.push(ch);
                i = next;
            }
            b'$' => {
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                let (name, next) = read_var_name(src, i);
                if name.is_empty() {
                    lit.push('$');
                } else {
                    parts.push(Part::Var(name));
                }
                i = next;
            }
            b'[' => {
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                let (sub, next) = read_bracketed(src, i)?;
                parts.push(Part::Cmd(sub));
                i = next;
            }
            _ => {
                let ch = src[i..].chars().next().unwrap();
                lit.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    if !lit.is_empty() || parts.is_empty() {
        parts.push(Part::Lit(lit));
    }
    Ok((Word { expand, parts }, i))
}

fn read_braced(src: &str, start: usize) -> Result<(String, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut depth = 1usize;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'\n' {
                out.push(' ');
                i += 2;
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                continue;
            }
            out.push('\\');
            let next_ch = src[i + 1..].chars().next().unwrap();
            out.push(next_ch);
            i += 1 + next_ch.len_utf8();
            continue;
        }
        if b == b'{' {
            depth += 1;
            out.push('{');
            i += 1;
        } else if b == b'}' {
            depth -= 1;
            i += 1;
            if depth == 0 {
                return Ok((out, i));
            }
            out.push('}');
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Err("unterminated '{' in TCL script".to_owned())
}

fn read_quoted(src: &str, start: usize) -> Result<(Vec<Part>, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut parts = Vec::new();
    let mut lit = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' => {
                if !lit.is_empty() || parts.is_empty() {
                    parts.push(Part::Lit(lit));
                }
                return Ok((parts, i + 1));
            }
            b'\\' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    lit.push(' ');
                    i += 2;
                    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                        i += 1;
                    }
                    continue;
                }
                let (ch, next) = read_escape(src, i);
                lit.push(ch);
                i = next;
            }
            b'$' => {
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                let (name, next) = read_var_name(src, i);
                if name.is_empty() {
                    lit.push('$');
                } else {
                    parts.push(Part::Var(name));
                }
                i = next;
            }
            b'[' => {
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                let (sub, next) = read_bracketed(src, i)?;
                parts.push(Part::Cmd(sub));
                i = next;
            }
            _ => {
                let ch = src[i..].chars().next().unwrap();
                lit.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Err("unterminated '\"' in TCL script".to_owned())
}

fn read_bracketed(src: &str, start: usize) -> Result<(String, usize), String> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut bracket_depth = 1usize;
    let mut brace_depth = 0usize;
    let mut in_quotes = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if brace_depth > 0 {
            if b == b'{' {
                brace_depth += 1;
            } else if b == b'}' {
                brace_depth -= 1;
            }
            i += 1;
            continue;
        }
        if in_quotes {
            if b == b'"' {
                in_quotes = false;
            } else if b == b'[' {
                bracket_depth += 1;
            } else if b == b']' && bracket_depth > 1 {
                bracket_depth -= 1;
            }
            i += 1;
            continue;
        }
        match b {
            b'{' => brace_depth = 1,
            b'"' => in_quotes = true,
            b'[' => bracket_depth += 1,
            b']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    return Ok((src[start + 1..i].to_owned(), i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err("unterminated '[' in TCL script".to_owned())
}

fn read_var_name(src: &str, start: usize) -> (String, usize) {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    if bytes.get(i) == Some(&b'{') {
        i += 1;
        let name_start = i;
        while i < bytes.len() && bytes[i] != b'}' {
            i += 1;
        }
        let name = src[name_start..i].to_owned();
        if i < bytes.len() {
            i += 1;
        }
        return (name, i);
    }
    let name_start = i;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b':')
    {
        i += 1;
    }
    (src[name_start..i].to_owned(), i)
}

fn read_escape(src: &str, start: usize) -> (char, usize) {
    let bytes = src.as_bytes();
    if start + 1 >= bytes.len() {
        return ('\\', start + 1);
    }
    match bytes[start + 1] {
        b'n' => ('\n', start + 2),
        b'r' => ('\r', start + 2),
        b't' => ('\t', start + 2),
        b'x' if start + 3 < bytes.len() => {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[start + 2]), hex_val(bytes[start + 3])) {
                return (char::from((hi << 4) | lo), start + 4);
            }
            ('x', start + 2)
        }
        other => (char::from(other), start + 2),
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_tcl_list(src: &str) -> Result<Vec<String>, String> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'{' {
            let (elem, next) = read_braced(src, i)?;
            out.push(elem);
            i = next;
        } else if bytes[i] == b'"' {
            i += 1;
            let mut elem = String::new();
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    let (ch, next) = read_escape(src, i);
                    elem.push(ch);
                    i = next;
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    elem.push(ch);
                    i += ch.len_utf8();
                }
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push(elem);
        } else {
            let mut elem = String::new();
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                if bytes[i] == b'\\' {
                    let (ch, next) = read_escape(src, i);
                    elem.push(ch);
                    i = next;
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    elem.push(ch);
                    i += ch.len_utf8();
                }
            }
            out.push(elem);
        }
    }
    Ok(out)
}

fn parse_list_index(s: &str, len: usize) -> Option<usize> {
    if s == "end" {
        return len.checked_sub(1);
    }
    if let Some(rest) = s.strip_prefix("end-") {
        let off = rest.parse::<usize>().ok()?;
        return len.checked_sub(1 + off);
    }
    let idx = s.parse::<isize>().ok()?;
    if idx < 0 || (idx as usize) >= len {
        None
    } else {
        Some(idx as usize)
    }
}

fn parse_list_index_clamped(s: &str, len: usize, upper: bool) -> usize {
    if s == "end" {
        return len.saturating_sub(1);
    }
    if let Some(rest) = s.strip_prefix("end-") {
        let off = rest.parse::<usize>().unwrap_or(0);
        return len.saturating_sub(1 + off);
    }
    let idx = s.parse::<isize>().unwrap_or(0);
    if idx < 0 {
        0
    } else if upper {
        (idx as usize).min(len.saturating_sub(1))
    } else {
        idx as usize
    }
}
