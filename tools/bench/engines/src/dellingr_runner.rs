use std::io::Write as _;
use std::path::PathBuf;
use std::process;
use std::sync::OnceLock;

use dellingr::{ArgCount, HostCallbacks, Program, RetCount, State};

static BASE_DIR: OnceLock<PathBuf> = OnceLock::new();

struct StdoutCallbacks;

impl HostCallbacks for StdoutCallbacks {
    fn on_print(&mut self, _source: Option<&[u8]>, _line: u32, message: &[u8]) {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(message);
        let _ = out.write_all(b"\n");
    }
}

fn lua_require(state: &mut State) -> dellingr::Result<u8> {
    let name = state.to_string(1)?;
    state.get_global("__loaded")?;
    state.push_string(&name)?;
    state.get_table(-2)?;
    if !matches!(state.typ(-1), dellingr::LuaType::Nil) {
        return Ok(1);
    }
    state.pop(1)?;

    let rel = name.replace('.', "/");
    let file = BASE_DIR
        .get()
        .expect("base dir initialized")
        .join(format!("{rel}.lua"));
    let source = match std::fs::read(&file) {
        Ok(b) => b,
        Err(e) => {
            state.get_global("error")?;
            state.push_string(&format!("module '{name}' not found: {e}"))?;
            state.call(ArgCount::Fixed(1), RetCount::Fixed(0))?;
            return Ok(0);
        }
    };
    let chunk_name = format!("@{rel}.lua");
    let program = Program::compile(&source, Some(chunk_name.as_bytes()))?;
    state.load(&program)?;
    state.call(ArgCount::Fixed(0), RetCount::Fixed(1))?;
    if matches!(state.typ(-1), dellingr::LuaType::Nil) {
        state.pop(1)?;
        state.push_boolean(true)?;
    }
    state.push_string(&name)?;
    state.push_value(-2)?;
    state.set_table(-4)?;
    Ok(1)
}

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: dellingr_runner <script.lua>");
        process::exit(2);
    };
    let path = PathBuf::from(arg);
    let source = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("dellingr_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();
    let _ = BASE_DIR.set(base_dir);

    let program = Program::compile(&source, Some(path.to_string_lossy().as_bytes()))
        .unwrap_or_else(|e| {
            eprintln!("dellingr compile: {e}");
            process::exit(1);
        });
    let mut state = State::builder()
        .callbacks(Box::new(StdoutCallbacks))
        .build();
    state.set_cost_budget(i64::MAX / 2).expect("set cost budget");
    state.new_table().expect("create __loaded");
    state.set_global("__loaded").expect("set __loaded");
    let req_handle = state
        .add_rust_fn("require", lua_require)
        .expect("register require");
    state.push_rust_fn(req_handle).expect("push require");
    state.set_global("require").expect("set require");

    if let Err(e) = state
        .load(&program)
        .and_then(|()| state.call(ArgCount::Fixed(0), RetCount::Fixed(0)))
    {
        eprintln!("dellingr: {e}");
        process::exit(1);
    }
    let _ = std::io::stdout().flush();
}
