//! Drama 3's delivery tags (Toby, 21 Nov 20:05; library entry drama3-expressive-tags-2026-11): point tags, scoped
//! tags and a line-start style prefix reach Jarvis's `engine.generate`; the island, the word check, the duration
//! floor and every other voice keep the plain words. Anything bracketed that is not a known tag is dropped as before.
use super::*;

const LINE: &str = "[dry, faintly amused] Fine. [sighs] I'll rebuild it <whisper>tonight</whisper>.";

#[test]
fn known_tags_are_known_and_everything_else_is_not() {
    for (span, known) in [
        ("[sighs]", true), ("[Laughs]", true), ("[ pause ]", true), ("[clears  throat]", true), ("[hesitates]", true),
        ("<whisper>", true), ("</whisper>", true), ("<Slow>", true), ("< /emphasis >", true),
        ("[calm]", false), ("[1]", false), ("[x]", false), ("<speak>", false), ("<break/>", false), ("[sighs loudly]", false),
        ("(sighs)", false),
    ] {
        assert_eq!(delivery_tag(span).is_some(), known, "{span}");
    }
}

#[test]
fn a_style_prefix_is_a_delivery_note_at_the_start_and_nothing_else() {
    assert_eq!(style_prefix(LINE).map(|(s, _)| s), Some("dry, faintly amused".into()));
    assert_eq!(style_prefix("  [icy calm, as if you already accepted it] Fine.").map(|(s, _)| s), Some("icy calm, as if you already accepted it".into()));
    assert_eq!(style_prefix("[sarcastically] Great.").map(|(s, _)| s), Some("sarcastically".into()));
    let long = format!("[{}] Too long.", "a".repeat(61));
    for not in ["[1] A citation.", "[x] A checkbox.", "[Note] A label.", "[sighs] A sigh.", "[dry]", "Fine. [dry] Late.",
        "[calm, 2 notes] Digits.", "[see here](https://example.com) A link.", long.as_str()] {
        assert!(style_prefix(not).is_none(), "{not}");
    }
}

/// Review 22 Nov S10: a bracketed status word at a text's start is his words. It is read, shown and never sent to the
/// voice as a direction.
#[test]
fn a_status_word_in_brackets_is_never_a_style_note() {
    for text in ["[done] Installed.", "[pending] the build waits", "[sic] as written", "[draft] The post reads well.", "[low priority] Later.", "[serious bug] It crashes.", "[quiet hours] Nothing until eight."] {
        assert!(style_prefix(text).is_none(), "{text}");
        assert_eq!(without_delivery_tags(text), text);
        assert!(voiced_sentences(text).is_none(), "{text}");
    }
    for (text, style) in [("[softly] Night.", "softly"), ("[spokojnie i cicho] Dobranoc.", "spokojnie i cicho"), ("[mock-formal] Very good, sir.", "mock-formal")] {
        assert_eq!(style_prefix(text).map(|(s, _)| s).as_deref(), Some(style));
    }
    // The next part of a long reply starts mid-line: only real tags go.
    assert_eq!(without_point_and_scope_tags("[calm] is the tag [sighs] here"), "[calm] is the tag here");
}

/// The voice gets the tags, sentence by sentence, index for index with the plain split; the plain words are untouched.
#[test]
fn voiced_sentences_keep_the_tags_in_place_and_line_up_with_the_plain_words() {
    let (style, voiced) = voiced_sentences(LINE).unwrap();
    assert_eq!(style.as_deref(), Some("dry, faintly amused"));
    assert_eq!(voiced, ["Fine.", "[sighs] I'll rebuild it <whisper>tonight</whisper>."]);
    assert_eq!(sentences(&normalize(LINE)), ["Fine.", "I'll rebuild it tonight."]);
    // Spelled symbols stay spelled inside a tagged sentence.
    let (_, voiced) = voiced_sentences("It's 40% faster [laughs] and costs $5.").unwrap();
    assert_eq!(voiced, ["It's 40 percent faster [laughs] and costs 5 dollars."]);
    // A sigh after the last full stop joins the sentence before it; one before the first joins the first.
    assert_eq!(voiced_sentences("Done. [sighs]").unwrap().1, ["Done. [sighs]"]);
    assert_eq!(voiced_sentences("[clears throat] Right. Next.").unwrap().1, ["[clears throat] Right.", "Next."]);
    // No tag and no style: nothing for the voice beyond the plain words.
    assert!(voiced_sentences("Plain words. [1] A citation [calm] dropped.").is_none());
}

