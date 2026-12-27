//! Setup's only knowledge of T3's evolving project and thread protocol.
use crate::Client;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::Path;

pub trait SetupOrchestrator {
    fn diagnose(
        &self,
        root: &Path,
        instance: &str,
        model: &str,
    ) -> impl std::future::Future<Output = Result<(String, Option<String>)>> + Send;
    fn answer(
        &self,
        thread: &str,
    ) -> impl std::future::Future<Output = Result<Option<String>>> + Send;
}

impl SetupOrchestrator for Client {
    async fn diagnose(
        &self,
        root: &Path,
        instance: &str,
        model: &str,
    ) -> Result<(String, Option<String>)> {
        // Setup uses the exact relay account and model selected from the current catalog.
        let page = self.call("t3_project_list", json!({"limit":100})).await?;
        let root = root.to_str().context("Unsupported setup path")?;
        let existing = page["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["workspaceRoot"] == root)
            .and_then(|p| p["id"].as_str().or(p["projectId"].as_str()));
        let project = match existing {
            Some(id) => id.to_owned(),
            None => {
                let v = self.call("t3_project_create",json!({"workspaceRoot":root,"title":"Heimdall Setup","createWorkspaceRootIfMissing":true})).await?;
                let project = [
                    &v["projectId"],
                    &v["id"],
                    &v["project"]["id"],
                    &v["project"]["projectId"],
                ]
                .into_iter()
                .find_map(Value::as_str)
                .context("No setup project")?
                .to_owned();
                project
            }
        };
        let r = self.call("t3_thread_launch",json!({
            "projectId":project,"title":"Heimdall Setup","workspaceStrategy":{"type":"root"},
            "runtimeMode":"approval-required","modelSelection":{"instanceId":instance,"model":model},
            "message":"T3 Code can list models but Heimdall Setup cannot verify its MCP entry for the main agent. Give two short repair steps for this provider. Advice only. Do not use tools, inspect files, make changes or ask for secrets."
        })).await?;
        Ok((
            r["threadId"]
                .as_str()
                .context("No diagnostic thread")?
                .to_owned(),
            crate::threads::app_link(&r),
        ))
    }
    async fn answer(&self, thread: &str) -> Result<Option<String>> {
        let v = self
            .call(
                "t3_thread_read",
                json!({"threadId":thread,"view":"messages","limit":10,"maxCharsPerItem":1200}),
            )
            .await?;
        Ok(v["items"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|i| i["type"] == "assistant_message")
            .and_then(|i| i["text"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned))
    }
}
