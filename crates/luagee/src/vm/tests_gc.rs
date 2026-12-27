//! Forced-collection corpus sweep, audited-site OOM rooting tests, and overflow root-buffer reclamation tests.

use crate::value::SlotVal;
use crate::{Keys, Limits, Lua, Value};

#[test]
fn forced_oom_collection_covers_audited_stdlib_and_vm_sites() {
    let keys = Keys {
        hash: [193, 271],
        random: 0,
    };
    let cases: &[(&str, &str)] = &[
        (
            "module_dotted_and_options",
            "local g, ld = _G, package.loaded\n\
             local seen = 0\n\
             local function opt(m) m.tag = 'ok' seen = seen + 1 end\n\
             for i = 1, 40 do\n\
               local f = loadstring('module(...)')\n\
               local name = 'mod' .. i .. '.sub' .. i .. '.leaf'\n\
               f(name, package.seeall, opt)\n\
               assert(ld[name]._NAME == name and ld[name].tag == 'ok')\n\
               g['mod' .. i] = nil\n\
               ld[name] = nil\n\
             end\n\
             return seen",
        ),
        (
            "debug_getinfo_all_options",
            "local function target(a, b)\n\
               local info_inner = debug.getinfo(1, 'nSlufL')\n\
               return a + b + (info_inner.linedefined or 0)\n\
             end\n\
             local sum = 0\n\
             for i = 1, 60 do\n\
               local info = debug.getinfo(target, 'nSlufL')\n\
               assert(info.what == 'Lua' and info.func == target and type(info.short_src) == 'string')\n\
               local cinfo = debug.getinfo(assert)\n\
               assert(cinfo.what == 'C' and cinfo.source == '=[C]' and cinfo.func == assert)\n\
               sum = sum + target(i, 1)\n\
             end\n\
             return sum",
        ),
        (
            "table_sort_all_swap_and_pivot_sites",
            "local t1, t2 = {}, {}\n\
             for i = 1, 90 do\n\
               t1[i] = { k = ((i * 53 + 17) % 90) }\n\
               t2[i] = 's' .. string.format('%03d', (i * 37 + 11) % 90)\n\
             end\n\
             table.sort(t1, function(a, b) local _ = {a, b} return a.k < b.k end)\n\
             table.sort(t2)\n\
             for i = 2, 90 do\n\
               assert(t1[i - 1].k <= t1[i].k)\n\
               assert(t2[i - 1] <= t2[i])\n\
             end\n\
             return t1[1].k, t1[90].k, t2[1], t2[90]",
        ),
        (
            "buffer_put_tostring_returns_fresh_buffer",
            "local sb = require('string.buffer')\n\
             local dst = sb.new(16)\n\
             for i = 1, 30 do\n\
               local obj = setmetatable({i}, {\n\
                 __tostring = function(self)\n\
                   local fresh = sb.new(32)\n\
                   fresh:put('item:' .. self[1] .. ';')\n\
                   return fresh\n\
                 end,\n\
               })\n\
               dst:put(obj)\n\
             end\n\
             local out = dst:get()\n\
             return #out, string.sub(out, 1, 14)",
        ),
        (
            "buffer_encode_weak_valued_table",
            "local sb = require('string.buffer')\n\
             local w = setmetatable({}, { __mode = 'v' })\n\
             local keep = {}\n\
             for i = 1, 20 do\n\
               local v = { a = i, b = 'v' .. i }\n\
               keep[i] = v\n\
               w['k' .. i] = v\n\
             end\n\
             local enc = sb.encode(w)\n\
             local dec = sb.decode(enc)\n\
             local sum = 0\n\
             for i = 1, 20 do sum = sum + dec['k' .. i].a end\n\
             return sum",
        ),
        (
            "table_move_metamethod_and_plain",
            "local eq_calls = 0\n\
             local mt = { __eq = function(a, b) eq_calls = eq_calls + 1 local _ = {a, b} return rawequal(a, b) end }\n\
             local src = setmetatable({10, 20, 30, 40, 50}, mt)\n\
             local dst = setmetatable({}, mt)\n\
             table.move(src, 1, 5, 1, dst)\n\
             table.move(dst, 1, 4, 2)\n\
             local s = 0\n\
             for i = 1, 5 do s = s + dst[i] end\n\
             return s, eq_calls",
        ),
        (
            "tail_call_and_index_missing_metamethod",
            "local function down(n, acc)\n\
               if n == 0 then return acc end\n\
               return down(n - 1, acc + n)\n\
             end\n\
             local mt = setmetatable({}, { __mode = 'v' })\n\
             local o = setmetatable({}, mt)\n\
             mt.__index = function(_, k) local _ = {k} return nil end\n\
             local missing = 0\n\
             for i = 1, 30 do\n\
               if o['missing_' .. i] == nil then missing = missing + 1 end\n\
             end\n\
             return down(80, 0), missing",
        ),
    ];

    let describe = |lua: &mut Lua, values: &[Value]| -> Vec<String> {
        values
            .iter()
            .map(|v| match *v {
                Value::Nil => "nil".to_owned(),
                Value::Boolean(b) => b.to_string(),
                Value::Number(n) => format!("{n:?}"),
                Value::String(s) => format!(
                    "str:{:?}",
                    String::from_utf8_lossy(lua.vm().heap.string(s.0.to_local()))
                ),
                other => format!("{other:?}"),
            })
            .collect()
    };

    let limits = Limits::DEFAULT
        .with_memory(16 << 20)
        .with_fuel_per_call(200_000_000)
        .with_fuel_per_tick(200_000_000);
    for &(name, script) in cases {
        let mut normal = Lua::new(limits, keys).unwrap();
        let expected = normal.exec(name, script.as_bytes()).unwrap();
        let expected_desc = describe(&mut normal, &expected);

        let mut forced = Lua::new(limits, keys).unwrap();
        forced.vm().gc_force_oom_collect = true;
        forced.vm().gc_force_oom_stride = 1;
        let actual = forced.exec(name, script.as_bytes()).unwrap_or_else(|err| {
            panic!("{name}: forced emergency collection failed: {err:?}");
        });
        let actual_desc = describe(&mut forced, &actual);
        assert_eq!(
            actual_desc, expected_desc,
            "{name}: forced collection output mismatch"
        );
    }
}

