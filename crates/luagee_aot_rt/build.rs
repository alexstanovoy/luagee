//! Selects the per-call native stack estimate from Cargo's optimization level.
#![forbid(unsafe_code)]

fn main() {
    println!("cargo:rustc-check-cfg=cfg(luagee_opt)");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=OPT_LEVEL");
    if std::env::var("OPT_LEVEL").is_ok_and(|level| level != "0") {
        println!("cargo:rustc-cfg=luagee_opt");
    }
}
