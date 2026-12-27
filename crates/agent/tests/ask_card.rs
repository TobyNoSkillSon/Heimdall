//! The adaptive `ask` card (24 Oct, lab/ask-card/CONTRACT.md §1–2): both call forms, their limits, and the answers that
//! come back to the agent.
use agent::{
    actions::{card_grants, ActionSink, Actions, AskAnswer, AskGrant, AskItem, AskOption, Clicked, Notice, Question, parse_ask},
    delivery::{DeliveryGate, DeliveryPermit},
    mcp_contract::{tools, validate_tool},
};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Sink {
    questions: Mutex<Vec<Question>>,
    delivered: Mutex<Vec<String>>,
}
impl ActionSink for Sink {
    fn notice(&self, _: &Notice, _: &DeliveryPermit) -> Result<()> {
        Ok(())
    }
    fn question(&self, q: &Question, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            self.questions.lock().unwrap().push(q.clone());
            Ok(())
        })
    }
    fn question_closed(&self, _: &str, _: &str, _: &DeliveryPermit) -> Result<()> {
        Ok(())
    }
    fn deliver(&self, _id: &str, text: &str, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            self.delivered.lock().unwrap().push(text.to_owned());
            Ok(())
        })
    }
    fn reload(&self, _: &str, _: &DeliveryPermit) -> Result<()> {
        Ok(())
    }
}

fn setup() -> (tempfile::TempDir, Arc<DeliveryGate>, Actions, Arc<Sink>) {
    let dir = tempfile::tempdir().unwrap();
    let gate = Arc::new(DeliveryGate::new(true));
    let a = Actions::open(&dir.path().join("receipts.db")).unwrap();
    let sink = Arc::new(Sink::default());
    a.attach(sink.clone());
    (dir, gate, a, sink)
}

fn answer(question_id: &str, labels: &[&str], other: Option<&str>) -> AskAnswer {
    AskAnswer {
        question_id: question_id.into(),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        other: other.map(str::to_owned),
    }
}

/// Stale branches (multi-select, with descriptions) and a yes-or-no push, in one card.
fn two_questions() -> Value {
    json!({"questions": [
        {
            "header": "Branches",
            "question": "Which stale branches should the worker delete?",
            "multiSelect": true,
            "options": [
                {"label": "resampler-old", "description": "merged in September"},
                {"label": "resampler-v2", "description": "merged in October"},
                "meter-fix",
                "stash-2024"
            ]
        },
        {"header": "Push", "question": "Push the fix to main?", "options": ["Yes", "No"]}
    ]})
}

#[test]
fn both_call_forms_pass_the_schema_and_the_handler() {
    let legacy = json!({"question": "Install the new build?", "options": ["Yes", "No"]});
    validate_tool("ask", &legacy).unwrap();
    validate_tool("ask", &two_questions()).unwrap();
    let items = parse_ask(&two_questions()).unwrap();
    assert_eq!(items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["q1", "q2"]);
    assert!(items[0].multi_select && items[0].allow_other, "multiSelect as asked, Other on by default");
    assert_eq!(items[0].header.as_deref(), Some("Branches"));
    assert_eq!(items[0].options[0], AskOption { label: "resampler-old".into(), description: Some("merged in September".into()), grant: None });
    assert_eq!(items[0].options[2], AskOption { label: "meter-fix".into(), description: None, grant: None });
    assert!(!items[1].multi_select && items[1].allow_other, "a question with no multiSelect is single select");
    assert_eq!(items[1].header.as_deref(), Some("Push"));
}

#[test]
fn the_legacy_call_is_one_question_with_the_same_card() {
    let items = parse_ask(&json!({"question": "Install the new build?", "options": ["Yes", "No"]})).unwrap();
    assert_eq!(items, vec![AskItem::one("Install the new build?", &["Yes", "No"])]);
    assert!(items[0].allow_other && !items[0].multi_select && items[0].header.is_none());
}

#[test]
fn the_legacy_answer_is_delivered_byte_for_byte_as_before() {
    let (_dir, gate, a, sink) = setup();
    let p = gate.permit().unwrap();
    let q = a.ask("legacy", &[AskItem::one("Install the new build?", &["Yes", "No"])], &p).unwrap();
    assert_eq!(a.answer(&q, "No", &p).unwrap(), Clicked::Delivered);
    assert_eq!(*sink.delivered.lock().unwrap(), vec![format!("Question {q}: Toby clicked No. Question: Install the new build?")]);
    // The same answer through the card's own call is the same line.
    let again = a.ask("legacy-2", &[AskItem::one("Ship it?", &["Yes", "No"])], &p).unwrap();
    assert_eq!(a.answer_card(&again, &[answer("q1", &["Yes"], None)], &p).unwrap(), Clicked::Delivered);
    assert_eq!(sink.delivered.lock().unwrap()[1], format!("Question {again}: Toby clicked Yes. Question: Ship it?"));
}

#[test]
fn a_receipt_written_before_the_card_still_answers_in_its_old_form() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("receipts.db");
    let gate = Arc::new(DeliveryGate::new(true));
    let p = gate.permit().unwrap();
    let sink = Arc::new(Sink::default());
    let a = Actions::open(&path).unwrap();
    a.attach(sink.clone());
    let q = a.ask("old", &[AskItem::one("Ship?", &["Yes", "No"])], &p).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE receipts SET body=? WHERE id=?", rusqlite::params![r#"{"options":["Yes","No"],"question":"Ship?"}"#, q])
        .unwrap();
    assert_eq!(a.answer(&q, "No", &p).unwrap(), Clicked::Delivered);
    assert_eq!(*sink.delivered.lock().unwrap(), vec![format!("Question {q}: Toby clicked No. Question: Ship?")]);
}

