#![allow(dead_code)]
//! Shared local-fake scaffolding for `anthropic_lab`, `chatgpt_lab`, and `opencode_lab`.
use agent::harness::PiConfig;
use anyhow::{ensure, Context, Result};
use axum::Router;
use serde_json::{json, Value};
use std::{path::{Path, PathBuf}, sync::Arc};

pub struct Host;
#[async_trait::async_trait]
impl agent::mcp::ToolHost for Host {
    fn speak(&self, _: &str, _: &str, _: &agent::delivery::DeliveryPermit) -> Result<u64> {
        anyhow::bail!("speech unavailable in lab")
    }
}

pub struct Search(Value);
impl Search {
    pub fn lab_hit() -> Self {
        Self(json!({"hits":[{"id":"lab-1","text":"TIMELINE_LAB_RESULT"}]}))
    }
    pub fn empty() -> Self {
        Self(json!({"hits":[]}))
    }
}
#[async_trait::async_trait]
impl agent::mcp::TranscriptSearch for Search {
    async fn timeline(&self, _: Value, _: &agent::delivery::DeliveryPermit) -> Result<Value> {
        Ok(self.0.clone())
    }
}

pub struct Lab {
    pub config: PiConfig,
    pub server: agent::mcp::McpServer,
    pub gate: Arc<agent::delivery::DeliveryGate>,
}

pub fn lab_base(env_var: &str, marker: &str) -> Result<PathBuf> {
    let base = PathBuf::from(std::env::var(env_var).with_context(|| env_var.to_owned())?);
    ensure!(base.is_absolute() && base.to_string_lossy().contains(marker), "isolated lab path required");
    Ok(base)
}

pub async fn serve(app: Router) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    Ok((addr, tokio::spawn(async move { let _ = axum::serve(listener, app).await; })))
}

pub fn write_receipt(base: &Path, case: &str, mut v: Value, secrets: &[&str]) -> Result<()> {
    v["date_unix_ms"] = json!(agent::now_ms());
    let text = serde_json::to_vec_pretty(&v)?;
    let lossy = String::from_utf8_lossy(&text);
    for secret in secrets {
        ensure!(!lossy.contains(secret), "receipt must not contain the key");
    }
    agent::runtime::atomic_write(&base.join(format!("{case}-receipt.json")), &text)?;
    println!("{case}: {v}");
    Ok(())
}
