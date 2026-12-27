//! The public model store owns activation. Neither a status read nor a search asks for network access.
use crate::model_store::{self, State, EMBEDDING};
use anyhow::{bail, ensure, Context, Result};
use heimdall_archive::embed_v2;
use std::path::Path;

pub(crate) const KEYWORD_ONLY: &str = "Keyword search only";

pub(crate) fn available() -> bool {
    !crate::edition::PUBLIC || model_store::global().is_some_and(|d| d.ready(EMBEDDING))
}

const REQUEST: &str = "history.requested";
pub(super) fn requested(root: &Path) -> bool {
    embed_v2::files_dir(root).join(REQUEST).is_file()
}

// Two approved callers may request the same migration. Neither owns the worker.
fn request_history(root: &Path) -> Result<()> {
    let dir = embed_v2::files_dir(root);
    std::fs::create_dir_all(&dir)?;
    match std::fs::File::create_new(dir.join(REQUEST)) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && requested(root) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn archive_command(root: &Path, cmd: &str) -> Result<String> {
    ensure!(
        crate::edition::PUBLIC,
        "This download belongs to the public edition"
    );
    let d = model_store::global().context("Keyword search only. Model storage unavailable")?;
    match cmd {
        "enable" if !d.ready(EMBEDDING) => d.want(&[EMBEDDING.into()]),
        "backfill" => {
            ensure!(
                d.ready(EMBEDDING),
                "Keyword search only. Enable EmbeddingGemma 2 first"
            );
            ensure!(
                super::current_v2().1.is_null(),
                "A custom archive indexing plan is active"
            );
            // Durable intent only. The existing worker owns all projection, scheduling and inference.
            request_history(root)?;
        }
        "status" | "enable" => {}
        _ => bail!("NOT_CHANGED: use enable or backfill"),
    }
    if !d.ready(EMBEDDING) {
        let detail = match d.rows().into_iter().find(|r| r.id == EMBEDDING) {
            Some(r) => match r.state {
                State::Failed(reason) => {
                    format!("Download failed ({reason}). Retry with enable when online")
                }
                State::Downloading | State::Waiting => format!(
                    "Downloading EmbeddingGemma 2, {} of {} bytes",
                    r.done, r.total
                ),
                State::Done => "Files missing. Retry with enable".into(),
            },
            None => "Optional EmbeddingGemma 2 needs a 1.53 GB download".into(),
        };
        return Ok(format!("{KEYWORD_ONLY}. {detail}"));
    }
    let history = if requested(root) {
        progress(
            &embed_v2::state::read_status(root)["steps"],
            heimdall_archive::wall_ns(),
        )
    } else {
        "Use backfill to include earlier recordings".into()
    };
    Ok(format!("EmbeddingGemma 2 enabled. {history}"))
}

// Only extrapolate after observed progress. Never report a stale finish during a pause.
fn finish(start: u64, updated: u64, now: u64, done: u64, left: u64) -> Option<u64> {
    if done == 0
        || left == 0
        || start == 0
        || updated <= start
        || updated > now
        || now.saturating_sub(updated) > 120_000_000_000
    {
        return None;
    }
    let remaining = (updated - start) as u128 * left as u128 / done as u128;
    let end = updated.checked_add(u64::try_from(remaining).ok()?)?;
    (end > now).then_some(end)
}

fn progress(steps: &serde_json::Value, now: u64) -> String {
    for name in ["project", "backfill"] {
        let step = &steps[name];
        let stats = &step["stats"];
        let count = |key: &str| stats[key].as_u64().unwrap_or(0);
        let state = step["state"].as_str().unwrap_or("queued");
        match state {
            "failed" | "refused" => {
                return format!(
                    "{name} {state}. {}",
                    step["error"].as_str().unwrap_or("Check the archive")
                )
            }
            "done" if name == "project" => continue,
            "queued" => return format!("Archive {name} queued"),
            _ => {}
        }
        if name == "project" {
            return format!("Preparing history ({state}). {} lines, {} spans, {} chunks. Estimating finish after preparation",
                count("lines"), count("spans"), count("chunks"));
        }
        // An initial or interrupted slice may have published no queue gauge yet.
        let Some(left) = stats["queued_left"].as_u64() else {
            return format!("Backfill {state}. Queue size unavailable");
        };
        let done = count("initial_queue").saturating_sub(left);
        let mut line = format!(
            "Backfill {state}. {done} processed, {left} remaining, {} retired, {} skipped",
            count("retired"),
            count("skipped")
        );
        if state == "running" {
            let time = finish(
                step["started_wall_ns"].as_u64().unwrap_or(0),
                step["updated_wall_ns"].as_u64().unwrap_or(0),
                now,
                done,
                left,
            )
            .and_then(|ns| {
                chrono::DateTime::<chrono::Utc>::from_timestamp((ns / 1_000_000_000) as i64, 0)
            });
            match time {
                Some(t) => line.push_str(&format!(
                    ". Estimated finish {}",
                    t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M %Z")
                )),
                None => line.push_str(". Waiting for a current rate"),
            }
        }
        return line;
    }
    "Archive backfill queued".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn simultaneous_history_requests_share_one_marker_but_do_not_hide_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    request_history(root).unwrap();
                });
            }
        });
        assert!(requested(root));
        let blocked = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(embed_v2::files_dir(blocked.path()).join(REQUEST)).unwrap();
        assert!(request_history(blocked.path()).is_err());
    }

    #[test]
    fn incomplete_counts_and_future_samples_do_not_claim_progress() {
        let steps = serde_json::json!({"project":{"state":"done"},
            "backfill":{"state":"running","stats":{"initial_queue":100}}});
        let text = progress(&steps, 0);
        assert!(text.contains("unavailable") && !text.contains("processed"));
        assert_eq!(finish(10, 30, 29, 2, 8), None);
    }

    #[test]
    fn estimate_requires_fresh_progress() {
        assert_eq!(finish(10, 30, 30, 2, 8), Some(110));
        assert_eq!(finish(10, 30, 30, 0, 8), None);
        assert_eq!(finish(10, 30, 130_000_000_000, 2, 8), None);
        assert_eq!(finish(10, 30, 30, 2, 0), None);
        assert_eq!(finish(1, u64::MAX, u64::MAX, 1, 2), None);
    }
    #[test]
    fn history_needs_a_request_and_reports_the_current_phase() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!requested(dir.path()));
        let mut steps = serde_json::json!({"project":{"state":"running","stats":{"lines":13}}});
        assert!(progress(&steps, 0).contains("13 lines"));
        steps["project"]["state"] = "done".into();
        assert!(progress(&steps, 0).contains("backfill queued"));
        steps["backfill"] = serde_json::json!({"state":"running","started_wall_ns":1000000000u64,"updated_wall_ns":11000000000u64,"stats":{"initial_queue":100,"queued_left":75}});
        let line = progress(&steps, 11000000000);
        assert!(line.contains("25 processed, 75 remaining") && line.contains("Estimated finish"));
        steps["backfill"]["state"] = "waiting".into();
        assert!(!progress(&steps, 11000000000).contains("Estimated finish"));
        steps["backfill"]["state"] = "failed".into();
        steps["backfill"]["error"] = "worker unavailable".into();
        assert!(progress(&steps, 0).contains("worker unavailable"));
    }
}
