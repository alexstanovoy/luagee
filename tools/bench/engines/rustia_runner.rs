use std::path::PathBuf;
use std::process;
use std::sync::Arc;

use rustia::{ModuleSource, RustiaBuilder, ServiceModuleResolver};

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: rustia_runner <script.lua>");
        process::exit(2);
    };
    let path = PathBuf::from(arg);
    let source = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        eprintln!("rustia_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = Arc::new(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf(),
    );
    let resolver_dir = Arc::clone(&base_dir);
    let resolver = ServiceModuleResolver::from_fn(move |requested, _referrer| {
        let rel = requested.replace('.', "/");
        let file = resolver_dir.join(format!("{rel}.lua"));
        let src = std::fs::read_to_string(&file).map_err(|e| {
            rustia::Error::embed(format!("module '{requested}' not found: {e}"))
        })?;
        Ok(ModuleSource::with_source_name(
            requested.to_owned(),
            format!("{rel}.lua"),
            src,
        ))
    });

    let mut vm = RustiaBuilder::deterministic()
        .fuel(1u64 << 40)
        .memory_limit_bytes(512 << 20)
        .module_resolver(resolver)
        .stdout(|text| {
            print!("{text}");
        })
        .build()
        .unwrap_or_else(|e| {
            eprintln!("rustia init: {e}");
            process::exit(1);
        });

    if let Err(e) = vm
        .load(&source)
        .source_name(path.to_string_lossy().as_ref())
        .exec()
    {
        eprintln!("rustia: {e}");
        process::exit(1);
    }
}
