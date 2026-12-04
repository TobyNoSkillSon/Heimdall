use std::{env, path::PathBuf, process::Command};
fn main() {
    // `quoted_voices`: this tree has the quoted-voice code and this is not the public edition. A public export deletes
    // the file (`scripts/check_public_split.py`); a plain build of that tree then compiles without it.
    println!("cargo:rustc-check-cfg=cfg(quoted_voices)");
    if std::path::Path::new("src/quoted_voices.rs").is_file() {
        println!("cargo:rerun-if-changed=src/quoted_voices.rs");
        if std::env::var_os("CARGO_FEATURE_PUBLIC").is_none() {
            println!("cargo:rustc-cfg=quoted_voices");
        }
    } else {
        // The folder: a file put back is noticed.
        println!("cargo:rerun-if-changed=src");
    }
    println!("cargo:rerun-if-changed=src/pointwise.metal");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let air = out.join("pointwise.air");
    let lib = out.join("pointwise.metallib");
    for args in [
        vec![
            "-sdk",
            "macosx",
            "metal",
            "-std=metal4.0",
            "-fno-fast-math",
            "-c",
            "src/pointwise.metal",
            "-o",
            air.to_str().unwrap(),
        ],
        vec![
            "-sdk",
            "macosx",
            "metallib",
            air.to_str().unwrap(),
            "-o",
            lib.to_str().unwrap(),
        ],
    ] {
        assert!(
            Command::new("xcrun").args(args).status().unwrap().success(),
            "Metal shader compilation failed"
        );
    }
}