#[test]
fn the_limits_reject_what_the_card_cannot_show() {
    let long = |n: usize| "x".repeat(n);
    let cases = [
        ("both forms together", json!({"question": "Q?", "options": ["Yes", "No"], "questions": [{"question": "Q?", "options": ["Yes", "No"]}]})),
        ("five questions", json!({"questions": (0..5).map(|_| json!({"question": "Q?", "options": ["Yes", "No"]})).collect::<Vec<_>>()})),
        ("no questions", json!({"questions": []})),
        ("one option", json!({"questions": [{"question": "Q?", "options": ["Yes"]}]})),
        ("five options", json!({"questions": [{"question": "Q?", "options": ["A", "B", "C", "D", "E"]}]})),
        ("duplicate labels", json!({"questions": [{"question": "Q?", "options": ["Yes", "yes"]}]})),
        ("long header", json!({"questions": [{"header": "Stale branches", "question": "Q?", "options": ["Yes", "No"]}]})),
        ("description over 80", json!({"questions": [{"question": "Q?", "options": [{"label": "Yes", "description": long(81)}, "No"]}]})),
        ("label over 40", json!({"questions": [{"question": "Q?", "options": [long(41), "No"]}]})),
        ("question over 120", json!({"questions": [{"question": long(121), "options": ["Yes", "No"]}]})),
        ("blank question", json!({"questions": [{"question": "   ", "options": ["Yes", "No"]}]})),
        ("legacy option over 24", json!({"question": "Install?", "options": ["Yes", long(25)]})),
        ("legacy duplicate labels", json!({"question": "Install?", "options": ["Yes", "YES"]})),
        ("neither form", json!({})),
    ];
    for (why, args) in cases {
        assert!(validate_tool("ask", &args).is_err(), "{why} must be refused by the schema or the handler: {args}");
        assert!(parse_ask(&args).is_err(), "{why} must be refused by the handler: {args}");
    }
    // An unknown field is refused by the schema alone (the handler reads only the fields it knows).
    assert!(validate_tool("ask", &json!({"questions": [{"question": "Q?", "options": ["Yes", "No"], "colour": "red"}]})).is_err());
    // The limits themselves are exact: 12, 40, 80 and 120 characters pass.
    let edge = json!({"questions": [{"header": long(12), "question": long(120), "options": [{"label": long(40), "description": long(80)}, "No"]}]});
    validate_tool("ask", &edge).unwrap();
}

#[test]
fn a_multi_select_answer_comes_back_keyed_and_in_card_order() {
    let (_dir, gate, a, sink) = setup();
    let p = gate.permit().unwrap();
    let q = a.ask("multi", &parse_ask(&two_questions()).unwrap(), &p).unwrap();
    assert_eq!(sink.questions.lock().unwrap()[0].questions.len(), 2, "the card carries both questions");
    // Answers given out of order still read in card order.
    let answers = [answer("q2", &["No"], None), answer("q1", &["resampler-old", "meter-fix"], None)];
    assert_eq!(a.answer_card(&q, &answers, &p).unwrap(), Clicked::Delivered);
    assert_eq!(
        *sink.delivered.lock().unwrap(),
        vec![format!(
            "Question {q}: Toby answered q1 \"Which stale branches should the worker delete?\": resampler-old, meter-fix\n\
             Question {q}: Toby answered q2 \"Push the fix to main?\": No"
        )]
    );
    assert_eq!(a.ask_answer(&q).unwrap().unwrap().1, "q1: resampler-old, meter-fix\nq2: No");
    assert_eq!(a.state(&q).unwrap(), "answered");
}

