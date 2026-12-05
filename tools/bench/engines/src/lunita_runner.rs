use std::path::PathBuf;
use std::process;
use std::sync::Arc;

use lunita::{Callback, CallbackReturn, Closure, Executor, Limits, Lua, String as LuaString};

const REQUIRE_SHIM: &[u8] = br#"
local _loaded = {}
function require(name)
    local v = _loaded[name]
    if v ~= nil then return v end
    local fn = __load_module(name)
    v = fn()
    if v == nil then v = true end
    _loaded[name] = v
    return v
end
"#;

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: lunita_runner <script.lua>");
        process::exit(2);
    };
    let path = PathBuf::from(arg);
    let source = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("lunita_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = Arc::new(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf(),
    );

    let mut lua = Lua::full();
    lua.set_limits(Limits {
        memory: Some(512 << 20),
        string_len: Some(64 << 20),
    });

    let loader_dir = Arc::clone(&base_dir);
    let init_ex = lua
        .try_enter(|ctx| {
            let load_mod = Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
                let name_val = stack.consume::<LuaString>(ctx)?;
                let name = name_val.to_str().map_err(|e| {
                    lunita::Error::from_value(
                        ctx.intern(format!("invalid module name: {e}").as_bytes())
                            .into(),
                    )
                })?;
                let rel = name.replace('.', "/");
                let file = loader_dir.join(format!("{rel}.lua"));
                let bytes = std::fs::read(&file).map_err(|e| {
                    lunita::Error::from_value(
                        ctx.intern(format!("module '{name}' not found: {e}").as_bytes())
                            .into(),
                    )
                })?;
                let closure = Closure::load(ctx, Some(&format!("@{rel}.lua")), &bytes[..])?;
                stack.push_front(closure.into());
                Ok(CallbackReturn::Return)
            });
            ctx.globals().set(ctx, "__load_module", load_mod)?;
            let shim = Closure::load(ctx, Some("@require_shim"), REQUIRE_SHIM)?;
            Ok(ctx.stash(Executor::start(ctx, shim.into(), ())))
        })
        .unwrap_or_else(|e| {
            eprintln!("lunita init: {e}");
            process::exit(1);
        });
    if let Err(e) = lua.execute::<()>(&init_ex) {
        eprintln!("lunita require init: {e}");
        process::exit(1);
    }

    let ex = lua
        .try_enter(|ctx| {
            let chunk_name = format!("@{}", path.display());
            let closure = Closure::load(ctx, Some(&chunk_name), &source[..])?;
            Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
        })
        .unwrap_or_else(|e| {
            eprintln!("lunita compile: {e}");
            process::exit(1);
        });
    if let Err(e) = lua.execute::<()>(&ex) {
        eprintln!("lunita: {e}");
        process::exit(1);
    }
}
