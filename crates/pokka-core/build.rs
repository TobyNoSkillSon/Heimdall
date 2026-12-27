use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src/metal_backend/linear.metal");
    println!("cargo:rerun-if-changed=src/metal_backend/transformer.metal");
    println!("cargo:rerun-if-changed=src/metal_backend/flow.metal");
    println!("cargo:rerun-if-changed=src/metal_backend/vocos.metal");
    println!("cargo:rerun-if-changed=src/metal_backend/nax.metal");
    println!("cargo:rerun-if-changed=src/metal_backend/mimi.metal");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os != "macos" || target_arch != "aarch64" {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let src_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("src/metal_backend");

    // 1. Precompile Tier 2 (M1-M4 compatible MSL 2.4) combined shader library.
    let mut tier2_src = String::new();
    for name in ["linear.metal", "transformer.metal", "flow.metal", "vocos.metal"] {
        tier2_src.push_str(&fs::read_to_string(src_dir.join(name)).expect("read metal src"));
        tier2_src.push('\n');
    }
    let tier2_metal = out_dir.join("pokka_tier2.metal");
    let tier2_air = out_dir.join("pokka_tier2.air");
    let tier2_lib = out_dir.join("pokka_tier2.metallib");
    fs::write(&tier2_metal, &tier2_src).expect("write tier2.metal");

    compile_metallib(&tier2_metal, &tier2_air, &tier2_lib, "macos-metal2.4");

    // 2. Precompile Tier 1 (M5+ / Apple10 Metal 4.0 NAX) shader library.
    let nax_metal = src_dir.join("nax.metal");
    let nax_air = out_dir.join("pokka_tier1_nax.air");
    let nax_lib = out_dir.join("pokka_tier1_nax.metallib");
    compile_metallib(&nax_metal, &nax_air, &nax_lib, "metal4.0");
}

fn compile_metallib(src: &PathBuf, air: &PathBuf, lib: &PathBuf, std_ver: &str) {
    let status = Command::new("xcrun")
        .args([
            "--sdk",
            "macosx",
            "metal",
            &format!("-std={std_ver}"),
            "-O3",
            "-c",
        ])
        .arg(src)
        .arg("-o")
        .arg(air)
        .status()
        .expect("failed to invoke xcrun metal");
    assert!(
        status.success(),
        "xcrun metal failed for {} (std={})",
        src.display(),
        std_ver
    );

    let status = Command::new("xcrun")
        .args(["--sdk", "macosx", "metallib"])
        .arg(air)
        .arg("-o")
        .arg(lib)
        .status()
        .expect("failed to invoke xcrun metallib");
    assert!(
        status.success(),
        "xcrun metallib failed for {}",
        lib.display()
    );
}
