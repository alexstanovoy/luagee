use std::io::Write as _;
use std::path::PathBuf;
use std::process;

use remedy_lua::{Libs, Limits, Lua, ModuleSource};

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: remedy_lua_runner <script.lua>");
        process::exit(2);
    };
    let path = PathBuf::from(arg);
    let source = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("remedy_lua_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let limits = Limits::default()
        .fuel(1u64 << 40)
        .memory(512 << 20);
    let mut lua = Lua::new(limits, Libs::ALL | Libs::REQUIRE);
    lua.set_module_loader(Some(move |name: &str| {
        let rel = name.replace('.', "/");
        let file = base_dir.join(format!("{rel}.lua"));
        std::fs::read(&file)
            .ok()
            .map(|bytes| ModuleSource::new(bytes, format!("{rel}.lua")))
    }));

    let name = format!("={}", path.display());
    let res = lua.exec(&source, &name);
    let out = lua.take_output();
    if !out.is_empty() {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(out.as_bytes()).expect("write stdout");
        stdout.flush().expect("flush stdout");
    }
    if let Err(e) = res {
        eprintln!("remedy_lua: {e:?}");
        process::exit(1);
    }
}
