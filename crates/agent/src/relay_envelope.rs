//! The message the relay's T3 thread gets for each input that would have woken Heimdall (bug notes
//! 2026-11-21T20-24-33 and 2026-11-21T20-25-31; "why do we get every single time the user's wake
//! instruction? ... we need to streamline this"; 20:25: "if there is something new that happened then yes ... but
//! something repeating every single time like that's stupid").
//!
//! A voice turn is its timestamped transcript lines and nothing in front of them (the user, 20:24: "for Heimdall the user said
//! transcript and then mic the user like bro": each line already says who spoke). Every other input keeps one short header,
//! `[For Heimdall, <what>]`, then the input itself (the mirror skips both: `voice_turn`). Left out, because they would repeat on every message and their rule is stated once in
//! Heimdall's prompt (`prompt/heimdall.md`, "## Messages that wake you"):
//! - the `Transcript:` line in front of a voice turn's lines;
//! - the standing wake instruction ("Act on the user's latest request to you in the transcript, if there is one. Everyone
//!   else is context.") and its heading; an instruction that says something else keeps its heading (a held turn's
//!   "Heard and never answered by Heimdall's failing agent", a decider's own words), and a note after the standing
//!   one (a question still open, a line dropped unsaid, the acknowledgement already said) stays, without the heading;
//! - a notice's `[Heimdall notice: <id>]` line (the header says what it is; the body names every id an action needs);
//! - a typed message's `[Heimdall typed message]` line.
//!
//! Pi's own copy of the input (`Bridge::hold_input`) keeps every marker: its parsers (goals, chat history, salvage, the
//! agent view) read it there. Only the relay thread's message is shortened.
use crate::identity;

/// The wake instruction every voice wake carries unless something else needs saying (the app's
/// `ui::agent_view::WAKE_INSTRUCTION`, in the store's wording).
pub const STANDING_WAKE: &str = "Act on User's latest request to you in the transcript, if there is one. Everyone else is context.";

/// The relay thread's message for one held input: `header` (`[For Heimdall, …]`, its names already filled), then the
/// input of `kind` (`wake`, `typed`, or a notice kind) without the lines that repeat on every message.
pub fn text(header: &str, kind: &str, body: &str) -> String {
    let body = body.trim_start();
    let body = without_notice_id(body);
    let body = body.strip_prefix("[Heimdall typed message]\n").unwrap_or(body);
    let body = if kind == "wake" { wake(body) } else { body.trim_end().to_owned() };
    if body.is_empty() { return header.to_owned(); }
    if kind == "wake" && voice_turn(&body) { return body; }
    format!("{header} {body}")
}

/// Whether a relay message is a voice turn: its first line is a transcript line (`[17:52:38 Mic · the user] words`, or
/// `[Mic · the user] words`), which carries no header.
pub fn voice_turn(text: &str) -> bool {
    let line = text.lines().next().unwrap_or("");
    identity::transcript_line(line) && (line.as_bytes().get(1).is_some_and(u8::is_ascii_digit) || line.starts_with("[Mic "))
}

/// A notice's text without its `[Heimdall notice: <id>]` line, when something follows it.
fn without_notice_id(body: &str) -> &str {
    match body.strip_prefix("[Heimdall notice: ").and_then(|r| r.split_once("]\n")) {
        Some((_, rest)) if !rest.trim().is_empty() => rest.trim_start(),
        _ => body,
    }
}

/// Whether `line` is the standing wake instruction, in either edition's wording (the public one names the user, or
/// says "the user", where the store says the user: `identity::public_wording`).
pub fn standing(line: &str) -> bool {
    let tail = |s: &str| s.split_once("'s ").map(|(_, t)| t.to_owned());
    let line = line.trim();
    line == STANDING_WAKE || (line.starts_with("Act on ") && tail(line) == tail(STANDING_WAKE))
}