#[test]
fn a_scope_across_sentences_is_closed_and_reopened_and_stray_closes_go() {
    let (_, voiced) = voiced_sentences("<slow>One step. Then another.</slow> Done.").unwrap();
    assert_eq!(voiced, ["<slow>One step.</slow>", "<slow>Then another.</slow>", "Done."]);
    let (_, voiced) = voiced_sentences("Keep it </whisper> quiet <whisper>now.").unwrap();
    assert_eq!(voiced, ["Keep it quiet <whisper>now.</whisper>"]);
    assert_eq!(voiced_sentences("Nothing <emphasis></emphasis> here [pause] now.").unwrap().1, ["Nothing here [pause] now."]);
}

/// The island, the phone and the journal read the line without its tags; other brackets stay as written.
#[test]
fn without_delivery_tags_reads_cleanly() {
    assert_eq!(without_delivery_tags(LINE), "Fine. I'll rebuild it tonight.");
    assert_eq!(without_delivery_tags("Done. [sighs]"), "Done.");
    assert_eq!(without_delivery_tags("- [pause] one\n- <emphasis>two</emphasis>, three"), "- one\n- two, three");
    assert_eq!(without_delivery_tags("See [1] and [Note] and <b>bold</b>."), "See [1] and [Note] and <b>bold</b>.");
    assert_eq!(without_delivery_tags("Plain."), "Plain.");
    // The island's own strip (every bracket) leaves no space before a mark.
    assert_eq!(strip_tags(LINE), "Fine. I'll rebuild it tonight.");
    assert_eq!(display_sentences(LINE), ["Fine.", "I'll rebuild it tonight."]);
}

/// The speech queue drops every other tag up front, as before, and keeps Jarvis's.
#[test]
fn the_queue_keeps_only_jarvis_tags() {
    assert_eq!(strip_other_tags("[calm] <speak>Fine [sighs] now.</speak>"), "[calm] Fine [sighs] now.");
    assert_eq!(strip_other_tags("<speak>Fine [1] now.</speak>"), strip_tags("<speak>Fine [1] now.</speak>"));
    assert_eq!(strip_other_tags(LINE), "[dry, faintly amused] Fine. [sighs] I'll rebuild it <whisper>tonight</whisper>.");
}

/// What `speak_line` hands Jarvis: the island's sentences with their tags, the style before each, so the rest of a line
/// after a voice switch keeps both. Stripped, each is exactly its island sentence.
#[test]
fn tagged_display_sentences_strip_to_the_island_sentences() {
    let source = tagged_display_sentences(LINE);
    assert_eq!(source, ["[dry, faintly amused] Fine.", "[dry, faintly amused] [sighs] I'll rebuild it <whisper>tonight</whisper>."]);
    assert_eq!(source.iter().map(|s| strip_tags(s)).collect::<Vec<_>>(), display_sentences(LINE));
    // The joined source gives the worker the same voiced sentences as the line itself.
    assert_eq!(voiced_sentences(&source.join(" ")), voiced_sentences(LINE));
    assert_eq!(voiced_sentences(&source[1..].join(" ")).unwrap().1, ["[sighs] I'll rebuild it <whisper>tonight</whisper>."]);
    assert_eq!(tagged_display_sentences("Done: six icons, all shown. Next?"), display_sentences("Done: six icons, all shown. Next?"));
}

/// The word check expects the plain words: a tag left in would count "sighs" as a word the recognizer must hear.
#[test]
fn the_word_check_never_sees_a_tag() {
    for (k, plain) in sentences(&normalize(LINE)).iter().enumerate() {
        assert!(!plain.contains(['[', ']', '<', '>']), "{plain}");
        assert!(!plain.to_lowercase().contains("sighs") && !plain.contains("whisper"), "{plain}");
        let expected = ["Fine.", "I'll rebuild it tonight."][k];
        assert!(crate::coverage::check(plain, expected)["accepted"] == json!(true), "{plain}");
    }
}

