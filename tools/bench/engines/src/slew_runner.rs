use std::io::Write as _;
use std::path::PathBuf;
use std::process;

use slew::{Lua, StdHost, Step};

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: slew_runner <script.lua>");
        process::exit(2);
    };
    let path = PathBuf::from(arg);
    let source = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("slew_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let host = StdHost::new(&base_dir);
    let stdout_sink = host.stdout_sink();
    let mut lua = Lua::new();
    lua.set_host(host);
    let dir_for_reader = base_dir.clone();
    lua.set_file_reader(move |p: &str| {
        let candidate = PathBuf::from(p);
        let full = if candidate.is_absolute() {
            candidate
        } else {
            dir_for_reader.join(candidate)
        };
        match std::fs::read(&full) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", full.display())),
        }
    });

    let dir_str = base_dir.to_string_lossy().replace('\\', "/");
    let setup = format!("if package then package.path = {dir_str:?} .. '/?.lua;' .. (package.path or '') end");
    let setup_chunk = lua.load(&setup).expect("compile package setup");
    let mut setup_exec = lua.execute(&setup_chunk);
    while matches!(setup_exec.step(&mut lua, 1_000_000).expect("setup step"), Step::Pending) {}

    let chunk = lua
        .load_named(&format!("@{}", path.display()), &source)
        .unwrap_or_else(|e| {
            eprintln!("slew compile: {e}");
            process::exit(1);
        });
    let mut exec = lua.execute(&chunk);
    let res = loop {
        match exec.step(&mut lua, 10_000_000) {
            Ok(Step::Done(_)) => break Ok(()),
            Ok(Step::Pending) => continue,
            Ok(other) => break Err(format!("unexpected step outcome: {other:?}")),
            Err(e) => break Err(format!("{e}")),
        }
    };

    let bytes = stdout_sink.borrow();
    if !bytes.is_empty() {
        let mut out = std::io::stdout().lock();
        out.write_all(&bytes).expect("write stdout");
        out.flush().expect("flush stdout");
    }
    if let Err(e) = res {
        eprintln!("slew: {e}");
        process::exit(1);
    }
}
