//! Build script for `luagee_capi`: compiles the strict-C89 variadic shim (`src/varargs.c`) into a
//! zero-dependency static archive linked into `rlib`, `staticlib`, and `cdylib` outputs.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn rustc_supports_naked_asm() -> bool {
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let Ok(output) = Command::new(rustc).arg("--version").output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    // Format: `rustc 1.88.0 (...)`
    let Some(ver) = text.split_whitespace().nth(1) else {
        return false;
    };
    let mut parts = ver.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts
        .next()
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (major, minor) >= (1, 88)
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(luagee_naked_varargs)");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let src = manifest_dir.join("src/varargs.c");
    let include_dir = manifest_dir.join("include");
    let obj = out_dir.join("varargs.o");
    let lib = out_dir.join("libluagee_capi_varargs.a");

    println!("cargo:rerun-if-changed={}", src.display());
    println!(
        "cargo:rerun-if-changed={}",
        include_dir.join("lua.h").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        include_dir.join("lauxlib.h").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        include_dir.join("luaconf.h").display()
    );
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=AR");
    println!("cargo:rerun-if-env-changed=CFLAGS");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    let use_naked = rustc_supports_naked_asm()
        && matches!(
            target_arch.as_str(),
            "x86_64" | "x86" | "aarch64" | "arm" | "riscv64"
        );
    if use_naked {
        println!("cargo:rustc-cfg=luagee_naked_varargs");
    }

    if target_env == "msvc" {
        let cc = env::var("CC").unwrap_or_else(|_| "cl.exe".to_owned());
        let mut cmd = Command::new(&cc);
        cmd.args(["/nologo", "/O2", "/W4", "/WX", "/EHs", "/c"]);
        if use_naked {
            cmd.arg("/DLUAGEE_VARARGS_INTERNAL=1");
        }
        cmd.arg(format!("/I{}", include_dir.display()))
            .arg(format!("/Fo{}", obj.display()))
            .arg(&src);
        let status = cmd
            .status()
            .unwrap_or_else(|e| panic!("failed to invoke C compiler `{cc}`: {e}"));
        assert!(status.success(), "`{cc}` failed compiling src/varargs.c");

        let lib_exe = env::var("AR").unwrap_or_else(|_| "lib.exe".to_owned());
        let status = Command::new(&lib_exe)
            .arg("/nologo")
            .arg(format!(
                "/OUT:{}",
                out_dir.join("luagee_capi_varargs.lib").display()
            ))
            .arg(&obj)
            .status()
            .unwrap_or_else(|e| panic!("failed to invoke `{lib_exe}`: {e}"));
        assert!(status.success(), "`{lib_exe}` failed archiving varargs.o");
    } else {
        let cc = env::var("CC").unwrap_or_else(|_| "cc".to_owned());
        let mut cmd = Command::new(&cc);
        cmd.args([
            "-std=c89",
            "-pedantic",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fPIC",
            "-fexceptions",
            "-O2",
            "-c",
        ]);
        if use_naked {
            cmd.arg("-DLUAGEE_VARARGS_INTERNAL=1");
        }
        cmd.arg("-I").arg(&include_dir);
        cmd.arg(&src);
        cmd.arg("-o").arg(&obj);
        let status = cmd
            .status()
            .unwrap_or_else(|e| panic!("failed to invoke C compiler `{cc}`: {e}"));
        assert!(status.success(), "`{cc}` failed compiling src/varargs.c");

        let ar = env::var("AR").unwrap_or_else(|_| "ar".to_owned());
        let status = Command::new(&ar)
            .args(["crs"])
            .arg(&lib)
            .arg(&obj)
            .status()
            .unwrap_or_else(|e| panic!("failed to invoke archiver `{ar}`: {e}"));
        assert!(status.success(), "`{ar}` failed archiving varargs.o");
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=luagee_capi_varargs");

    // On Rust < 1.88 (without naked tail-call wrappers), export C symbols via linker flags.
    if !use_naked {
        if target_os == "macos" || target_os == "ios" {
            for sym in ["lua_pushvfstring", "lua_pushfstring", "luaL_error"] {
                println!("cargo:rustc-cdylib-link-arg=-Wl,-exported_symbol,_{sym}");
            }
        } else if target_os != "windows" {
            let map = out_dir.join("varargs_exports.map");
            fs::write(
                &map,
                "{\n  global:\n    lua_pushvfstring;\n    lua_pushfstring;\n    luaL_error;\n};\n",
            )
            .expect("write varargs_exports.map");
            println!(
                "cargo:rustc-cdylib-link-arg=-Wl,--version-script={}",
                map.display()
            );
        }
    }
}
