use std::path::PathBuf;
use std::process;

use omnilua::{Lua, LuaVersion, SandboxConfig, Value};

fn install_confined_require(lua: &Lua, base_dir: PathBuf) -> omnilua::Result<()> {
    let loaded = lua.create_table()?;
    let req = lua.create_function(move |lua, name: String| {
        let cached: Value = loaded.get(name.as_str())?;
        if !matches!(cached, Value::Nil) {
            return Ok(cached);
        }
        let rel = name.replace('.', "/");
        let file = base_dir.join(format!("{rel}.lua"));
        let bytes = match std::fs::read(&file) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("module '{name}' not found: {e}");
                return lua.load(format!("error({msg:?})")).eval();
            }
        };
        let val: Value = lua.load(&bytes).set_name(format!("@{rel}.lua")).eval()?;
        let stored = if matches!(val, Value::Nil) {
            Value::Boolean(true)
        } else {
            val
        };
        loaded.set(name.as_str(), stored.clone())?;
        Ok(stored)
    })?;
    lua.globals().set("require", req)?;
    Ok(())
}

fn main() {
    let mut mode = "51";
    let mut path = None;
    for arg in std::env::args().skip(1) {
        if arg == "--sandbox" {
            mode = "sandbox";
        } else if arg == "--51" {
            mode = "51";
        } else if path.is_none() {
            path = Some(PathBuf::from(arg));
        } else {
            eprintln!("usage: omnilua_runner [--51 | --sandbox] <script.lua>");
            process::exit(2);
        }
    }
    let Some(path) = path else {
        eprintln!("usage: omnilua_runner [--51 | --sandbox] <script.lua>");
        process::exit(2);
    };
    let source = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("omnilua_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let (lua, _guard) = if mode == "sandbox" {
        let mut cfg = SandboxConfig::strict();
        cfg.instruction_limit = Some(1 << 40);
        cfg.memory_limit_bytes = Some(512 << 20);
        let (lua, guard) = Lua::sandboxed(cfg).unwrap_or_else(|e| {
            eprintln!("omnilua_sandbox init: {e}");
            process::exit(1);
        });
        install_confined_require(&lua, base_dir).expect("install require");
        (lua, Some(guard))
    } else {
        let lua = Lua::new_versioned(LuaVersion::V51);
        install_confined_require(&lua, base_dir).expect("install require");
        (lua, None)
    };

    if let Err(e) = lua
        .load(&source)
        .set_name(format!("@{}", path.display()))
        .exec()
    {
        eprintln!("omnilua: {e}");
        process::exit(1);
    }
}
