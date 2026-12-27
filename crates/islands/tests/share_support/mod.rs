#![allow(dead_code)]
//! Shared temporary fixture directory and data-URI helper for `share.rs` and `share_selfcontained.rs`.
use std::path::PathBuf;
use islands::model::share::base64;

pub struct Dir(pub PathBuf);
impl Dir {
    pub fn new(prefix: &str, tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("{prefix}-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d.canonicalize().unwrap())
    }
    pub fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let u = self.0.join(name);
        std::fs::create_dir_all(u.parent().unwrap()).unwrap();
        std::fs::write(&u, data).unwrap();
        u
    }
}
impl Drop for Dir {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

pub fn data_uri(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64(bytes))
}
