use std::{env, path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=src/metal/ops.metal");
    println!("cargo:rerun-if-changed=src/metal/vella_formats27.metal");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let source = out.join("listen.metal");
    let combined = format!("{}\n{}", std::fs::read_to_string("src/metal/vella_formats27.metal").unwrap(), std::fs::read_to_string("src/metal/ops.metal").unwrap());
    std::fs::write(&source, &combined).unwrap();
    let air = out.join("listen.air");
    let lib = out.join("listen.metallib");
    println!("cargo:rerun-if-env-changed=HEIMDALL_PREBUILT_LISTEN_METALLIB");
    if let Ok(prebuilt) = env::var("HEIMDALL_PREBUILT_LISTEN_METALLIB") {
        let prebuilt_path = PathBuf::from(&prebuilt);
        let prebuilt_src = prebuilt_path.with_file_name("listen.metal");
        assert!(
            prebuilt_path.is_file()
                && prebuilt_src.is_file()
                && std::fs::read_to_string(&prebuilt_src).ok().as_deref() == Some(combined.as_str()),
            "HEIMDALL_PREBUILT_LISTEN_METALLIB does not match current listen.metal source"
        );
        std::fs::copy(&prebuilt_path, &lib).expect("copy prebuilt listen.metallib");
        return;
    }
    for args in [
        vec![
            "-sdk",
            "macosx",
            "metal",
            "-std=metal4.0",
            "-fno-fast-math",
            "-c",
            source.to_str().unwrap(),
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
