//! Drawing mode and pointing, the app's side (the UI is `ui::drawing`).
//!
//! - Drawing mode's Send captures through Heimdall's own Screen Recording path (`install_grabber`; no new
//!   permission) and the marked PNG comes back as `UiAction::DrawingSent`, which the pipeline attaches to Toby's
//!   pending utterance (`Pipeline::attach_marked`): it never wakes the agent, the decider is never told, and the image
//!   goes with the turn only when the decider sends it ("decider doesn't need to know … when he decides
//!   to send it to the agent, then only then the images are actually attached").
//! - While the overlay is up, a take-a-look screenshot of that display gets his current strokes (`mark_shots`); the
//!   overlay itself is excluded from every capture by title.
//! - The agent's tools: `point` (display-only marks), `look` (bring an app forward, return the screen as an image)
//!   and `drawing_mode` (open or close the overlay). No voice command opens it.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::bridge::Tools;

/// Main-thread work for a tool call: the UI's queue, with a bound so a stopped UI never hangs the agent.
fn on_main<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    ui::Ui::handle().on_main(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(3)).context("UI_UNAVAILABLE: the UI did not answer; try again")
}

/// How drawing mode's Send captures a display: Heimdall's native full-resolution grab (its windows excluded). Seeing
/// off never captures. Errors are short: the island shows them.
pub(crate) fn install_grabber(tools: Arc<Tools>) {
    let seeing = tools.clone();
    ui::drawing::set_grabber(move |display| {
        if tools.screen_off.load(std::sync::atomic::Ordering::Acquire) {
            return Err("Seeing is off".into());
        }
        let grab = grabber(&tools).ok_or_else(|| "Screenshot unavailable".to_string())?;
        match grab(display) {
            Ok(frame) => Ok((frame.width, frame.height, frame.rgb.to_vec())),
            Err(e) => {
                eprintln!("Drawing mode: capture failed: {e:#}");
                Err("Screenshot unavailable".into())
            }
        }
    });
    // The still drawing mode holds under its overlay while a menu is open; Seeing off never captures, and a still
    // taken before Seeing went off is neither held nor sent.
    let still = seeing.clone();
    ui::drawing::set_still_grabber(move |display| {
        if still.screen_off.load(std::sync::atomic::Ordering::Acquire) {
            return Err("Seeing is off".into());
        }
        screen::grab_still(display).map(|s| (s.width, s.height, s.bgra)).map_err(|e| format!("{e:#}"))
    });
    ui::drawing::set_seeing(move || !seeing.screen_off.load(std::sync::atomic::Ordering::Acquire));
}

fn grabber(tools: &Tools) -> Option<screen::Grabber> {
    #[cfg(test)]
    if let Some(g) = tools.test_grabber.lock().unwrap().clone() {
        return Some(g);
    }
    let _ = tools;
    screen::native_grabber()
}

/// A take-a-look screenshot while drawing mode is up: shots of the overlay's display get Toby's current strokes,
/// rewritten in place before they are archived and attached. Other displays are untouched.
pub(crate) fn mark_shots(action: &screen::Action) {
    let Some(marks) = ui::drawing::current_marks() else { return };
    for shot in action.shots.iter().filter(|s| s.display_id == marks.display) {
        let marked = std::fs::read(&shot.path).map_err(|e| e.to_string()).and_then(|png| ui::drawing::mark_png(&png, &marks));
        match marked {
            Ok(png) => {
                if let Err(e) = std::fs::write(&shot.path, png) {
                    eprintln!("Drawing mode: marked screenshot not saved: {e}");
                }
            }
            Err(e) => eprintln!("Drawing mode: strokes not composited into the screenshot: {e}"),
        }
    }
}

fn journal(tools: &Tools) -> Option<heimdall_archive::Journal> {
    let session = tools.archive_session.lock().unwrap().clone()?;
    heimdall_archive::Journal::open(&session).ok()
}

/// `point`: the marks on the screen, one line back (or the first mistake, for the model to fix).
pub(crate) fn point(tools: &Tools, args: &Value, permit: &agent::delivery::DeliveryPermit) -> Result<String> {
    permit.check()?;
    let spec = args["spec"].as_str().context("spec required")?.to_owned();
    let shown = spec.clone();
    let result = on_main(move || ui::drawing::point(&shown))?;
    if let Some(j) = journal(tools) {
        let _ = j.event("agent_point", "agent", &[], capture::host_now_ns(), json!({"spec":spec,"result":result.as_ref().map_or_else(|e| e.clone(), |l| l.clone()),"ok":result.is_ok()}));
    }
    result.map_err(|e| anyhow::anyhow!("INVALID_ARGUMENT: {e}"))
}

