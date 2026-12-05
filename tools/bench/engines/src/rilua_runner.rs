use std::path::PathBuf;
use std::process;

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: rilua_runner <script.lua>");
        process::exit(2);
    };
    let path = PathBuf::from(arg);
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let mut lua = rilua::Lua::new().unwrap_or_else(|e| {
        eprintln!("rilua init: {e}");
        process::exit(1);
    });
    let dir_str = base_dir.to_string_lossy().replace('\\', "/");
    let setup = format!("if package then package.path = {dir_str:?} .. '/?.lua;' .. (package.path or '') end");
    if let Err(e) = lua.exec(&setup) {
        eprintln!("rilua setup: {e}");
        process::exit(1);
    }
    if let Err(e) = lua.exec_file(&path.to_string_lossy()) {
        eprintln!("rilua: {e}");
        process::exit(1);
    }
}