#[test]
fn oom_root_vec_releases_overflow_capacity_after_drop() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [13, 29],
            random: 0,
        },
    )
    .unwrap();
    let vm = lua.vm();
    let mut roots = Vec::new();
    for _ in 0..24 {
        let t = vm.allocate_table(0, 0).unwrap();
        roots.push(SlotVal::Table(t));
    }
    assert_eq!(vm.oom_root_vec.capacity(), 0);
    {
        let guard = vm.oom_root_guard(&roots);
        assert_eq!(guard.oom_roots_len as usize, guard.oom_roots.len());
        assert_eq!(guard.oom_root_vec.len(), 24 - guard.oom_roots.len());
        assert!(guard.oom_root_vec.capacity() > 0);
    }
    assert_eq!(vm.oom_roots_len, 0);
    assert!(vm.oom_root_vec.is_empty());
    assert_eq!(
        vm.oom_root_vec.capacity(),
        0,
        "oom_root_vec overflow capacity must be released when outer guard drops"
    );

    // Nested guards must preserve outer overflow entries until the outermost guard drops.
    {
        let mut outer = vm.oom_root_guard(&roots);
        let outer_vec_len = outer.oom_root_vec.len();
        {
            let inner = outer.oom_root_guard(&roots[..4]);
            assert_eq!(inner.oom_root_vec.len(), outer_vec_len + 4);
        }
        assert_eq!(outer.oom_root_vec.len(), outer_vec_len);
        assert!(outer.oom_root_vec.capacity() > 0);
    }
    assert_eq!(vm.oom_roots_len, 0);
    assert_eq!(vm.oom_root_vec.capacity(), 0);
}

#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
#[test]
fn forced_oom_collection_across_entire_lua_corpus() {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn collect_lua_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                collect_lua_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "lua") {
                out.push(path);
            }
        }
    }

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root");
    let roots = [
        "crates/luagee/tests",
        "crates/luagee_aot/tests",
        "crates/luagee_mlua/tests",
        "tools/bench",
        "tools/suites",
    ];
    let mut files = Vec::new();
    for rel in roots {
        collect_lua_files(&repo_root.join(rel), &mut files);
    }
    files.sort();
    assert!(
        files.len() >= 750,
        "expected full ~785-file Lua corpus, found only {}",
        files.len()
    );

    let keys = Keys {
        hash: [193, 271],
        random: 0,
    };
    let next_idx = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 12))
        .unwrap_or(4);
    let files_ref = &files;

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut failures: Vec<String> = Vec::new();
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = files_ref.get(idx) else {
                        break;
                    };
                    let source = match std::fs::read(path) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            failures.push(format!("{}: read failed: {err}", path.display()));
                            continue;
                        }
                    };
                    let parent = path.parent().unwrap_or(repo_root);
                    let chunk = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "corpus.lua".to_owned());

                    let run_with_stride = |stride: usize, fuel: u64| -> Result<bool, String> {
                        let limits = Limits::DEFAULT
                            .with_memory(64 << 20)
                            .with_fuel_per_call(fuel)
                            .with_fuel_per_tick(fuel);
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let mut lua = Lua::new(limits, keys).expect("valid limits");
                            if let Ok(loader) =
                                crate::FolderLoader::new(parent, limits.module_size as u64)
                            {
                                lua.set_loader(loader);
                            }
                            lua.set_print(Box::new(|_| {}));
                            lua.vm().gc_force_oom_collect = true;
                            lua.vm().gc_force_oom_stride = stride;
                            lua.vm().gc_charge_fuel = true;
                            lua.exec(&chunk, &source)
                        }));
                        match res {
                            Ok(Ok(_)) => Ok(false),
                            Ok(Err(crate::Error::Limit(crate::Limit::FuelPerCall))) => Ok(true),
                            Ok(Err(_)) => Ok(false),
                            Err(payload) => {
                                let msg = payload
                                    .downcast_ref::<&str>()
                                    .copied()
                                    .or_else(|| {
                                        payload.downcast_ref::<String>().map(String::as_str)
                                    })
                                    .unwrap_or("non-string panic payload");
                                Err(format!(
                                    "{} (stride={stride}): PANICKED: {msg}",
                                    path.display()
                                ))
                            }
                        }
                    };

                    // Stage 1: hit EVERY OOM-retry site (stride=1) up to 4M fuel (completes all fast/medium files).
                    match run_with_stride(1, 4_000_000) {
                        Err(msg) => failures.push(msg),
                        Ok(hit_fuel) if hit_fuel => {
                            // Stage 2: slow benchmark/stress file — sweep deeper with stride=97 so later phases execute too.
                            if let Err(msg) = run_with_stride(97, 25_000_000) {
                                failures.push(msg);
                            }
                        }
                        Ok(_) => {}
                    }
                }
                failures
            }));
        }
        let mut all_failures = Vec::new();
        for handle in handles {
            all_failures.extend(handle.join().expect("worker thread panicked"));
        }
        assert!(
            all_failures.is_empty(),
            "forced OOM collection panicked on {} of {} corpus files:\n{}",
            all_failures.len(),
            files.len(),
            all_failures.join("\n")
        );
    });
}
