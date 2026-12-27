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
}
