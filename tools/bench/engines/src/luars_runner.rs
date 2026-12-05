use std::path::PathBuf;
use std::process;

use luars::{Lua, LuaApi, SafeOption, SandboxConfig, Stdlib};

fn main() {
    let mut sandbox = false;
    let mut path = None;
    for arg in std::env::args().skip(1) {
        if arg == "--sandbox" {
            sandbox = true;
        } else if path.is_none() {
            path = Some(PathBuf::from(arg));
        } else {
            eprintln!("usage: luars_runner [--sandbox] <script.lua>");
            process::exit(2);
        }
    }
    let Some(path) = path else {
        eprintln!("usage: luars_runner [--sandbox] <script.lua>");
        process::exit(2);
    };
    let source = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        eprintln!("luars_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let mut lua = Lua::new(SafeOption::default());
    lua.open_stdlib(Stdlib::All).expect("open stdlibs");
    let dir_str = base_dir.to_string_lossy().replace('\\', "/");
    let setup = format!("if package then package.path = {dir_str:?} .. '/?.lua;' .. (package.path or '') end");
    if let Err(e) = lua.execute(&setup) {
        eprintln!("luars setup: {e:?}");
        process::exit(1);
    }

    let result = if sandbox {
        let mut cfg = SandboxConfig::default();
        cfg.coroutine = true;
        cfg.package = true;
        cfg.allow_require = true;
        cfg.allow_load = true;
        cfg.memory_limit_bytes = Some(512 << 20);
        cfg.instruction_limit = Some(1 << 40);
        lua.load(&source)
            .set_name(path.to_string_lossy())
            .with_sandbox(&cfg)
            .exec()
    } else {
        lua.load(&source).set_name(path.to_string_lossy()).exec()
    };

    if let Err(e) = result {
        let full = lua.get_error_message(e);
        eprintln!("luars: {full}");
        process::exit(1);
    }
}