/// The worker gets `voiced` and the style as its cue; the island's packets, the word check's sentences and the
/// voice-switch events carry only the plain words.
#[test]
fn tags_reach_the_worker_and_never_the_island_or_the_word_check() {
    const LOGGING: &str = r#"import sys,json,base64,os
log=open(os.path.join(os.path.dirname(os.path.abspath(__file__)),'requests.jsonl'),'a')
print(json.dumps({'event':'ready'}),flush=True)
data=base64.b64encode(b'\xcd\xcc\x4c\x3e'*64).decode()
def out(**k): print(json.dumps(k),flush=True)
for line in sys.stdin:
 r=json.loads(line);i=r['id']
 if r['op']!='speak': continue
 log.write(json.dumps(r)+'\n');log.flush()
 n=len(r.get('voiced') or [0,0])
 for k in range(n):
  out(event='pcm',id=i,rate=44100,pcm=data,sentence=k)
  if k>0:
   out(event='sentence_check',id=i,sentence=k,attempt=0)
   assert json.loads(sys.stdin.readline())['accepted']
  out(event='sentence_done',id=i,sentence=k)
 out(event='done',id=i,synthesis_ms=10,direction=r.get('direction'))
"#;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("runtime/bin")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/python3", dir.path().join("runtime/bin/python3")).unwrap();
    std::fs::write(dir.path().join("sidecar.py"), LOGGING).unwrap();
    let service = Service::new(dir.path().into());
    let checked = Arc::new(Mutex::new(Vec::<String>::new()));
    let c = checked.clone();
    service.set_verifier(Some(Arc::new(move |expected: &str, _: &Audio, _: &dyn Fn() -> bool| {
        c.lock().unwrap().push(expected.to_owned());
        Ok(json!({"accepted": true}))
    })));
    service.configure(true);
    assert!(service.wait_ready(Duration::from_secs(5), &|| false), "{:?}", service.events());
    struct Jarvis(Vec<String>);
    impl Voices for Jarvis {
        fn jarvis(&mut self, service: &Service, written: &str, resumed: bool, cancel: &dyn Fn() -> bool,
            emit: &mut dyn FnMut(crate::SpeechPacket) -> Result<()>) -> (Result<Audio>, bool) {
            let r = if resumed { service.stream_resumed(written, cancel, emit) } else { service.stream(written, cancel, emit) };
            (r, false)
        }
        fn lighter(&mut self, sentence: &str, _: &dyn Fn() -> bool) -> Result<Audio> {
            panic!("no lighter voice here: {sentence}")
        }
        fn jarvis_said(&mut self, text: &str, _: &Audio) {
            self.0.push(text.to_owned());
        }
    }
    let mut island = vec![];
    let mut voices = Jarvis(vec![]);
    speak_line(&service, &mut voices, &strip_other_tags(LINE), &|| false, &mut |packet| {
        if let crate::SpeechPacket::Sentence(text) = packet {
            island.push(text);
        }
        Ok(())
    })
    .unwrap();
    let log = std::fs::read_to_string(dir.path().join("requests.jsonl")).unwrap();
    let request: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(request["voiced"], json!(["Fine.", "[sighs] I'll rebuild it <whisper>tonight</whisper>."]));
    assert_eq!(request["direction"], "dry, faintly amused");
    assert_eq!(island, ["Fine.", "I'll rebuild it tonight."], "the island never shows a tag");
    assert_eq!(*checked.lock().unwrap(), ["I'll rebuild it tonight."], "the word check expects the plain words");
    assert_eq!(voices.0, ["Fine. I'll rebuild it tonight."], "the voice bank keeps the plain text");
    // A line without tags sends neither field, as before.
    speak_line(&service, &mut voices, "Plain. Words.", &|| false, &mut |_| Ok(())).unwrap();
    let log = std::fs::read_to_string(dir.path().join("requests.jsonl")).unwrap();
    let plain: Value = serde_json::from_str(log.lines().nth(1).unwrap()).unwrap();
    assert!(plain.get("voiced").is_none() && plain.get("direction").is_none(), "{plain}");
    service.stop();
}

/// The workers repeat the tag lists; a tag added here and not there would be refused by the worker.
#[test]
fn the_workers_list_the_same_tags() {
    for source in [include_str!("../../drama3/text.py"), include_str!("../../../drama-engine/src/text.rs")] {
        for tag in POINT_TAGS.iter().chain(SCOPED_TAGS) {
            assert!(source.contains(&format!("'{tag}'")) || source.contains(&format!("\"{tag}\"")), "{tag}");
        }
    }
}
