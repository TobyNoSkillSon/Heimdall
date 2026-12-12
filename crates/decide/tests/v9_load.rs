#![cfg(target_os = "macos")]
//! Decider V9 mmBERT loads and answers through the app's path (`precision::resolve`, then `LocalDecider::load_pick` on
//! the d1v5 engine, which runs a ModernBERT folder as an encoder with heads): the wake, suggest and a screen-command
//! check on a few sentences, with the long window. A load check, not a quality score (runs/v9-small/test/report.json).
//!
//!   HEIMDALL_D1_LIBRARY=crates/decide/engine-v5/target/release/libd1v5_engine.dylib \
//!     cargo nextest run -p decide --run-ignored only v9_loads
use anyhow::Result;
use decide::precision::{self, DeciderModel, Pick, Precision};
use decide::*;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

fn models() -> PathBuf {
    std::env::var_os("HEIMDALL_DECIDE_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/decide"))
}

#[test]
#[ignore = "model: loads Decider V9 mmBERT (models/decide/d1/mmbert-heimdall-v9, 0.6 GB) on the MLX engine"]
fn v9_loads_and_answers_through_the_app_path() -> Result<()> {
    let m = models();
    let chosen = Pick::new(DeciderModel::V9, Precision::Int4);
    let resolved = precision::resolve(chosen, |p| precision::present(&m, p));
    assert_eq!(resolved.used, chosen, "V9 is on this Mac: {:?}", resolved.reason());
    let archive = tempfile::tempdir()?;
    let started = std::time::Instant::now();
    let mut d = LocalDecider::load_pick(&m, archive.path(), resolved.used)?;
    println!("decider: {} loaded in {:.1} s ({})", resolved.used.describe(), started.elapsed().as_secs_f64(), d.command_runtime());
    assert!(d.command_runtime().starts_with("d1v5-engine@") && d.command_runtime().contains("mmbert"), "{}", d.command_runtime());
    // Bug note 2026-12-07T14-58-30: the app's load runs one warm-up decision, so the first real one is warm.
    let warm = d.warm_up()?;
    println!("warm-up decision: {} ms", warm.as_millis());
    assert!(d.last_send_request().is_none(), "the warm-up leaves no request behind");
    let mut first_ms = None;
    let mut c = send::Conversation::default();
    // A long conversation first: V9 keeps about 3,500 tokens of it where V8 kept 2,000.
    for i in 0..400 {
        c.append(if i % 2 == 0 { "User" } else { "Morgan" }, &format!("line {i} about the weekend plans and the train times to Warsaw"), true);
    }
    c.sent(c.snapshot().through);
    for text in ["Okay.", "Heimdall, what's the weather in Poznań tomorrow?", "So the defaults are fine, I think.",
                 "Heimdall, otwórz proszę kalendarz.", "Yeah, I'll call you back in five minutes."] {
        c.append("Ada", text, true);
        let snapshot = c.snapshot();
        let t0 = std::time::Instant::now();
        let (fitted, p) = d.send_decision(&snapshot)?;
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        first_ms.get_or_insert(ms);
        let total: f32 = p.probabilities.values().sum();
        assert!((total - 1.0).abs() < 1e-3, "probabilities sum to {total}");
        assert!(p.input_tokens as usize <= send::WINDOW_V9 && p.input_tokens > 2000, "{} tokens", p.input_tokens);
        assert!(p.output["heads"]["decision"].is_object() && p.output["precision"] == "bf16", "{}", p.output);
        println!("{text:?} -> {} {:.2} (ack {:?}) {} tokens, {} turns dropped, {ms:.0} ms", p.choice.key(),
                 p.probabilities.get(p.choice.key()).copied().unwrap_or_default(), p.ack, p.input_tokens, fitted.dropped_turns);
        if p.choice == send::Choice::Send { c.sent(snapshot.through); }
    }
    let first_ms = first_ms.unwrap_or_default();
    assert!(first_ms < 400.0, "the first decision after the warm-up took {first_ms:.0} ms (1,294 ms cold, 7 Dec)");
    let t0 = std::time::Instant::now();
    let (_, s) = d.suggest_decision_interruptible(&c.snapshot(), &AtomicUsize::new(0))?;
    println!("suggest -> yes {:.3} ({:.1} ms: the wake's forward, reused)", s.yes, t0.elapsed().as_secs_f64() * 1e3);
    let input = DecisionInput {
        source: DecisionSource::Microphone,
        is_final: true,
        current: Turn { id: "v9-check".into(), role: Role::Owner, transcript: "Heimdall, take a screenshot of this.".into(), audio: AudioClip::default() },
        context: vec![],
        pending_transcript: String::new(),
        agent_state: "idle".into(),
        media: DecisionMedia::Text,
        questions: vec![Question::CommandCheck(CommandSelection::TakeScreenshot)],
    };
    let (answers, tokens) = d.command_answer(&input).0?;
    println!("screenshot check -> {answers:?} ({tokens} tokens)");
    assert!(matches!(answers.as_slice(), [Answer::CommandIntent { .. }]));
    Ok(())
}