#[test]
fn other_is_typed_words_and_only_where_the_question_allows_it() {
    let (_dir, gate, a, sink) = setup();
    let p = gate.permit().unwrap();
    let items = parse_ask(&json!({"questions": [
        {"question": "Which stash?", "multiSelect": true, "options": ["stash-2024", "stash-2023"]},
        {"question": "Keep it?", "allowOther": false, "options": ["Yes", "No"]}
    ]}))
    .unwrap();
    let q = a.ask("other", &items, &p).unwrap();
    // Multi-select: picks and Other together; an Other-only single answer is one answer.
    let answers = [answer("q1", &["stash-2024"], Some("and the one from March")), answer("q2", &["No"], None)];
    assert_eq!(a.answer_card(&q, &answers, &p).unwrap(), Clicked::Delivered);
    assert!(sink.delivered.lock().unwrap()[0].contains(r#"q1 "Which stash?": stash-2024; Other: "and the one from March""#));

    let refused = a.ask("other-no", &items, &p).unwrap();
    let err = a.answer_card(&refused, &[answer("q1", &["stash-2023"], None), answer("q2", &[], Some("maybe"))], &p).unwrap_err();
    assert!(err.to_string().contains("q2 has no Other"), "{err}");
    assert_eq!(a.state(&refused).unwrap(), "shown", "a refused answer leaves the card open");
    let blank = a.answer_card(&refused, &[answer("q1", &[], Some("   ")), answer("q2", &["Yes"], None)], &p).unwrap_err();
    assert!(blank.to_string().contains("Other is 1 to 500 characters"), "{blank}");
}

#[test]
fn an_answer_with_nothing_answered_or_naming_an_option_off_the_card_is_refused() {
    let (_dir, gate, a, _sink) = setup();
    let p = gate.permit().unwrap();
    let q = a.ask("refuse", &parse_ask(&two_questions()).unwrap(), &p).unwrap();
    let nothing = a.answer_card(&q, &[answer("q1", &[], None), answer("q2", &[], None)], &p).unwrap_err();
    assert!(nothing.to_string().contains("ASK_INCOMPLETE"), "{nothing}");
    assert!(a.answer_card(&q, &[], &p).unwrap_err().to_string().contains("ASK_INCOMPLETE"));
    let off_card = a.answer_card(&q, &[answer("q1", &["resampler-v3"], None), answer("q2", &["Yes"], None)], &p).unwrap_err();
    assert!(off_card.to_string().contains("ASK_UNKNOWN_CHOICE"), "{off_card}");
    let stray = a.answer_card(&q, &[answer("q9", &["Yes"], None), answer("q2", &["Yes"], None)], &p).unwrap_err();
    assert!(stray.to_string().contains("ASK_UNKNOWN_QUESTION"), "{stray}");
    let twice = a.answer_card(&q, &[answer("q2", &["Yes"], None), answer("q2", &["No"], None)], &p).unwrap_err();
    assert!(twice.to_string().contains("one answer per question"), "{twice}");
    // q1 is multi-select (any number, at least one); q2 is single select (exactly one).
    let single_picked_twice = a.answer_card(&q, &[answer("q1", &["meter-fix"], None), answer("q2", &["Yes", "No"], None)], &p).unwrap_err();
    assert!(single_picked_twice.to_string().contains("q2 takes one answer"), "{single_picked_twice}");
    // Still open: the whole answer lands once it is complete and right.
    assert_eq!(a.state(&q).unwrap(), "shown");
    assert_eq!(a.answer_card(&q, &[answer("q1", &["meter-fix"], None), answer("q2", &["Yes"], None)], &p).unwrap(), Clicked::Delivered);
}

/// Bug note 2026-11-02T16-27-21: Toby ticked one question of two and could not send. Send now goes with what he
/// answered; the agent hears which question he left unanswered, by id, whether its answer is empty or absent.
#[test]
fn a_card_sent_with_some_questions_answered_tells_the_agent_which_were_left() {
    let (_dir, gate, a, sink) = setup();
    let p = gate.permit().unwrap();
    let q = a.ask("partial", &parse_ask(&two_questions()).unwrap(), &p).unwrap();
    assert_eq!(a.answer_card(&q, &[answer("q1", &["meter-fix"], None), answer("q2", &[], None)], &p).unwrap(), Clicked::Delivered);
    let delivered = sink.delivered.lock().unwrap()[0].clone();
    assert!(delivered.contains(r#"q1 "Which stale branches should the worker delete?": meter-fix"#), "{delivered}");
    assert!(delivered.contains(&format!("Question {q}: Toby left q2 ")) && delivered.ends_with("unanswered"), "{delivered}");
    assert_eq!(a.ask_answer(&q).unwrap().unwrap().1, "q1: meter-fix\nq2: (unanswered)");
    assert_eq!(a.state(&q).unwrap(), "answered");

    let absent = a.ask("partial-absent", &parse_ask(&two_questions()).unwrap(), &p).unwrap();
    assert_eq!(a.answer_card(&absent, &[answer("q2", &["Yes"], None)], &p).unwrap(), Clicked::Delivered);
    let delivered = sink.delivered.lock().unwrap()[1].clone();
    assert!(delivered.contains(&format!("Question {absent}: Toby left q1 ")) && delivered.contains(r#"q2 ""#), "{delivered}");
}

#[test]
fn a_spoken_close_still_ends_a_multi_question_card_and_a_later_send_does_nothing() {
    let (_dir, gate, a, _sink) = setup();
    let p = gate.permit().unwrap();
    let q = a.ask("voice", &parse_ask(&two_questions()).unwrap(), &p).unwrap();
    assert_eq!(a.close(&q, "not that one, leave them", &p).unwrap(), agent::actions::Closed::Closed);
    assert_eq!(a.answer_card(&q, &[answer("q1", &["meter-fix"], None), answer("q2", &["Yes"], None)], &p).unwrap(), Clicked::ClosedByVoice);
    assert_eq!(a.ask_answer(&q).unwrap().unwrap().1, "not that one, leave them");
    assert_eq!(a.ask_click(&q).unwrap(), None);
}

#[test]
fn a_single_choice_still_stores_its_bare_label_for_t3_confirmations() {
    let (_dir, gate, a, _sink) = setup();
    let p = gate.permit().unwrap();
    let q = a.ask("confirm", &[AskItem::one("Delete project 'Vella'?", &["Yes", "No"])], &p).unwrap();
    a.answer_card(&q, &[answer("q1", &["Yes"], None)], &p).unwrap();
    assert_eq!(a.ask_click(&q).unwrap(), Some(("Delete project 'Vella'?".to_owned(), "Yes".to_owned())));
}

#[test]
fn the_ask_tool_describes_the_one_adaptive_card() {
    let list = tools();
    let ask = list.as_array().unwrap().iter().find(|t| t["name"] == "ask").unwrap();
    let description = ask["description"].as_str().unwrap();
    for part in ["questions", "multiSelect", "allowOther", "Option+digit", "q1, q2", "legacy question+options"] {
        assert!(description.contains(part), "{part} missing from {description}");
    }
    assert_eq!(ask["inputSchema"]["additionalProperties"], false);
}

/// Bug notes 2026-11-03T23-04-19 and 2026-11-03T18-04-11: an option can carry a grant for the deny-list hook, naming
/// exact paths or login items, which the island draws in full under the option (4 Nov evening); only his own pointer's
/// pick of that option grants it, and such a card takes only a click.
#[test]
#[cfg_attr(feature = "t3-identity", ignore = "depends on Heimdall's home folder: the personal profile's ~/Vault on this Mac, ~ for a fresh Heimdall T3, where a direct child of home is too broad to grant")]
fn an_option_grants_only_what_the_card_names() {
    let card = |grant: Value, description: &str| json!({"questions": [{"question": "Delete the old T3 Code copies (1.6 GB)?", "options": [
        {"label": "Delete nightly", "description": description, "grant": grant}, "Keep them"]}]});
    let ok = card(json!({"delete": ["~/Backups/T3 Code (Nightly).app", "~/.t3-backup-before-nightly-20261005"]}), "~/Backups/T3 Code (Nightly).app, ~/.t3-backup-before-nightly-20261005");
    // The schema offers a grant in every edition since 4 Dec (grants on); the handler checks it either way.
    assert_eq!(heimdall_emergency::grants::status(), "grants: on");
    let checked = validate_tool("ask", &ok);
    assert_eq!(checked.is_ok(), heimdall_emergency::grants::ENABLED, "{checked:?}");
    // The card draws each grant itself, so the text need not repeat a path (it used to have to, when the island cut it).
    let long = "~/Library/Application Support/t3code-nightly/sessions/2026-10-05 before the nightly migration/state.sqlite";
    let drawn = parse_ask(&card(json!({"delete": [long]}), "Frees 1.6 GB")).unwrap();
    assert_eq!(drawn[0].options[0].grant.as_ref().unwrap().delete, vec![long.to_string()]);
    // Review 4 Nov evening: a question's grants must fit the window (18 lines of 56 characters; a delete list scrolls
    // in a window of 12 since 17 Nov), else the card could hide part of what a click approves.
    let eight: Vec<String> = (0..8).map(|k| format!("~/Backups/old-copy-{k}.app")).collect();
    assert!(parse_ask(&card(json!({"delete": eight}), "x")).is_ok());
    let tall: Vec<String> = (0..5).map(|k| format!("~/Backups/{}-{k}", "a".repeat(60))).collect();
    assert!(parse_ask(&card(json!({"delete": tall.clone()}), "x")).is_ok(), "a long list scrolls in its well");
    let two_lists = json!({"questions": [{"question": "Delete both?", "options": [
        {"label": "These", "grant": {"delete": tall}}, {"label": "Those", "grant": {"delete": (0..5).map(|k| format!("~/Other/{}-{k}", "b".repeat(60))).collect::<Vec<_>>()}}]}]});
    let e = parse_ask(&two_lists).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT") && e.contains("at most 18 lines") && e.contains("one batch"), "{e}");
    let items = parse_ask(&ok).unwrap();
    assert_eq!(items[0].options[0].grant.as_ref().unwrap().delete.len(), 2);
    assert_eq!(items[0].options[1].grant, None);
    for (grant, description, why) in [
        (json!({"delete": ["~/Documents"]}), "x", "a home main folder"),
        (json!({"delete": ["~/Backups/x", "~/Backups/x"]}), "x", "the same path twice"),
        (json!({"delete": ["~/Backups/*"]}), "Backups/*", "a wildcard"),
        (json!({"delete": ["~/Backups/../Documents"]}), "x", "a dot-dot"),
        (json!({"delete": ["~/$OLD"]}), "x", "a variable"),
        (json!({"loginItems": ["x\" & delete every login item & \""]}), "x", "a quote in a login item"),
        (json!({"delete": ["~/Library"]}), "Library", "too broad"),
        (json!({"delete": ["Backups/x"]}), "x", "relative"),
        (json!({}), "x", "empty"),
    ] {
        let e = parse_ask(&card(grant.clone(), description)).unwrap_err().to_string();
        assert!(e.starts_with("ASK_BAD_GRANT"), "{why}: {grant} -> {e}");
    }
    // Bug note 2026-11-10T16-13-07: a launch agent's plist is refused before the card is shown, in plain words, rather
    // than offering a click the deny list cannot honour.
    let e = parse_ask(&card(json!({"delete": ["~/.friend-gateway", "~/Library/LaunchAgents/com.toby.friend-gateway.caddy.plist"]}), "x")).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT") && e.contains("is a launch agent") && e.contains("cannot be granted"), "{e}");
    let login = parse_ask(&card(json!({"loginItems": ["swiftpm-testing-helper"]}), "removes swiftpm-testing-helper")).unwrap();
    assert_eq!(login[0].options[0].grant.as_ref().unwrap().login_items, vec!["swiftpm-testing-helper".to_string()]);

    let picked = [answer("q1", &["Delete nightly"], None)];
    let grants = card_grants(&items, &picked, &picked);
    assert_eq!(grants.len(), 1);
    assert_eq!((grants[0].0.as_str(), grants[0].1.as_str()), ("q1", "Delete nightly"));
    assert!(card_grants(&items, &[answer("q1", &["Keep them"], None)], &[answer("q1", &["Keep them"], None)]).is_empty());
    assert!(card_grants(&items, &[answer("q1", &[], Some("Delete nightly"))], &picked).is_empty(), "typed Other never grants");
    // Only his own pointer's pick (the island's `by_hand`): a key, his voice, an accessibility press or a posted event
    // answers the card but grants nothing; a hand pick not in the answer grants nothing either.
    assert!(card_grants(&items, &picked, &[]).is_empty(), "picked, but not by hand");
    assert!(card_grants(&items, &picked, &[answer("q2", &["Delete nightly"], None)]).is_empty(), "by hand on another question");
    assert!(card_grants(&items, &[answer("q1", &["Keep them"], None)], &picked).is_empty(), "by hand but not the answer");
    let _: AskGrant = grants[0].2.clone();

    // Only a click answers it: his voice leaves the card open, also after a restart (review 4 Nov).
    let (dir, gate, a, _sink) = setup();
    let p = gate.permit().unwrap();
    let id = a.ask("grant-card", &items, &p).unwrap();
    assert!(a.needs_click(&id));
    assert!(Actions::open(&dir.path().join("receipts.db")).unwrap().needs_click(&id), "decided by the card, not by memory");
    let plain = a.ask("plain-card", &parse_ask(&two_questions()).unwrap(), &p).unwrap();
    assert!(!a.needs_click(&plain));
}

/// Bug notes 2026-11-04T18-59-48 and 2026-11-04T23-37-22: the relay put the path in the question of a short card,
/// which grants nothing. The schema's `grant` says how to use it (personal edition), and the short form refuses a
/// grant with where it goes.
#[test]
fn the_grant_field_says_how_to_use_it_and_the_short_form_points_to_it() {
    let list = tools();
    let ask = list.as_array().unwrap().iter().find(|t| t["name"] == "ask").unwrap();
    let grant = &ask["inputSchema"]["properties"]["questions"]["items"]["properties"]["options"]["items"]["oneOf"][1]["properties"]["grant"];
    if heimdall_emergency::grants::ENABLED {
        let d = grant["description"].as_str().expect("grant describes its use");
        for part in ["Click-only deny-list grant", "questions form only", "30m window", "up to 64", "loginItems", "launchAgent"] {
            assert!(d.contains(part), "{part} missing from {d}");
        }
    } else {
        assert!(grant.is_null(), "no grant in the public edition");
    }
    let short = json!({"question": "Delete /Users/t/Applications/Arsenal.app.previous?", "options": [{"label": "Delete it", "grant": {"delete": ["/Users/t/Applications/Arsenal.app.previous"]}}, "Keep"]});
    let e = parse_ask(&short).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT") && e.contains("questions"), "{e}");
    let e = validate_tool("ask", &short).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT"), "the server says where a grant goes: {e}");
    let full = json!({"questions": [{"question": "Delete the old Arsenal copy (56 MB)?", "options": [{"label": "Delete it", "grant": {"delete": ["~/Applications/Arsenal.app.previous"]}}, "Keep"]}]});
    assert_eq!(parse_ask(&full).unwrap()[0].options[0].grant.as_ref().unwrap().delete, vec!["~/Applications/Arsenal.app.previous".to_string()]);
    assert_eq!(validate_tool("ask", &full).is_ok(), heimdall_emergency::grants::ENABLED);
}

/// Bug note 2026-11-04T23-01-22: an option can grant one new keychain file for signing (the hook's
/// `grants::grant_keychain`). Exactly one path, as text; never the login keychain, a file that exists, a relative
/// path, a hidden character or one too long to draw. It is drawn with the grant's other lines, so it counts toward them.
#[test]
fn an_option_grants_one_new_keychain_file_only() {
    let card = |grant: Value| json!({"questions": [{"question": "Set up the release signing keychain?", "options": [
        {"label": "Set it up", "grant": grant}, "Not now"]}]});
    let fresh = format!("~/Library/Keychains/heimdall-ask-test-{}.keychain-db", std::process::id());
    let ok = card(json!({"keychain": fresh}));
    assert_eq!(validate_tool("ask", &ok).is_ok(), heimdall_emergency::grants::ENABLED, "the schema offers it with the grant");
    let items = parse_ask(&ok).unwrap();
    assert_eq!(items[0].options[0].grant, Some(AskGrant { keychain: Some(fresh.clone()), ..Default::default() }));
    let picked = [answer("q1", &["Set it up"], None)];
    assert_eq!(card_grants(&items, &picked, &picked)[0].2.keychain.as_deref(), Some(fresh.as_str()), "the writer gets it");
    assert!(card_grants(&items, &picked, &[]).is_empty(), "never without his own click");
    // Beside deletes on the same option.
    let both = parse_ask(&card(json!({"keychain": fresh, "delete": ["~/Backups/old-signing"]}))).unwrap();
    assert_eq!(both[0].options[0].grant.as_ref().unwrap().delete, vec!["~/Backups/old-signing".to_string()]);

    // A file that exists, inside a Vault project when the test's scratch folder is one (the worktree's target).
    let scratch = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("ask-keychain-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let scratch = std::fs::canonicalize(&scratch).unwrap();
    let existing = scratch.join("existing.keychain-db");
    std::fs::write(&existing, b"x").unwrap();
    let in_project = scratch.strip_prefix(heimdall_home::home_dir().join("Projects")).is_ok();
    let e = parse_ask(&card(json!({"keychain": existing.display().to_string()}))).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT"), "{e}");
    if in_project {
        assert!(e.contains("already exists"), "{e}");
        assert!(parse_ask(&card(json!({"keychain": scratch.join("new.keychain-db").display().to_string()}))).is_ok(), "a new one in a project");
    }
    let _ = std::fs::remove_dir_all(&scratch);

    let long = format!("~/Library/Keychains/{}.keychain-db", "a".repeat(1100));
    let tall = format!("~/Library/Keychains/{}.keychain-db", "a".repeat(990));
    for (grant, why) in [
        (json!({"keychain": "~/Library/Keychains/login.keychain-db"}), "the login keychain"),
        (json!({"keychain": "/Users/t/Library/Keychains/LOGIN.keychain-db"}), "the login keychain in other case"),
        (json!({"keychain": "~/Library/Keychains/System.keychain-db"}), "macOS's own"),
        (json!({"keychain": "Library/Keychains/x.keychain-db"}), "relative"),
        (json!({"keychain": "x.keychain-db"}), "a bare name"),
        (json!({"keychain": "~/Library/Keychains/x\u{200B}.keychain-db"}), "a zero-width space"),
        (json!({"keychain": "~/Library/Keychains/x\u{202E}bd-niahcyek.keychain-db"}), "a direction mark"),
        (json!({"keychain": "~/Library/Keychains/x\t.keychain-db"}), "a tab"),
        (json!({"keychain": long}), "too long for the hook"),
        (json!({"keychain": tall}), "too long to draw in 18 lines"),
        (json!({"keychain": ["~/Library/Keychains/a.keychain-db"]}), "a list"),
        (json!({"keychain": ""}), "empty"),
        (json!({"keychain": "~/Library/Keychains/$NAME.keychain-db"}), "a variable"),
        (json!({"keychain": "~/Library/Keychains/../x.keychain-db"}), "a dot-dot"),
        (json!({"keychain": "~/Library/Keychains/sub/x.keychain-db"}), "a folder below"),
        (json!({"keychain": "~/Library/Keychains/x.keychain"}), "not a .keychain-db"),
        (json!({"keychain": "/tmp/x.keychain-db"}), "outside the Keychains and the Vault's projects"),
        (json!({"keychains": "~/Library/Keychains/x.keychain-db"}), "an unknown key"),
    ] {
        let e = parse_ask(&card(grant.clone())).unwrap_err().to_string();
        assert!(e.starts_with("ASK_BAD_GRANT"), "{why}: {grant} -> {e}");
    }
}

/// Night 8 Nov log sweep, finding 8: "arguments.options: string length outside bounds" (7 Nov 13:12) did not say
/// which limit "Leave it for the fix round" broke. The error names its length, the limit and the short form's word
/// rule; any other string field names its own limit.
#[test]
fn a_length_error_names_the_limit() {
    let e = validate_tool("ask", &json!({"question": "Restart now?", "options": ["Restart Heimdall", "Leave it for the fix round"]})).unwrap_err().to_string();
    assert!(e.starts_with("arguments.options: 26 characters; the limit is 1 to 24"), "{e}");
    assert!(e.contains("one to three words"), "{e}");
    let long = "Q".repeat(121);
    let e = validate_tool("ask", &json!({"question": long, "options": ["Yes", "No"]})).unwrap_err().to_string();
    assert_eq!(e, "arguments.question: 121 characters; the limit is 1 to 120");
}

/// Bug note 2026-11-17T12-10-53 (Toby, clearing the model cache: "There should be more than four."): a reviewed batch
/// of one folder's children is one card. Up to 64 paths, each exact and right inside one narrow folder; never a home,
/// top-level or protected folder, a path outside it or a wildcard; the grant covers exactly those paths.
#[test]
fn a_reviewed_batch_of_forty_cache_folders_is_one_card() {
    let hub = "~/.cache/huggingface/hub";
    let names: Vec<String> = (0..40).map(|k| format!("models--mlx-community--Qwen3-Coder-30B-A3B-Instruct-{k}bit-DWQ-lr5e-6")).collect();
    let card = |grant: Value| json!({"questions": [{"question": "Delete these 40 cached models?", "options": [
        {"label": "Delete all 40", "grant": grant}, "Keep them"]}]});
    // As names inside the folder, and as the same exact paths in full: one card either way.
    let by_name = card(json!({"folder": hub, "delete": names}));
    let full: Vec<String> = names.iter().map(|n| format!("{hub}/{n}")).collect();
    assert!(full[0].chars().count() > 90, "each path as long as the bug note's");
    assert_eq!(validate_tool("ask", &by_name).is_ok(), heimdall_emergency::grants::ENABLED);
    let items = parse_ask(&by_name).unwrap();
    let grant = items[0].options[0].grant.clone().unwrap();
    assert_eq!(grant.delete, full, "exactly the 40 paths, nothing else");
    assert_eq!(grant.folder.as_deref(), Some(hub));
    assert_eq!(parse_ask(&card(json!({"delete": full.clone()}))).unwrap()[0].options[0].grant.as_ref().unwrap().delete, full);
    let picked = [answer("q1", &["Delete all 40"], None)];
    let granted = card_grants(&items, &picked, &picked);
    assert_eq!(granted.len(), 1, "one click");
    assert_eq!(granted[0].2.delete.len(), 40);
    assert!(!granted[0].2.delete.iter().any(|p| p == hub), "never the folder itself");
    // Up to 64; a 65th is refused.
    let many = |n: usize| card(json!({"folder": hub, "delete": (0..n).map(|k| format!("models--x--m{k}")).collect::<Vec<_>>()}));
    assert!(parse_ask(&many(64)).is_ok());
    assert!(parse_ask(&many(65)).unwrap_err().to_string().starts_with("ASK_BAD_GRANT"));
    for (grant, why) in [
        (json!({"folder": hub, "delete": ["models--a", "~/.cache/other/models--b"]}), "a path outside the folder"),
        (json!({"folder": hub, "delete": ["models--a", "~/.cache/huggingface/hub/models--b/blobs"]}), "a path below a child"),
        (json!({"folder": hub, "delete": ["models--a", "../models--b"]}), "a dot-dot name"),
        (json!({"folder": hub, "delete": ["models--a", "sub/models--b"]}), "a name with a slash"),
        (json!({"folder": hub, "delete": ["models--*"]}), "a wildcard name"),
        (json!({"folder": hub, "delete": ["models--a", "models--a"]}), "a name twice"),
        (json!({"folder": "~/.cache/huggingface/*", "delete": ["models--a"]}), "a wildcard folder"),
        (json!({"folder": "~", "delete": ["old-a", "old-b"]}), "the home folder"),
        (json!({"folder": "~/", "delete": ["old-a", "old-b"]}), "the home folder with a slash"),
        (json!({"folder": "/Users", "delete": ["someone"]}), "a folder of homes"),
        (json!({"folder": "/Applications", "delete": ["Old.app", "Older.app"]}), "a top-level folder"),
        (json!({"folder": "/", "delete": ["tmp"]}), "the root"),
        (json!({"folder": "~/Library", "delete": ["Caches", "Logs"]}), "a folder of protected folders"),
        (json!({"folder": "$HOME/.cache", "delete": ["x"]}), "a variable folder"),
        (json!({"folder": hub, "delete": []}), "a folder with nothing in it"),
        (json!({"folder": hub}), "a folder alone"),
    ] {
        let e = parse_ask(&card(grant.clone())).unwrap_err().to_string();
        assert!(e.starts_with("ASK_BAD_GRANT"), "{why}: {grant} -> {e}");
    }
    // Without a batch folder, at most 8 paths stand alone (each drawn whole).
    let loose: Vec<String> = (0..9).map(|k| format!("~/Backups-{k}/old.app")).collect();
    let e = parse_ask(&card(json!({"delete": loose}))).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT") && e.contains("outside a batch"), "{e}");
    // Review 18 Nov: only one folder's names scroll, its folder and the loose paths beside it always drawn. Several
    // batch folders are drawn whole, so their list must fit the window of 12 lines.
    let two = |n: usize| (0..n).map(|k| format!("~/.cache/a/m{k}")).chain((0..n).map(|k| format!("~/.cache/b/m{k}"))).collect::<Vec<_>>();
    assert!(parse_ask(&card(json!({"delete": two(3)}))).is_ok(), "two small batches fit");
    let e = parse_ask(&card(json!({"delete": two(6)}))).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT") && e.contains("only one folder's names may scroll"), "{e}");
    let mut one: Vec<String> = (0..30).map(|k| format!("{hub}/models--x--m{k}")).collect();
    one.extend(["~/Backups/T3 Code (Nightly).app".to_string(), "/Volumes/Archive/old-renders/2026-10".to_string()]);
    assert!(parse_ask(&card(json!({"delete": one}))).is_ok(), "one batch scrolls beside loose paths");
}

// ---- night1126 mic-neon-cards ----
/// Bug note 2026-11-23T21-16-48 (Toby, 23 Nov 21:16: "I had no idea that you even asked me that"): both call forms take
/// one line of context for the card, under the question; its spaces and breaks fold to one line, blank is none, and
/// more than a line's worth is refused with the limit named.
#[test]
fn a_question_takes_one_line_of_context_in_both_forms() {
    let legacy = json!({"question": "Send your GAMA GYM application answers?", "context": "Your three answers go to\n their recruiter  by email.", "options": ["Send them", "Don't send"]});
    validate_tool("ask", &legacy).unwrap();
    let items = parse_ask(&legacy).unwrap();
    assert_eq!(items[0].context.as_deref(), Some("Your three answers go to their recruiter by email."));
    let form = json!({"questions": [{"question": "Push the branch?", "context": "The worker's three commits reach GitHub.", "options": ["Push", "Keep local"]}]});
    validate_tool("ask", &form).unwrap();
    assert_eq!(parse_ask(&form).unwrap()[0].context.as_deref(), Some("The worker's three commits reach GitHub."));
    assert_eq!(parse_ask(&json!({"question": "Install?", "context": "  ", "options": ["Yes", "No"]})).unwrap()[0].context, None);
    assert_eq!(parse_ask(&json!({"question": "Install?", "options": ["Yes", "No"]})).unwrap()[0].context, None, "none asked, none drawn");
    let long = "x".repeat(101);
    let e = parse_ask(&json!({"questions": [{"question": "Install?", "context": long, "options": ["Yes", "No"]}]})).unwrap_err();
    assert!(format!("{e:#}").contains("questions[1].context: one line of up to 100 characters"), "{e:#}");
    // An older receipt without the field still reads.
    let old: AskItem = serde_json::from_value(json!({"id": "q1", "question": "Install?", "options": [{"label": "Yes"}, {"label": "No"}]})).unwrap();
    assert_eq!(old.context, None);
}
// ---- end night1126 mic-neon-cards ----

/// Bug note 2026-11-30T15-01-46 (night1201 system): an option can name one of the user's own launch agents, by label
/// and plist, so his one click removes it fully; a plist under `delete` still points to it, and a launch daemon or a
/// system-wide agent is refused before the card is shown. Bug note 2026-11-30T13-19-30: the transcript prune is one
/// option, "once" or "daily".
/// night1213 grant-tcc (bug note 2026-12-12T19-52-07): Toby's "Yes, clear it" on a card resetting Vella's
/// Accessibility entry reaches the grant writer as one service and one app; All or no bundle id is refused at the card.
#[test]
fn an_option_names_one_apps_privacy_reset() {
    let card = |grant: Value| json!({"questions": [{"question": "Clear Vella's broken Accessibility entry?", "options": [
        {"label": "Yes, clear it", "grant": grant}, "Leave it"]}]});
    let ok = card(json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.dictation"}}));
    assert_eq!(validate_tool("ask", &ok).is_ok(), heimdall_emergency::grants::ENABLED, "the schema offers it with the grant");
    let items = parse_ask(&ok).unwrap();
    let t = items[0].options[0].grant.as_ref().unwrap().tcc_reset.clone().unwrap();
    assert_eq!((t.service.as_str(), t.bundle.as_str()), ("Accessibility", "dev.vella.dictation"));
    let picked = [answer("q1", &["Yes, clear it"], None)];
    assert!(card_grants(&items, &picked, &picked)[0].2.tcc_reset.is_some(), "the writer gets it");
    assert!(card_grants(&items, &picked, &[]).is_empty(), "never without his own click");
    for (bad, why) in [
        (json!({"tccReset": {"service": "All", "bundle": "dev.vella.dictation"}}), "every service"),
        (json!({"tccReset": {"service": "Accessibility"}}), "no bundle id: every app"),
        (json!({"tccReset": {"service": "Accessibility", "bundle": ""}}), "an empty bundle id"),
        (json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.*"}}), "a wildcard"),
        (json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.dictation", "all": true}}), "an unknown key"),
        (json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.dictation", "thread": "a\nb"}}), "a thread id with a new line"),
        (json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.dictation", "thread": "thread-a"},
            "launchAgent": {"label": "local.x", "plist": "~/Library/LaunchAgents/local.x.plist", "thread": "thread-b"}}), "two sessions on one option"),
        // Second review of ba387d292: an omitted thread is the relay's, so these are two sessions too.
        (json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.dictation", "thread": "thread-a"},
            "launchAgent": {"label": "local.x", "plist": "~/Library/LaunchAgents/local.x.plist"}}), "a launch agent for the relay beside a reset for thread-a"),
        (json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.dictation"},
            "launchAgent": {"label": "local.x", "plist": "~/Library/LaunchAgents/local.x.plist", "thread": "thread-b"}}), "a reset for the relay beside a launch agent for thread-b"),
    ] {
        let e = parse_ask(&card(bad.clone())).unwrap_err().to_string();
        assert!(e.starts_with("ASK_BAD_GRANT"), "{why}: {bad} -> {e}");
    }
    // Review of fa3ed5fb3: it holds only for one session, as a launch agent's: the thread that will run it (a worker's),
    // or the relay's own when omitted (filled in at the click).
    assert_eq!(t.thread, None);
    let worker = card(json!({"tccReset": {"service": "Accessibility", "bundle": "dev.vella.dictation", "thread": "thread-vella"}}));
    assert_eq!(validate_tool("ask", &worker).is_ok(), heimdall_emergency::grants::ENABLED, "the schema offers its thread");
    let items = parse_ask(&worker).unwrap();
    assert_eq!(items[0].options[0].grant.as_ref().unwrap().tcc_reset.as_ref().unwrap().thread.as_deref(), Some("thread-vella"));
    // Second review of ba387d292: the grant writer binds each part to its own session, an omitted one to the relay's
    // (a launch agent naming none beside a reset naming thread X was bound to X).
    let relay = Some("thread-relay".to_owned());
    let agent = |thread: Option<&str>| agent::actions::AskLaunchAgent { label: "local.x".into(), plist: "/Users/t/Library/LaunchAgents/local.x.plist".into(), thread: thread.map(str::to_owned) };
    let reset = |thread: Option<&str>| agent::actions::AskTccReset { service: "Accessibility".into(), bundle: "dev.vella.dictation".into(), thread: thread.map(str::to_owned) };
    let grant = |a: Option<agent::actions::AskLaunchAgent>, t: Option<agent::actions::AskTccReset>| agent::actions::AskGrant { launch_agent: a, tcc_reset: t, ..Default::default() };
    assert!(grant(Some(agent(None)), Some(reset(Some("thread-x")))).session(relay.clone()).is_err());
    assert!(grant(Some(agent(Some("thread-x"))), Some(reset(None))).session(relay.clone()).is_err());
    assert_eq!(grant(Some(agent(None)), Some(reset(None))).session(relay.clone()), Ok(relay.clone()));
    assert_eq!(grant(Some(agent(Some("thread-x"))), Some(reset(Some("thread-x")))).session(relay.clone()), Ok(Some("thread-x".into())));
    assert_eq!(grant(Some(agent(None)), None).session(relay.clone()), Ok(relay.clone()));
    assert_eq!(grant(None, Some(reset(Some("thread-x")))).session(relay.clone()), Ok(Some("thread-x".into())));
    // A card naming the relay's thread outright beside an omitted one is one session.
    assert_eq!(grant(Some(agent(None)), Some(reset(Some("thread-relay")))).session(relay.clone()), Ok(relay));
}

#[test]
fn an_option_names_a_launch_agent_or_the_transcript_prune() {
    let card = |grant: Value| json!({"questions": [{"question": "Remove Agon's idle Ghidra launch agent?", "options": [
        {"label": "Remove it", "grant": grant}, "Keep it"]}]});
    let home = std::env::var("HOME").unwrap();
    let ok = card(json!({"launchAgent": {"label": "local.eu4rust.ghidra-mcp", "plist": "~/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist", "thread": "thread-agon"}}));
    assert_eq!(validate_tool("ask", &ok).is_ok(), heimdall_emergency::grants::ENABLED, "the schema offers it with the grant");
    let items = parse_ask(&ok).unwrap();
    let a = items[0].options[0].grant.as_ref().unwrap().launch_agent.clone().unwrap();
    assert_eq!((a.label.as_str(), a.plist.clone(), a.thread.as_deref()), ("local.eu4rust.ghidra-mcp", format!("{home}/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist"), Some("thread-agon")));
    let picked = [answer("q1", &["Remove it"], None)];
    assert!(card_grants(&items, &picked, &picked)[0].2.launch_agent.is_some(), "the writer gets it");
    assert!(card_grants(&items, &picked, &[]).is_empty(), "never without his own click");
    // Under delete it is still refused, and the refusal names the launch-agent grant.
    let e = parse_ask(&card(json!({"delete": ["~/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist"]}))).unwrap_err().to_string();
    assert!(e.starts_with("ASK_BAD_GRANT") && e.contains("grant.launchAgent"), "{e}");
    for (bad, why) in [
        (json!({"launchAgent": {"label": "com.x", "plist": "/Library/LaunchDaemons/com.x.plist"}}), "a launch daemon"),
        (json!({"launchAgent": {"label": "com.x", "plist": "/Library/LaunchAgents/com.x.plist"}}), "a system-wide agent"),
        (json!({"launchAgent": {"label": "com.x; rm -rf ~", "plist": "~/Library/LaunchAgents/com.x.plist"}}), "a label that is not one"),
        (json!({"launchAgent": {"label": "com.x"}}), "no plist"),
        (json!({"launchAgent": {"label": "com.x", "plist": "~/Library/LaunchAgents/com.x.plist", "load": true}}), "an unknown key"),
        (json!({"pruneTranscripts": "weekly"}), "an unknown prune"),
        (json!({"pruneTranscripts": true}), "not text"),
    ] {
        let e = parse_ask(&card(bad.clone())).unwrap_err().to_string();
        assert!(e.starts_with("ASK_BAD_GRANT"), "{why}: {bad} -> {e}");
    }
    for mode in ["once", "daily"] {
        let prune = card(json!({"pruneTranscripts": mode}));
        // The transcript prune's grant is the personal edition's: the public schema does not offer it (4 Dec).
        assert_eq!(validate_tool("ask", &prune).is_ok(), heimdall_emergency::grants::ENABLED && !cfg!(feature = "public"));
        assert_eq!(parse_ask(&prune).unwrap()[0].options[0].grant.as_ref().unwrap().prune_transcripts.as_deref(), Some(mode));
    }
}