/// `drawing_mode`: opens or closes Toby's drawing overlay.
pub(crate) fn drawing_mode(tools: &Tools, args: &Value, permit: &agent::delivery::DeliveryPermit) -> Result<String> {
    permit.check()?;
    let open = args["open"].as_bool().context("open required")?;
    let line = if open {
        on_main(ui::drawing::open)?.map_err(|e| anyhow::anyhow!("DRAWING_UNAVAILABLE: {e}"))?
    } else {
        match on_main(ui::drawing::close)? {
            Ok(true) => "Drawing mode closed; the strokes were discarded.".into(),
            Ok(false) => "Drawing mode was not open.".into(),
            Err(e) => anyhow::bail!("DRAWING_UNAVAILABLE: {e}"),
        }
    };
    if let Some(j) = journal(tools) {
        let _ = j.event("agent_drawing_mode", "agent", &[], capture::host_now_ns(), json!({"open":open,"result":line}));
    }
    Ok(line)
}

/// `look`: brings `app` forward (waiting for macOS's Space change, not a fixed delay), captures the display under the
/// pointer and returns it at its point size (a quarter of a Retina capture's pixels: what the agent reads) as image
/// content, with the `size` line `point` needs. Toby's strokes are on it while drawing mode is up.
pub(crate) async fn look(tools: &Tools, app: Option<&str>, permit: &agent::delivery::DeliveryPermit) -> Result<Value> {
    permit.check()?;
    // Seeing off is an error that says so (bug notes 2026-11-10T15-35-42, 2026-11-10T17-55-57), never a success.
    if tools.screen_off.load(std::sync::atomic::Ordering::Acquire) {
        anyhow::bail!("{}", tools.seeing_off_error());
    }
    let grab = grabber(tools).context("CAPTURE_UNAVAILABLE: this build has no native screen capture")?;
    #[cfg(test)]
    let blocker = tools.test_blocker.lock().unwrap().clone();
    #[cfg(not(test))]
    let blocker = screen::capture_blocker();
    // Known blockers answer at once, with why: no grab is tried behind a revoked permission or a locked Mac.
    if let Some(why) = blocker {
        anyhow::bail!("CAPTURE_UNAVAILABLE: no screenshot was taken because {why}");
    }
    let app = app.map(str::to_owned);
    let work = permit.clone();
    let (png, w, h, index, switched, display_id, frame_ns, span) = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, u32, u32, usize, Option<Duration>, u32, u64, Option<(u64,u64)>)> {
        let switched = match &app {
            Some(app) => Some(ui::drawing::bring_forward(app).map_err(|e| anyhow::anyhow!("APP_UNAVAILABLE: {e}"))?),
            None => None,
        };
        work.check()?;
        let display = ui::drawing::pointer_display().context("no display")?;
        // One quiet retry: a one-shot ScreenCaptureKit grab can fail once (a display or Space change in flight). It
        // does not use the recording stream, so a stalled stream never blocks `look`.
        // The one-shot grabber timestamps callback receipt, unlike the
        // stream. Bound only the successful request, before conversion.
        let mut started = (capture::host_now_ns(), heimdall_archive::wall_ns());
        let frame = match grab(display.id) {
            Ok(frame) => frame,
            Err(first) => {
                eprintln!("look: screen grab failed, retrying once: {first:#}");
                std::thread::sleep(LOOK_RETRY);
                work.check()?;
                started = (capture::host_now_ns(), heimdall_archive::wall_ns());
                grab(display.id).map_err(|e| anyhow::anyhow!("CAPTURE_UNAVAILABLE: the screen grab failed twice: {e:#}"))?
            }
        };
        let span = live_grab_span(started, frame.host_time_ns, capture::host_now_ns());
        let rgb: std::borrow::Cow<'_, [u8]> =
            if let Some(marks) = ui::drawing::current_marks().filter(|m| m.display == display.id) {
                std::borrow::Cow::Owned(
                    ui::drawing::composite_rgb(
                        &*frame.rgb,
                        frame.width,
                        frame.height,
                        marks.view,
                        &marks.strokes,
                    )
                    .map_err(anyhow::Error::msg)?,
                )
            } else {
                std::borrow::Cow::Borrowed(&*frame.rgb)
            };
        let (w, h) = (display.width.round().max(1.0) as u32, display.height.round().max(1.0) as u32);
        let small: std::borrow::Cow<'_, [u8]> = if frame.width == w && frame.height == h {
            rgb
        } else {
            std::borrow::Cow::Owned(
                ui::drawing::resize_rgb(rgb.as_ref(), frame.width, frame.height, (w, h))
                    .map_err(anyhow::Error::msg)?,
            )
        };
        let png = ui::drawing::encode_png(w, h, small.as_ref()).map_err(anyhow::Error::msg)?;
        Ok((png, w, h, display.index, switched, display.id, frame.host_time_ns, span))
    })
    .await??;
    permit.check()?;
    if tools.screen_off.load(std::sync::atomic::Ordering::Acquire) {
        anyhow::bail!("{}", tools.seeing_off_error());
    }
    // Camera and gaze (personal edition, night 1120): the attention ring where Toby was looking; none without gaze.
    #[cfg(all(feature = "camera", not(feature = "public")))]
    let (png, attention) = match tools.archive_session.lock().unwrap().clone().map(|s| crate::archive::store_root(&s)).and_then(|root| crate::gaze_tools::mark_screenshot(&root, display_id, frame_ns, &png)) {
        Some((marked, a)) => (marked, Some(a)),
        None => (png, None),
    };
    #[cfg(not(all(feature = "camera", not(feature = "public"))))]
    let (attention, _) = (None::<Value>, (display_id, frame_ns));
    if let Some(j) = journal(tools) {
        if let Ok(id) = j.image(&png, "image/png") {
            let mut payload = json!({"image_id":id,"display":index,"width":w,"height":h,"switched_ms":switched.map(|d| d.as_millis() as u64)});
            if let Some(a) = attention { payload["attention"] = a; }
            let _ = j.event("agent_look", "agent", &[], frame_ns, payload);
        }
    }
    let block = crate::bridge::context_attachment(png)?.block()?;
    let mut line = format!("Display {index}: size {w} {h}");
    if let Some(d) = switched {
        line.push_str(&format!(" (switched in {} ms)", d.as_millis()));
    }
    Ok(timed_look_result(&block, &line, span))
}

