#![allow(dead_code)]
//! Shared fake-T3 store, runtime, and OAuth helpers for `orchestrator.rs` and `t3.rs`.
use anyhow::Result;
use axum::Json;
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path, sync::Mutex};
use t3::{client::Credential, CredentialStore};

#[derive(Default)]
pub struct Store(pub Mutex<Option<Credential>>);
impl CredentialStore for Store {
    fn load(&self) -> Result<Option<Credential>> { Ok(self.0.lock().unwrap().clone()) }
    fn save(&self, c: &Credential) -> Result<()> { *self.0.lock().unwrap() = Some(c.clone()); Ok(()) }
}

pub fn credential(token: &str) -> Credential {
    Credential { token: token.into(), expires_ms: agent::now_ms() + 30 * 24 * 60 * 60 * 1000, environment: "env".into(), revoked: false }
}

pub fn write_runtime(path: &Path, origin: &str) {
    let port = origin.rsplit(':').next().unwrap().parse::<u16>().unwrap();
    std::fs::write(path, json!({"port": port}).to_string()).unwrap();
}

pub fn oauth_metadata(origin: &str, auth: &str, token: &str, register: &str) -> Json<Value> {
    Json(json!({"issuer":origin,"authorization_endpoint":format!("{origin}{auth}"),"token_endpoint":format!("{origin}{token}"),"registration_endpoint":format!("{origin}{register}")}))
}

pub fn register_response(v: &Value) -> Json<Value> {
    assert_eq!(v["client_name"], t3::client::CLIENT_NAME);
    Json(json!({"client_id":"client"}))
}

pub fn assert_pkce_code(v: &HashMap<String, String>) {
    assert_eq!(v["code"], "auth-code");
    assert!(v["code_verifier"].len() >= 43);
}

pub fn bearer_token(access_token: &str) -> Json<Value> {
    Json(json!({"access_token":access_token,"token_type":"Bearer","expires_in":30*24*60*60}))
}
