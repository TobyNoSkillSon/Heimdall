//! What the voice never says (bug note 2026-11-17T17-30-45, 17:29: a reply ending "Sources: [wnp.pl on ELAI](https://…),
//! …" was read aloud, URLs and all: "You should never give me sources like that… unless I ask"). Spoken text is
//! written to be heard; whatever only makes sense on a screen is left out of the speech and stays in the text shown on
//! the island. Applied to every line the agent says (`reply::for_speech`), the `speak` tool and the final reply alike.
//!
//! Left out of speech:
//! - a source list: a line that starts "Sources:", "References:", "Citations:", "Links:" or "Further reading:" with
//!   links after it, or such a heading alone and the list under it;
//! - link targets: a markdown link is said by its words only (`[the report](https://…)` is "the report"), an image
//!   or a bare address (`https://…`, `www.…`, `<https://…>`, any `scheme://`) not at all, and a line of nothing but
//!   links not at all;
//! - citation marks: `[1]`, `[2, 3]`, `[^4]`;
//! - file paths: an absolute or home path is said by its last name only (`/Users/…/report.html` is "report.html");
//! - hashes and ids: a hex run of seven or more characters with a digit in it (a commit, a UUID, a thread id), a tool
//!   call id (`toolu_…`), a URL-encoded id (`%3A`), and a run of ten or more digits;
//! - code: a fenced block entirely; inline code keeps its words (the rules above still apply to them);
//! - markdown and markup: emphasis marks, table pipes, HTML tags.
//!
//! Kept: words, numbers people say (prices, years, versions, dates, times), names with dots ("X.com", "T3.codes").

/// Spoken text without what is never said, and what was left out (the targets, lists and paths, for the island).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Speakable {
    pub lines: Vec<String>,
    pub left_out: Vec<String>,
}

/// Words that open a source list.
const SOURCE_HEADS: [&str; 9] = ["sources", "source", "references", "reference", "citations", "links", "link", "further reading", "read more"];

/// `text` line by line as the voice may say it. Lines keep their list and heading markers (`reply::for_speech` drops
/// those); a line left empty is dropped.
pub fn clean(text: &str) -> Speakable {
    let mut out = Speakable::default();
    let mut fence = false;
    let mut list = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        if trimmed.is_empty() || trimmed.chars().all(|c| "|-:=+ ".contains(c)) {
            list = false;
            if out.lines.last().is_some_and(|l| !l.is_empty()) {
                out.lines.push(String::new());
            }
            continue;
        }
        let body = trimmed.trim_start_matches(['#', '>', '-', '*', '+', '\u{2022}']).trim_start();
        let item = body.len() != trimmed.len();
        // Under a "Sources:" heading: its list items, and lines of links.
        if list && (item || only_links(body)) {
            out.left_out.push(trimmed.to_owned());
            continue;
        }
        list = false;
        if let Some(rest) = source_head(body, trimmed.starts_with(['#', '*'])) {
            if rest.is_empty() {
                list = true;
                out.left_out.push(trimmed.to_owned());
                continue;
            }
            if has_link(rest) {
                out.left_out.push(trimmed.to_owned());
                continue;
            }
        }
        if only_links(body) {
            out.left_out.push(trimmed.to_owned());
            continue;
        }
        let said = line_words(line, &mut out.left_out);
        if !said.trim().is_empty() {
            out.lines.push(said);
        }
    }
    while out.lines.last().is_some_and(String::is_empty) {
        out.lines.pop();
    }
    out
}

/// The rest of a line after its source-list word and colon ("Sources: …" gives "…"), when it opens one.
fn source_head(body: &str, heading: bool) -> Option<&str> {
    let plain = body.trim_start_matches(['*', '_']);
    let low = plain.to_lowercase();
    for head in SOURCE_HEADS {
        if let Some(rest) = low.strip_prefix(head) {
            let rest_start = plain.len() - rest.len();
            let rest = plain[rest_start..].trim_start_matches(['*', '_']);
            if let Some(after) = rest.strip_prefix(':') {
                return Some(after.trim_start_matches(['*', '_']).trim());
            }
            if rest.trim().is_empty() && heading {
                return Some("");
            }
        }
    }
    None
}