/// A voice wake's text: its transcript lines, then only what its instruction adds to the standing one.
fn wake(body: &str) -> String {
    let body = body.strip_prefix("Transcript:\n").unwrap_or(body);
    let Some((data, instruction)) = identity::split_wake(body) else { return body.trim_end().to_owned() };
    let mut lines = instruction.lines();
    if !standing(lines.next().unwrap_or("")) {
        return body.trim_end().to_owned();
    }
    let extra = lines.collect::<Vec<_>>().join("\n");
    let (data, extra) = (data.trim_end(), extra.trim());
    match (data.is_empty(), extra.is_empty()) {
        (_, true) => data.to_owned(),
        (true, false) => extra.to_owned(),
        (false, false) => format!("{data}\n\n{extra}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One envelope per kind, from the real messages of 21 Nov (journal, relay threads), built by the real builder.
    #[test]
    fn a_voice_turn_is_its_transcript_lines_only() {
        // 21 Nov 00:02, relay thread: the header, "Transcript:", the lines, the standing instruction.
        let pi = "Transcript:\n[23:40:14 Mic · User] Tudo\n[00:02:14 Mic · User] I will talk to you later after I watch the the TV show, okay?\n\nOwner's wake instruction:\nAct on User's latest request to you in the transcript, if there is one. Everyone else is context.";
        assert_eq!(
            text("[For Heimdall, User said]", "wake", pi),
            "[23:40:14 Mic · User] Tudo\n[00:02:14 Mic · User] I will talk to you later after I watch the the TV show, okay?"
        );
    }

    #[test]
    fn a_voice_turn_keeps_a_note_after_the_standing_instruction() {
        let pi = "Transcript:\n[00:02:14 Mic · User] Later, okay?\n\nOwner's wake instruction:\nAct on User's latest request to you in the transcript, if there is one. Everyone else is context.\nYour question \"Start pulling every new bio study since 2024?\" (ask-ea3a) stays open.";
        assert_eq!(
            text("[For Heimdall, User said]", "wake", pi),
            "[00:02:14 Mic · User] Later, okay?\n\nYour question \"Start pulling every new bio study since 2024?\" (ask-ea3a) stays open."
        );
    }

    #[test]
    fn an_unusual_wake_instruction_keeps_its_heading() {
        let pi = "Transcript:\n[19:01:02 Mic · User] Are you there?\n\nOwner's wake instruction:\nHeard and never answered by Heimdall's failing agent (each line names its speaker):";
        assert_eq!(
            text("[For Heimdall, User said]", "wake", pi),
            "[19:01:02 Mic · User] Are you there?\n\nOwner's wake instruction:\nHeard and never answered by Heimdall's failing agent (each line names its speaker):"
        );
    }

    #[test]
    fn the_public_wording_of_the_standing_instruction_goes_too() {
        let pi = "Transcript:\n[10:00:00 Mic · Ada] Hello\n\nThe user's wake instruction:\nAct on the user's latest request to you in the transcript, if there is one. Everyone else is context.";
        assert_eq!(text("[For Heimdall, the user said]", "wake", pi), "[10:00:00 Mic · Ada] Hello");
    }

    #[test]
    fn a_finished_task_has_no_notice_id_line() {
        let pi = "[Heimdall notice: terminal:mcp:6d64:run:thread:mcp%3A6d64:ordinal:1:completed]\nTask 'Daily feedback check, 21 Nov' (mcp:6d64) completed. Final reply:\n\nnothing new";
        assert_eq!(
            text("[For Heimdall, a task finished]", "result", pi),
            "[For Heimdall, a task finished] Task 'Daily feedback check, 21 Nov' (mcp:6d64) completed. Final reply:\n\nnothing new"
        );
    }

    #[test]
    fn a_click_a_scheduled_wake_a_notice_and_a_restart() {
        assert_eq!(
            text("[For Heimdall, User clicked]", "answer", "[Heimdall notice: ask-e4b7]\nQuestion ask-e4b7: User clicked Install now. Question: Heimdall T3 is ready. Install now?"),
            "[For Heimdall, User clicked] Question ask-e4b7: User clicked Install now. Question: Heimdall T3 is ready. Install now?"
        );
        assert_eq!(
            text("[For Heimdall, a scheduled wake]", "scheduled", "[Heimdall notice: selfwake:wake-a37a21]\nScheduled wake wake-a37a21: you set it at 23:35 yesterday for 02:05.\nYour note, your own instruction to act on now: Quota watch."),
            "[For Heimdall, a scheduled wake] Scheduled wake wake-a37a21: you set it at 23:35 yesterday for 02:05.\nYour note, your own instruction to act on now: Quota watch."
        );
        assert_eq!(
            text("[For Heimdall, a notice]", "event", "[Heimdall notice: presence:ea22]\nPhone bridge: User left home at 16:28."),
            "[For Heimdall, a notice] Phone bridge: User left home at 16:28."
        );
        assert_eq!(
            text("[For Heimdall, a notice]", "event", "[Heimdall notice: t3-restarted:1795285532148]\nHeimdall restarted. T3 work you still follow (its results still arrive as notices):\n- task mcp:e6f2 · 'Market research' · working"),
            "[For Heimdall, a notice] Heimdall restarted. T3 work you still follow (its results still arrive as notices):\n- task mcp:e6f2 · 'Market research' · working"
        );
        // A notice with nothing after its id keeps the id: it is all there is.
        assert_eq!(text("[For Heimdall, a notice]", "event", "[Heimdall notice: x]"), "[For Heimdall, a notice] [Heimdall notice: x]");
    }

    #[test]
    fn only_transcript_lines_go_without_a_header() {
        assert!(voice_turn("[17:52:38 Mic \u{b7} User] words") && voice_turn("[Mic \u{b7} User] words"));
        assert!(!voice_turn("[For Heimdall, a notice] Crew \u{b7} idle") && !voice_turn("User \u{b7} typed"));
        // Words without a transcript line keep the header: nothing else would say whose they are.
        assert_eq!(text("[For Heimdall, User said]", "wake", "Hello?"), "[For Heimdall, User said] Hello?");
    }

    #[test]
    fn a_typed_message_is_its_words() {
        assert_eq!(
            text("[For Heimdall, User typed]", "typed", "[Heimdall typed message]\nyou wnat me to quit heimdall by hand? do eveying yourselfs"),
            "[For Heimdall, User typed] you wnat me to quit heimdall by hand? do eveying yourselfs"
        );
        // Input that already is plain text (a Stop, the tests' relays) is unchanged.
        assert_eq!(text("[For Heimdall, User typed]", "typed", "thanks"), "[For Heimdall, User typed] thanks");
        assert_eq!(text("[For Heimdall, User pressed Stop]", "stop", ""), "[For Heimdall, User pressed Stop]");
    }
}
