use std::path::PathBuf;
use std::process;

fn main() {
    let mut sandbox = false;
    let mut path = None;
    for arg in std::env::args().skip(1) {
        if arg == "--sandbox" {
            sandbox = true;
        } else if path.is_none() {
            path = Some(PathBuf::from(arg));
        } else {
            eprintln!("usage: luau_runner [--sandbox] <script.lua>");
            process::exit(2);
        }
    }
    let Some(path) = path else {
        eprintln!("usage: luau_runner [--sandbox] <script.lua>");
        process::exit(2);
    };
    let source = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("luau_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let lua = mlua::Lua::new();
    let loaded = lua.create_table().expect("create loaded table");
    let loaded_key = lua.create_registry_value(loaded).expect("register loaded");
    let req = lua
        .create_function(move |lua, name: String| {
            let loaded: mlua::Table = lua.registry_value(&loaded_key)?;
            let cached: mlua::Value = loaded.get(name.as_str())?;
            if !cached.is_nil() {
                return Ok(cached);
            }
            let rel = name.replace('.', "/");
            let file = base_dir.join(format!("{rel}.lua"));
            let bytes = std::fs::read(&file).map_err(|e| {
                mlua::Error::RuntimeError(format!("module '{name}' not found: {e}"))
            })?;
            let val: mlua::Value = lua.load(bytes).set_name(format!("@{rel}.lua")).eval()?;
            let stored = if val.is_nil() {
                mlua::Value::Boolean(true)
            } else {
                val
            };
            loaded.set(name.as_str(), stored.clone())?;
            Ok(stored)
        })
        .expect("create require");
    lua.globals().set("require", req).expect("set require");

    if sandbox {
        lua.sandbox(true).expect("enable luau sandbox");
    }

    let chunk_name = format!("@{}", path.display());
    if let Err(err) = lua.load(source).set_name(chunk_name).exec() {
        eprintln!("luau: {err}");
        process::exit(1);
    }
}
