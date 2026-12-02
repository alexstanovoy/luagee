//! Run a staged external Lua script with explicit hash keys and report VM accounting.

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::Path;

use luagee::{FolderLoader, GcStress, Keys, Limits, Lua};

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [file, seed, stress] = args.as_slice() else {
        panic!("usage: external_suite FILE.lua A|B off|incremental");
    };
    let hash = match seed.as_str() {
        "A" => [0, 0],
        "B" => [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210],
        _ => panic!("expected hash seed A or B"),
    };
    let stress = match stress.as_str() {
        "off" => GcStress::Off,
        "incremental" => GcStress::Incremental,
        _ => panic!("expected off or incremental GC"),
    };
    let path = Path::new(file);
    let source = std::fs::read(path).expect("read staged script");
    let folder = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let chunk = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("script name");
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1 << 40)
        .with_fuel_per_tick(1 << 40)
        .with_memory(512 << 20);
    let mut lua = Lua::new(limits, Keys { hash, random: 0 }).expect("create interpreter");
    // Keep Lua::new's initial collection threshold in the default mode.
    if stress == GcStress::Incremental {
        lua.set_gc_stress(stress);
    }
    lua.set_loader(FolderLoader::new(folder, limits.module_size as u64).expect("staged folder"));
    lua.set_print(Box::new(|line| {
        std::io::stdout()
            .write_all(line)
            .expect("write script output");
    }));

    let before = lua.tick_fuel_left();
    let result = lua.exec(chunk, &source);
    std::io::stdout().flush().expect("flush script output");
    if let Err(error) = result {
        eprintln!("lua: {error}");
        std::process::exit(1);
    }
    eprintln!(
        "fuel={} vm_retained_bytes={}",
        before - lua.tick_fuel_left(),
        lua.memory()
    );
}