fn live_grab_span((start, wall): (u64, u64), callback: u64, now: u64) -> Option<(u64, u64)> {
    if callback > now || wall == 0 { return None }
    Some((wall, wall.checked_add(callback.checked_sub(start)?)?.checked_add(1)?))
}

fn timed_look_result(block: &Value, line: &str, span: Option<(u64,u64)>) -> Value {
    use heimdall_emergency::relay_images::{CAPTURE, END};
    let mut result = look_result(block, line);
    if let Some((a,b)) = span {
        result["content"][0]["_meta"] = json!({(CAPTURE):a.to_string(), (END):b.to_string()});
    }
    result
}

#[test]
fn live_grab_span_follows_only_the_successful_request_into_relay_cleanup() {
    use heimdall_emergency::relay_images::{capture, forget, publish};
    let dir = tempfile::tempdir().unwrap();
    let span = live_grab_span((90, 1000), 120, 600);
    let response = timed_look_result(&json!({"source":{"data":"AQID","media_type":"image/png"}}), "test", span);
    let stamp = capture("look", &response["content"][0]);
    assert_eq!(stamp, Some((1000,1031)));
    let copy = publish(dir.path(), "cli-live.png", &[1,2,3], stamp).unwrap().unwrap();
    assert_eq!(forget(dir.path(), 1031, 2000, false).unwrap().matched, 0);
    assert!(copy.exists());
    assert_eq!(forget(dir.path(), 1030, 1031, false).unwrap().matched, 1);
    assert!(!copy.exists());
    assert!(publish(dir.path(), "cli-late.png", &[1,2,3], stamp).unwrap().is_none());
    assert_eq!(live_grab_span((90, 1000), 89, 600), None);
    assert_eq!(live_grab_span((90, 1000), 601, 600), None);
}
/// The pause before `look`'s one retry of a failed grab.
const LOOK_RETRY: Duration = Duration::from_millis(250);

/// The `look` result: the screenshot as the agent receives it, labelled with the type its bytes are. 20 Oct 19:20:
/// the label was always PNG while a busy screen (the YouTube home page) went as JPEG, and the provider refused every
/// request after it.
pub(crate) fn look_result(block: &Value, line: &str) -> Value {
    json!({"content":[
        {"type":"image","data":block["source"]["data"],"mimeType":block["source"]["media_type"]},
        {"type":"text","text":line}
    ]})
}

impl crate::pipeline::Pipeline {
    /// Drawing mode's Send: archived, then attached to Toby's pending utterance. Never a wake, never decider
    /// context; the next dispatch through the current conversation takes it (`dispatch_pending`).
    pub(crate) fn attach_marked(&mut self, shot: ui::drawing::MarkedShot) -> Result<()> {
        let kind = ui::CommandKind::Screenshot;
        if !self.attachment_room() {
            self.island(ui::CommandCue::Failed { id: None, kind, reason: "Too many screenshots waiting".into() });
            return Ok(());
        }
        let id = self.evidence().image(&shot.png, "image/png")?;
        self.evidence().event(
            "marked_screenshot",
            "drawing",
            &[],
            capture::host_now_ns(),
            json!({"image_id":id,"display_id":shot.display,"width":shot.width,"height":shot.height,"strokes":shot.strokes,"attached":"pending_utterance"}),
        )?;
        self.attach_pending(crate::bridge::context_attachment(shot.png)?);
        Ok(())
    }
}