/// Whether a line holds a link or an address.
fn has_link(text: &str) -> bool {
    text.contains("](") || text.split_whitespace().any(|w| address(w.trim_matches(|c: char| "<>()[],;.".contains(c))))
}

/// Whether a line is only links, addresses and separators once its links are taken out.
fn only_links(text: &str) -> bool {
    if !has_link(text) {
        return false;
    }
    let mut sink = vec![];
    let rest = links_out(text, false, &mut sink);
    rest.split_whitespace().all(|w| address(w.trim_matches(|c: char| "<>()[],;.".contains(c))) || w.chars().all(|c| !c.is_alphanumeric()))
}

/// A web or other address: a scheme (`https://`, `t3-thread://`), `www.`, `mailto:`, or a bare host with a path
/// (`huggingface.co/ACE-Step/acestep-v15-sft`; voice-drop sweep 19 Nov: a source line written without its scheme
/// would have been read aloud). A name with a dot and no path ("X.com", "T3.codes") is no address.
fn address(word: &str) -> bool {
    let low = word.to_lowercase();
    low.starts_with("www.")
        || low.starts_with("mailto:")
        || low.find("://").is_some_and(|at| at > 0 && low[..at].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)))
        || bare_host_path(&low)
}

/// `host.tld/…`: labels of letters, digits and hyphens joined by dots, the last of two letters or more, then a slash.
fn bare_host_path(low: &str) -> bool {
    let Some((host, _)) = low.split_once('/') else { return false };
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && labels.last().is_some_and(|t| t.len() >= 2 && t.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Markdown links and images out: a link keeps its words when `keep_words`, an image goes. Targets go to `left_out`.
fn links_out(text: &str, keep_words: bool, left_out: &mut Vec<String>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let image = chars[i] == '!' && chars.get(i + 1) == Some(&'[');
        let open = if image { i + 1 } else { i };
        if chars[open] == '[' {
            if let Some(close) = (open + 1..chars.len()).find(|&k| chars[k] == ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = (close + 2..chars.len()).find(|&k| chars[k] == ')') {
                        let words: String = chars[open + 1..close].iter().collect();
                        let target: String = chars[close + 2..end].iter().collect();
                        left_out.push(if words.trim().is_empty() { target } else { format!("{}: {target}", words.trim()) });
                        if keep_words && !image {
                            out.push_str(&words);
                        }
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// One line as it is said: links by their words, the rest of the rules word by word.
fn line_words(line: &str, left_out: &mut Vec<String>) -> String {
    let text = links_out(line, true, left_out);
    let text = tags_out(&text);
    let text = citations_out(&text);
    let mut words: Vec<String> = vec![];
    // The line's leading indent and marker stay as written (`reply::split_marker` reads them).
    let indent = &line[..line.len() - line.trim_start().len()];
    for raw in text.split_whitespace() {
        let core_start = raw.find(|c: char| !"(\"'<[{".contains(c)).unwrap_or(raw.len());
        let core_end = raw.rfind(|c: char| !")\"'>]},.;:!?".contains(c)).map_or(core_start, |e| e + raw[e..].chars().next().unwrap().len_utf8());
        let (lead, core, tail) = if core_start < core_end { (&raw[..core_start], &raw[core_start..core_end], &raw[core_end..]) } else { ("", raw, "") };
        let core_plain = core.trim_matches(['*', '_', '`']);
        if address(core_plain) {
            left_out.push(core_plain.to_owned());
            push_tail(&mut words, tail);
            continue;
        }
        if let Some(name) = path_name(core_plain) {
            left_out.push(core_plain.to_owned());
            let tail: String = tail.chars().filter(|c| !")]}>\"'".contains(*c)).collect();
            words.push(format!("{}{name}{tail}", lead.trim_matches(['(', '<', '[', '{'])));
            continue;
        }
        if id(core_plain) {
            push_tail(&mut words, tail);
            continue;
        }
        words.push(format!("{lead}{core}{tail}"));
    }
    let mut said = format!("{indent}{}", words.join(" "));
    // Markdown marks the voice has no use for.
    said = said.replace("**", "").replace("__", "").replace('`', "").replace('|', ", ");
    tidy(&said)
}

/// A word's trailing sentence mark kept when the word itself goes ("see https://x." keeps its full stop).
fn push_tail(words: &mut Vec<String>, tail: &str) {
    let marks: String = tail.chars().filter(|c| ".;:!?,".contains(*c)).collect();
    if marks.is_empty() {
        return;
    }
    match words.last_mut() {
        Some(last) => last.push_str(&marks),
        None => words.push(marks),
    }
}

/// HTML tags and angle-bracket addresses out.
/// Drama 3's scoped delivery tags (`<whisper>…</whisper>`), which stay for Heimdall's voice (Toby, 21 Nov 20:05): the
/// voice's own list is `speak::drama3::SCOPED_TAGS` (the app's tests hold the two equal). Point tags (`[sighs]`) and a
/// style prefix are square brackets, which this filter never touches. The island and the phone read them stripped.
pub const DELIVERY_SCOPED_TAGS: [&str; 7] = ["whisper", "slow", "emphasis", "soft", "fast", "stress", "forceful"];

fn tags_out(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<' {
            let tag = chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == '/');
            if let Some(end) = (i + 1..chars.len().min(i + 200)).find(|&k| chars[k] == '>').filter(|_| tag) {
                let inner: String = chars[i + 1..end].iter().collect();
                let name = inner.trim().trim_start_matches('/').trim().to_lowercase();
                // A quoted voice's span (`<voice name="…" mood="…">…</voice>`, personal edition): kept for the voice,
                // which takes it out before anything is shown (`speak::drama3::without_delivery_tags`).
                let quoted_voice = cfg!(not(feature = "public")) && name.split_whitespace().next() == Some("voice");
                if DELIVERY_SCOPED_TAGS.contains(&name.as_str()) || quoted_voice {
                    out.extend(&chars[i..=end]);
                    i = end + 1;
                    continue;
                }
                if !inner.contains(' ') || inner.starts_with('/') || inner.split_whitespace().next().is_some_and(|w| w.chars().all(|c| c.is_ascii_alphanumeric())) {
                    out.push(' ');
                    i = end + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Citation marks out: `[1]`, `[2, 3]`, `[^4]`.
fn citations_out(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(end) = (i + 1..chars.len().min(i + 20)).find(|&k| chars[k] == ']') {
                let inner: String = chars[i + 1..end].iter().collect();
                let inner = inner.trim_start_matches('^');
                if !inner.is_empty() && inner.chars().any(|c| c.is_ascii_digit()) && inner.chars().all(|c| c.is_ascii_digit() || ", -–".contains(c)) {
                    i = end + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// A file path's last name, said instead of the path: an absolute path with two parts or more, a home path, or a
/// relative one that starts `./` or `../`.
fn path_name(word: &str) -> Option<String> {
    let rooted = (word.starts_with('/') && word[1..].contains('/')) || word.starts_with("~/") || word.starts_with("./") || word.starts_with("../");
    if !rooted || word.contains("//") {
        return None;
    }
    word.trim_end_matches('/').rsplit('/').next().filter(|n| !n.is_empty() && *n != "~" && *n != "." && *n != "..").map(str::to_owned)
}

/// A hash or an id nobody says: a hex run of seven or more with a digit and a letter in it (inside a word joined by
/// `-`, `:`, `_`, `.` or `/`, so a UUID or `mcp:d7d1dfff-…` goes whole), a tool call id, a URL-encoded id, or ten
/// digits or more in a row.
fn id(word: &str) -> bool {
    let low = word.to_lowercase();
    if ["toolu_", "msg_", "call_", "req_"].iter().any(|p| low.starts_with(p)) || low.contains("%3a") || low.contains("%2f") {
        return true;
    }
    let hex = |part: &str| part.len() >= 7 && part.chars().all(|c| c.is_ascii_hexdigit()) && part.chars().any(|c| c.is_ascii_digit()) && part.chars().any(|c| c.is_ascii_alphabetic());
    if low.split(['-', ':', '_', '.', '/', '#', '@']).any(hex) {
        return true;
    }
    let mut run = 0;
    for c in low.chars() {
        run = if c.is_ascii_digit() { run + 1 } else { 0 };
        if run >= 10 {
            return true;
        }
    }
    false
}

/// Spaces and marks left behind: "( )", " ,", doubled spaces.
fn tidy(text: &str) -> String {
    let indent = &text[..text.len() - text.trim_start().len()];
    let mut s = text.trim().to_owned();
    loop {
        let before = s.clone();
        for (from, to) in [("()", ""), ("( )", ""), ("[]", ""), ("  ", " "), (" ,", ","), (" .", "."), (" ;", ";"), (" :", ":"), (",,", ","), (",.", ".")] {
            s = s.replace(from, to);
        }
        if s == before {
            break;
        }
    }
    let s = s.trim().trim_start_matches([',', ';']).trim_start();
    // A trailing colon or comma whose list went: the line ends there.
    let s = s.trim_end_matches([',', ';']).trim_end();
    format!("{indent}{s}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> String {
        clean(text).lines.join("\n")
    }

    /// Drama 3's delivery tags reach the voice (21 Nov): scoped tags survive the HTML filter, point tags and a style
    /// prefix are left alone; other HTML still goes.
    #[test]
    fn delivery_tags_stay_for_the_voice() {
        assert_eq!(said("[dry, faintly amused] Fine. [sighs] I'll rebuild it <whisper>tonight</whisper>."),
            "[dry, faintly amused] Fine. [sighs] I'll rebuild it <whisper>tonight</whisper>.");
        assert_eq!(said("<slow>One step</slow> and <b>bold</b> <Emphasis>now</Emphasis>."), "<slow>One step</slow> and bold <Emphasis>now</Emphasis>.");
        assert_eq!(crate::reply::for_speech("- [pause] First.\n- <whisper>Second</whisper>"), "[pause] First. <whisper>Second</whisper>");
    }

    /// A quoted voice's span reaches the voice too (personal edition; docs/personal/quoted-voices.md); markdown in
    /// it is still dropped.
    #[cfg(not(feature = "public"))]
    #[test]
    fn quoted_voice_tags_stay_for_the_voice() {
        assert_eq!(said(r#"He says: <voice name="peterson" mood="intense">**Clean** your room.</voice> Fine."#),
            r#"He says: <voice name="peterson" mood="intense">Clean your room.</voice> Fine."#);
        assert_eq!(said(r#"<voices name="x">Not this.</voices>"#), "Not this.");
    }

    /// Bug note 2026-11-17T17-30-45: the reply's last line, as it was spoken at 17:29.
    #[test]
    fn the_17_nov_source_line_is_never_said() {
        let reply = "IDEAS is a Polish AI research institute set up in 2024; it now co-runs a European AI lab with twenty million zloty behind it.\n\nSources: [wnp.pl on ELAI](https://www.wnp.pl/rynki/instytut-ideas-wspoltworzy-superlaboratorium-ai-z-najlepszymi-osrodkami-w-europie,1120633.html), [Bankier on the 20 million](https://www.bankier.pl/wiadomosc/ideas-20-mln.html), [Science in Poland on the grant applications](https://scienceinpoland.pap.pl/en/news/ideas-grants), [Polskie Radio on the institute's launch](https://www.polskieradio.pl/395/7789/artykul/ideas), [itwiz.pl](https://itwiz.pl/ideas-ncbr/)";
        let c = clean(reply);
        assert_eq!(c.lines, ["IDEAS is a Polish AI research institute set up in 2024; it now co-runs a European AI lab with twenty million zloty behind it."]);
        assert_eq!(c.left_out.len(), 1);
        assert!(c.left_out[0].starts_with("Sources: [wnp.pl on ELAI]"));
        for form in ["**Sources:** [a](https://a.com/x), [b](https://b.com/y)", "Source: https://example.com/page", "References: [1](https://x.org)", "- Links: https://a.dev/1 https://b.dev/2"] {
            assert_eq!(said(&format!("The answer is yes.\n{form}")), "The answer is yes.", "{form}");
        }
        // A heading and its list.
        assert_eq!(said("Done.\n\n## Sources\n- [Bankier](https://www.bankier.pl/x)\n- Polskie Radio, https://www.polskieradio.pl/y\n\nAnything else?"), "Done.\n\nAnything else?");
        // A line that only names a source in words is said.
        assert_eq!(said("Source: the training worker's report says version seven is faster."), "Source: the training worker's report says version seven is faster.");
    }

    #[test]
    fn links_are_said_by_their_words_and_addresses_not_at_all() {
        assert_eq!(said("Read [the release notes](https://github.com/x/y/releases) first."), "Read the release notes first.");
        assert_eq!(said("It is up at https://tobynoskillson.com/heimdall."), "It is up at.");
        assert_eq!(said("Open it: t3-thread://v2/env/beauty"), "Open it:");
        assert_eq!(said("See <https://example.com> and www.example.org for more."), "See and for more.");
        assert_eq!(said("![chart](/tmp/chart.png) The chart shows two peaks."), "The chart shows two peaks.");
        assert_eq!(said("https://a.com/1\n[Two](https://b.com/2)"), "");
        // Names with dots stay.
        assert_eq!(said("Post it on X.com, and the page is on T3.codes."), "Post it on X.com, and the page is on T3.codes.");
    }

    /// Voice-drop sweep 19 Nov, class "text never spoken": 16 Nov 21:47 Jarvis was asked to say "Sources https
    /// huggingface.co ACE-Step acestep-v15-sft …". The same line written with and without its scheme is never said, and a
    /// bare host with a path inside a sentence goes like any address. Slashes that are no address stay.
    #[test]
    fn the_16_nov_source_line_with_or_without_its_scheme_is_never_said() {
        for line in [
            "Sources: https://huggingface.co/ACE-Step/acestep-v15-sft https://huggingface.co/ACE-Step/acestep-1.5",
            "Sources: huggingface.co/ACE-Step/acestep-v15-sft, huggingface.co/ACE-Step/acestep-1.5",
            "huggingface.co/ACE-Step/acestep-v15-sft huggingface.co/ACE-Step/acestep-1.5",
        ] {
            assert_eq!(said(&format!("ACE-Step 1.5 is the newer one.\n{line}")), "ACE-Step 1.5 is the newer one.", "{line}");
        }
        assert_eq!(said("The weights are at huggingface.co/ACE-Step/acestep-1.5 now."), "The weights are at now.");
        let plain = "It runs 24/7 at 60 km/h and/or more, on X.com and T3.codes.";
        assert_eq!(said(plain), plain);
    }

    #[test]
    fn paths_hashes_ids_citations_code_and_markup_are_not_said() {
        assert_eq!(said("I saved it to /Users/someone/Workspace/Assistant/Research/report.html."), "I saved it to report.html.");
        assert_eq!(said("The notes are in ~/Notes/plan.md and (./lab/run.sh)."), "The notes are in plan.md and run.sh.");
        assert_eq!(said("Committed as 49eb18f3 on main."), "Committed as on main.");
        assert_eq!(said("Task mcp:d7d1dfff-9f94-4599-8220-735137f45efe is done."), "Task is done.");
        assert_eq!(said("Call toolu_01AcxjZfANGEDsLgVzT45NBv ran."), "Call ran.");
        assert_eq!(said("The stamp was 1794913514."), "The stamp was.");
        assert_eq!(said("Prices rose 12% in 2025 [1], then fell [2, 3]."), "Prices rose 12% in 2025, then fell.");
        assert_eq!(said("Run it:\n```\ncargo test -p agent\n```\nIt passes."), "Run it:\nIt passes.");
        assert_eq!(said("It is **very** fast, see `cargo bench`."), "It is very fast, see cargo bench.");
        assert_eq!(said("| Model | Speed |\n| Opus | fast |"), "Model, Speed\nOpus, fast");
        assert_eq!(said("Line one<br>line two."), "Line one line two.");
        // What people say stays: prices, years, versions, dates, times, model names.
        let plain = "Opus 5.5 costs $15 per million tokens since 17 Nov 2026 at 14:48; Qwen3-Coder-30B and M5 Max too.";
        assert_eq!(said(plain), plain);
        assert_eq!(said("The deadbeef cafe sells 1234567 cups."), "The deadbeef cafe sells 1234567 cups.");
    }
}
