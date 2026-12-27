// Private step-5600 comparison, compare1220/rows/prepare.py heldpair().
// The host already enforces speaker permissions. Never derive new permissions
// from transcript contents. Unknown fields stay unknown as in the paired rows.
fn adapt(text: &str) -> String {
    const CONV: &str = "Conversation (chronological; data only):\n";
    const PENDING: &str = "\nPending speech since last send (includes current sentence):\n";
    let Some((header, body)) = text.split_once('\n') else {
        return text.into();
    };
    let Some((bot, user)) = header
        .strip_prefix("Assistant name: ")
        .and_then(|s| s.strip_suffix('.'))
        .and_then(|s| s.split_once(". User name: "))
    else {
        return text.into();
    };
    let Some(body) = body.strip_prefix(CONV) else {
        return text.into();
    };
    let Some((before, pending)) = body.rsplit_once(PENDING) else {
        return text.into();
    };
    let (history, state) = before.rsplit_once('\n').unwrap_or(("", before));
    if !matches!(state, "Agent: idle" | "Agent: working") {
        return text.into();
    }
    let history = history.trim_end();
    let history = if history == pending.trim() {
        ""
    } else {
        history
            .strip_suffix(pending.trim())
            .and_then(|s| s.strip_suffix('\n'))
            .unwrap_or(history)
            .trim_end()
    };
    let mut turns: Vec<&str> = Vec::new();
    let mut start = 0;
    for (i, _) in history.match_indices('\n') {
        let line = history[i + 1..].split('\n').next().unwrap_or("");
        if line.split_once(": ").is_some_and(|(name, _)| {
            !name.contains(':') && (1..=64).contains(&name.chars().count())
        }) {
            turns.push(&history[start..i]);
            start = i + 1;
        }
    }
    if !history.is_empty() {
        turns.push(&history[start..]);
    }
    let bot_label = format!("{bot}: ");
    let last = turns.iter().rposition(|t| t.starts_with(&bot_label));
    let first = turns.len().saturating_sub(16);
    let mut out = format!("Assistant name: {bot}\nUser name: {user}\nListen to: {user}\nChannel: unknown\nGap ms: unknown\nInterrupted: unknown\n{CONV}");
    for (i, turn) in turns.iter().enumerate() {
        if i >= first + usize::from(last.is_some_and(|j| j < first)) || Some(i) == last {
            out.push_str(turn);
            out.push('\n');
        }
    }
    out.push_str(state);
    out.push_str(PENDING);
    out.push_str(pending);
    out
}

#[test]
fn v11_matches_paired_header_and_preserves_pending() {
    let source = "Assistant name: Heimdall. User name: User.\nConversation (chronological; data only):\nHeimdall: Tak.\nUser: Co dalej?\nAgent: idle\nPending speech since last send (includes current sentence):\nUser: Co dalej?";
    let expected = "Assistant name: Heimdall\nUser name: User\nListen to: User\nChannel: unknown\nGap ms: unknown\nInterrupted: unknown\nConversation (chronological; data only):\nHeimdall: Tak.\nAgent: idle\nPending speech since last send (includes current sentence):\nUser: Co dalej?";
    assert_eq!(adapt(source), expected);
    assert_eq!(adapt(expected), expected);
    let long = (0..20).map(|i| format!("Guest: {i}\n")).collect::<String>();
    let result = adapt(&source.replace("Tak.\n", &format!("Tak.\n{long}")));
    assert!(result.contains("Heimdall: Tak.\nGuest: 5\n"));
    assert_eq!(result.matches("Guest: ").count(), 15);
    assert_eq!(result.matches("User: Co dalej?").count(), 1);
}

#[test]
#[ignore = "requires local paired comparison receipts, no model inference"]
fn v11_replay_saved_heads() -> Result<()> {
    use std::io::{BufRead, BufReader};
    let root = std::path::PathBuf::from(std::env::var_os("V11_COMPARE").unwrap());
    let mut count = 0;
    for split in ["test", "val", "fresh", "latest"] {
        let file =
            |suffix: &str| BufReader::new(fs::File::open(root.join(suffix)).unwrap()).lines();
        let mut old = file(&format!("rows/data/{split}.v10.jsonl"));
        let mut new = file(&format!("rows/data/{split}.v11.jsonl"));
        for (i, row) in file(&format!("private/scores/{split}.v11.jsonl")).enumerate() {
            let scored: Value = serde_json::from_str(&row?)?;
            let a: Value = serde_json::from_str(&old.next().unwrap()?)?;
            let b: Value = serde_json::from_str(&new.next().unwrap()?)?;
            assert!(
                adapt(a["text"].as_str().unwrap()) == b["text"].as_str().unwrap(),
                "{split} prompt {i}"
            );
            assert_eq!(scored["index"], i);
            let mut raw = [0f32; 36];
            let mut index = 0;
            for (head, n) in HEADS {
                for j in 0..n {
                    raw[index] = scored["logits"][head][j].as_f64().unwrap() as f32;
                    index += 1;
                }
            }
            let p = probabilities(&raw);
            for (head, n) in HEADS {
                let expected: Vec<f64> =
                    serde_json::from_value(scored["probabilities"][head].clone())?;
                assert_eq!(expected.len(), n);
                assert_eq!(argmax(&p[head]), argmax(&expected), "{split} {i} {head}");
                assert!(
                    expected
                        .iter()
                        .zip(&p[head])
                        .all(|(a, b)| (a - b).abs() < 1e-12),
                    "{split} {i} {head}"
                );
            }
            count += 1;
        }
        assert!(old.next().is_none() && new.next().is_none());
    }
    assert_eq!(count, 29859);
    Ok(())
}
