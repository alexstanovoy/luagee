use std::io::Write as _;
use std::path::PathBuf;
use std::process;

use moonseed::{
    compile, Config, Journal, Libraries, ModuleResolver, Resolved, ResolverPolicy, Runtime,
    StepOutcome,
};

struct DirResolver {
    base_dir: PathBuf,
}

impl ModuleResolver for DirResolver {
    fn resolve(&self, name: &[u8]) -> Resolved {
        let Ok(name_str) = std::str::from_utf8(name) else {
            return Resolved::NotFound(b"invalid utf-8 module name".to_vec());
        };
        let rel = name_str.replace('.', "/");
        let file = self.base_dir.join(format!("{rel}.lua"));
        match std::fs::read(&file) {
            Ok(bytes) => Resolved::Source(bytes),
            Err(e) => Resolved::NotFound(format!("module '{name_str}' not found: {e}").into_bytes()),
        }
    }
}

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: moonseed_runner <script.lua>");
        process::exit(2);
    };
    let path = PathBuf::from(arg);
    let source = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("moonseed_runner: read {}: {e}", path.display());
        process::exit(1);
    });
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();

    let mut config = Config::default();
    config.fuel_limit = Some(1 << 40);
    config.max_logical_heap = 512 << 20;
    config.max_objects = u32::MAX / 2;
    config.max_string_bytes = 256 << 20;

    let mut rt = Runtime::builder()
        .config(config)
        .libraries(
            Libraries::BASE
                | Libraries::COROUTINE
                | Libraries::MATH
                | Libraries::PACKAGE
                | Libraries::STRING
                | Libraries::TABLE
                | Libraries::UTF8,
        )
        .module_resolver(ResolverPolicy::Pure, DirResolver { base_dir })
        .output(|bytes| {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(bytes);
        })
        .build()
        .unwrap_or_else(|e| {
            eprintln!("moonseed init: {e}");
            process::exit(1);
        });

    let chunk = compile(&source).unwrap_or_else(|e| {
        eprintln!("moonseed compile: {e}");
        process::exit(1);
    });
    rt.load_main(&chunk).unwrap_or_else(|e| {
        eprintln!("moonseed load: {e}");
        process::exit(1);
    });
    let mut journal = Journal::new();
    loop {
        match rt.run(10_000_000, &mut journal) {
            Ok(StepOutcome::Completed) => break,
            Ok(StepOutcome::Paused(_)) => continue,
            Ok(other) => {
                eprintln!("moonseed unexpected outcome: {other:?}");
                process::exit(1);
            }
            Err(e) => {
                eprintln!("moonseed: {e:?}");
                process::exit(1);
            }
        }
    }
    let _ = std::io::stdout().flush();
}
