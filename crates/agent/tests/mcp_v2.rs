use agent::{
    actions::{ActionSink, Actions, AskItem, Notice, Question},
    delivery::{DeliveryGate, DeliveryPermit},
    mcp_contract::{tools, validate_tool, TEXT_BYTES},
};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc, Mutex};
#[test]
fn full_catalog_schema_snapshot() {
    // `MCP_SCHEMA_WRITE=1` writes the fixture from the catalog instead of checking it (then read the diff).
    if std::env::var_os("MCP_SCHEMA_WRITE").is_some() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp-v2-schema.json");
        std::fs::write(path, serde_json::to_string_pretty(&agent::mcp_contract::templates()).unwrap() + "\n").unwrap();
        return;
    }
    let mut expected: Value =
        serde_json::from_str(include_str!("fixtures/mcp-v2-schema.json")).unwrap();
    // The public edition's catalog is the same without `bug_note` (docs/personal/bugs.md).
    if cfg!(feature = "public") { expected.as_array_mut().unwrap().retain(|t| t["name"] != "bug_note"); }
    // Nor `phone_show`: the phone endpoint is personal only (docs/personal/remote.md, docs/editions.md).
    if cfg!(feature = "public") { expected.as_array_mut().unwrap().retain(|t| t["name"] != "phone_show"); }
    // Nor `gaze` (camera and gaze, night 1120): the camera is personal only (docs/personal/gaze.md).
    if cfg!(feature = "public") { expected.as_array_mut().unwrap().retain(|t| t["name"] != "gaze"); }
    // Nor the persona tools (persona agents, 23 Nov): personal only, never in the public edition.
    if cfg!(feature = "public") { expected.as_array_mut().unwrap().retain(|t| t["name"] != "persona_start" && t["name"] != "persona_end" && t["name"] != "persona_message"); }
    // The account of crew_change is the relay-only agent's alone: only it has the engine that moves one (review 22 Nov N12).
    if cfg!(feature = "relay-only") {
        let t = expected.as_array_mut().unwrap().iter_mut().find(|t| t["name"] == "crew_change").expect("crew_change");
        t["inputSchema"]["properties"]["account"] = serde_json::json!({"type":"string","minLength":1,"maxLength":128});
        let catalog = agent::mcp_contract::templates();
        let real = serde_json::to_value(&catalog).unwrap();
        let said = real.as_array().unwrap().iter().find(|x| x["name"] == "crew_change").unwrap()["description"].clone();
        // Their shared words, then the account's.
        assert!(said.as_str().unwrap().starts_with(&format!("{} account: T3 provider instance", t["description"].as_str().unwrap())), "{said}");
        t["description"] = said;
    }
    // Grants are on in every edition since 4 Dec; the public one leaves out the transcript prune's grant and its words
    // (the personal section beginning at ` pruneTranscripts "once"`; `agent::mcp_contract::GRANT_NIGHT1201`).
    if cfg!(feature = "public") {
        let ask = expected.as_array_mut().unwrap().iter_mut().find(|t| t["name"] == "ask").unwrap();
        let grant = &mut ask["inputSchema"]["properties"]["questions"]["items"]["properties"]["options"]["items"]["oneOf"][1]["properties"]["grant"];
        grant["properties"].as_object_mut().expect("the fixture's grant").remove("pruneTranscripts").expect("the fixture's prune grant");
        let said = grant["description"].as_str().expect("the grant's description").to_owned();
        let cut = said.find(" pruneTranscripts \"once\"").expect("the prune grant's words");
        let shared = said[cut..].find(" tccReset {").expect("shared privacy grant after prune");
        grant["description"] = Value::String(format!("{}{}", &said[..cut], &said[cut + shared..]));
    }
    // Nor `reply_to` (the phone's reply route) or the personal edition's voice Drama 3, and its
    // delegate_task default is the user's own providers, not a named model.
    if cfg!(feature = "public") {
        for t in expected.as_array_mut().unwrap().iter_mut() {
            match t["name"].as_str().unwrap() {
                // Nor Loki's keys (private mode, personal only).
                "settings" => {
                    let keys = t["inputSchema"]["properties"]["key"]["enum"].as_array_mut().unwrap();
                    keys.retain(|k| k != "reply_to" && k != "camera" && k != "eye_tracking" && k != "show_gaze"
                    && k != "private_agent" && k != "private_agent_model" && k != "private_agent_voice" && k != "decider_model");
                    keys.push(json!("archive_search"));
                    t["inputSchema"]["properties"]["action"]["enum"].as_array_mut().unwrap().retain(|a| a != "open_phone_pairing");
                    let d = t["description"].as_str().unwrap();
                    if let Some(i) = d.find(" open_phone_pairing") {
                        t["description"] = json!(d[..i].to_owned());
                    }
                },
                "personalise" => t["inputSchema"]["properties"]["speaking_model"]["enum"].as_array_mut().unwrap().retain(|m| m != "drama3"),
                "delegate_task" => {
                    let live = agent::mcp_contract::templates().as_array().unwrap().iter().find(|t| t["name"] == "delegate_task").unwrap()["description"].clone();
                    t["description"] = live;
                }
                // Nor Loki's scope (personal only, the app's docs/personal/loki.md): no `scope`, no word of Loki.
                "timeline_search" | "taste_search" => {
                    t["inputSchema"]["properties"].as_object_mut().unwrap().remove("scope").expect("the fixture's scope");
                    let d = t["description"].as_str().unwrap();
                    t["description"] = json!(d[..d.find(" scope:").expect("the fixture's scope sentence")].to_owned());
                }
                _ => {}
            }
        }
    }
    assert_eq!(agent::mcp_contract::templates(), expected);
    // The public edition's tool contract never names Loki (review 23 Nov).
    if cfg!(feature = "public") {
        let all = agent::mcp_contract::templates().to_string().to_lowercase();
        assert!(!all.contains("loki") && !all.contains("private mode"), "the public contract mentions Loki");
    }
    let list = tools();
    let list = list.as_array().unwrap();
    // 23, plus refresh_plan and the four Floating Islands tools (night 1022), plus name_voice (23 Oct), plus
    // archive_clip and listen_to, taste_note and taste_search (24 Oct), personalise and settings (26 Oct).
    // phone_show, personal only (9 Nov).
    // Computer, both editions (10 Nov).
    // islands_list, both editions (bug note 2026-11-13T12-27-46).
    // The six crew tools, both editions (14 Nov).
    // write_at_caret, both editions (16 Nov).
    // forget_range, both editions (17 Nov).
    // MCP rebuild (20 Nov): personalise and screen_frames hidden (still answered), `more` appended last; gaze personal only.
    // ask_secret, both editions (night1206 secret, bug note 2026-12-06T23-47-01); personas personal only (EXC-PERSONA).
    assert_eq!(list.len(), if cfg!(feature = "public") { 45 + PANEL_TAIL } else { 47 + GAZE_TAIL });
    let mut names = std::collections::HashSet::new();
    for t in list {
        assert!(names.insert(t["name"].as_str().unwrap()));
        assert!(t.to_string().len() < 16384);
        assert_eq!(t["inputSchema"]["additionalProperties"], false);
    }
}
/// Relay climb (14 Dec, round 2): the actions the relay mixed up say at the call site which tool does what. The launch
/// names T3 Code's same-named one and what an unknown outcome needs; the task list says it is capped and not proof of
/// absence; a crewmate's thread points to crew_tell; a wake and a crewmate's routine name each other. Guidance only:
/// every one of these tools stays listed, and the hidden older names are unchanged.
#[test]
fn confusable_actions_name_their_route_where_they_are_called() {
    let list = tools();
    let said = |name: &str| -> String {
        list.as_array().unwrap().iter().find(|t| t["name"] == name).unwrap_or_else(|| panic!("{name} is listed"))["description"].as_str().unwrap().to_owned()
    };
    let launch = said("delegate_task");
    assert!(launch.contains("T3 Code delegate_task of the same name") && launch.contains("do not follow"), "{launch}");
    assert!(launch.contains("the outcome is unknown") && launch.contains("task_status or t3_thread_list before starting it again"), "{launch}");
    let status = said("task_status");
    assert!(status.contains("newest 20") && status.contains("t3_thread_list"), "{status}");
    let send = said("t3_thread_send");
    assert!(send.contains("CREW_THREAD: use crew_tell"), "{send}");
    let wake = said("schedule_wake");
    assert!(wake.contains("crew_schedule") && wake.contains("user_asked"), "{wake}");
    let routine = said("crew_schedule");
    assert!(routine.contains("schedule_wake"), "{routine}");
    for name in ["delegate_task", "task_status", "task_cancel", "t3_thread_send", "t3_call", "t3_tools", "schedule_wake",
        "list_wakes", "crew_tell", "crew_schedule", "ask_secret"] {
        assert!(!said(name).is_empty() && !agent::mcp_contract::HIDDEN.contains(&name), "{name} stays listed");
    }
    assert_eq!(agent::mcp_contract::HIDDEN, ["personalise", "screen_frames"]);
}
/// The settings tool's contract (26 Oct 16:43): an action always, a key for get and set, a value only with set, an item for
/// the per-device, per-app and per-task keys, owner_asked only with set; keys only from the catalog.
#[test]
fn settings_contract() {
    for (args, ok) in [
        (json!({"action":"list"}), true),
        (json!({}), false),
        (json!({"action":"delete","key":"name"}), false),
        (json!({"action":"get"}), false),
        (json!({"action":"get","key":"wake_words"}), false),
        (json!({"action":"get","key":"name","value":"Ivy"}), false),
        (json!({"action":"list","key":"name"}), false),
        (json!({"action":"set","key":"name"}), false),
        (json!({"action":"set","key":"name","value":"Ivy"}), true),
        (json!({"action":"set","key":"app_audio","value":true}), false),
        (json!({"action":"set","key":"app_audio","item":"Ego","value":true}), true),
        (json!({"action":"set","key":"listening","value":[true]}), false),
        (json!({"action":"set","key":"recording_fps","value":-3}), false),
        (json!({"action":"get","key":"agent","owner_asked":"off"}), false),
    ] {
        assert_eq!(validate_tool("settings", &args).is_ok(), ok, "{args}");
    }
    let t = tools();
    let settings = t.as_array().unwrap().iter().find(|t| t["name"] == "settings").unwrap();
    assert_eq!(settings["inputSchema"]["properties"]["key"]["enum"].as_array().unwrap().len(), agent::mcp_contract::SETTINGS_KEYS.len());
    assert!(settings["description"].as_str().unwrap().contains("owner_asked"));
}
/// The public edition advertises only what it has: no `reply_to` (no phone), no Drama 3 or Supertonic, and a task
/// default that names no vendor. The personal edition keeps all three.
#[test]
fn the_public_settings_schema_offers_only_this_edition_s_choices() {
    let t = agent::mcp_contract::templates();
    let tool = |name: &str| t.as_array().unwrap().iter().find(|t| t["name"] == name).unwrap().clone();
    let keys = tool("settings")["inputSchema"]["properties"]["key"]["enum"].clone();
    let voices = tool("personalise")["inputSchema"]["properties"]["speaking_model"]["enum"].clone();
    let delegate = tool("delegate_task")["description"].as_str().unwrap().to_owned();
    let public = cfg!(feature = "public");
    assert_eq!(keys.as_array().unwrap().iter().any(|k| k == "reply_to"), !public, "{keys}");
    assert!(validate_tool("personalise", &json!({"speaking_model":"supertonic"})).is_err());
    assert!(!voices.as_array().unwrap().iter().any(|m| m == "supertonic"));
    assert_eq!(voices.as_array().unwrap().iter().any(|m| m == "drama3"), !public, "{voices}");
    assert_eq!(validate_tool("settings", &json!({"action":"set","key":"reply_to","value":"phone"})).is_ok(), !public);
    assert_eq!(validate_tool("personalise", &json!({"speaking_model":"drama3"})).is_ok(), !public);
    assert!(validate_tool("personalise", &json!({"speaking_model":"phonon"})).is_ok());
    assert_eq!(delegate.contains("Claude Opus"), !public, "{delegate}");
    if public {
        assert!(delegate.contains("default T3 provider"), "{delegate}");
    }
    let speak = tool("speak")["description"].as_str().unwrap().to_owned();
    assert!(speak.contains("en") && speak.contains("pl"), "{speak}");
}
#[test]
fn personalise_refuses_an_icon_and_a_drawing_together_and_relative_paths() {
    assert!(validate_tool("personalise", &json!({"icon":"leaf","icon_svg":"<svg/>"})).is_err());
    assert!(validate_tool("personalise", &json!({"icon":"marks/ivy.svg"})).is_err());
    assert!(validate_tool("personalise", &json!({"icon":"/tmp/ivy.gif"})).is_err());
    assert!(validate_tool("personalise", &json!({"icon":"/tmp/ivy.svg"})).is_ok());
    assert!(validate_tool("personalise", &json!({"icon_svg":"a circle"})).is_err());
    assert!(validate_tool("personalise", &json!({"voice":"Bryony"})).is_err(), "a voice names its model");
    assert!(validate_tool("personalise", &json!({"speaking_model":"drama4"})).is_err());
}
#[test]
fn validates_every_tool_and_rejects_unknown_keys_wrong_types_and_blank_text() {
    let cases = [
        ("speak", json!({"text":"Cześć","language":"pl"})),
        ("screen_frames", json!({})),
        ("timeline_search", json!({"query":"hello"})),
        ("archive_clip", json!({"start":"2026-10-23T22:40:00Z","end":"2026-10-23T22:47:00Z","display_id":"1","width":1280,"fps":5,"path":"/tmp/clip.mp4"})),
        ("island_notice", json!({"text":"Answer","detail":{"type":"text","text":"Long answer"}})),
        ("ask", json!({"question":"Install the new build?","options":["Yes","No"]})),
        ("ask_close", json!({"request_id":"ask-1","answer":"yes"})),
        ("fast_read", json!({"text":"The build failed because tests timed out.","title":"Build"})),
        ("reload_me", json!({})),
        (
            "delegate_task",
            json!({"task":"Do it","title":"Work","target":{"model":"m","providerInstanceId":"p","options":{"effort":"high"}},"path":"/tmp","isolation":"worktree","branch":"b"}),
        ),
        ("task_status", json!({})),
        ("task_status", json!({"taskId":"t"})),
        ("task_cancel", json!({"taskId":"t","reason":"dropped"})),
        ("t3_thread_list", json!({"query":"Mobius","limit":5})),
        ("t3_thread_read", json!({"threadId":"t","last":3,"view":"activity","details":true})),
        ("t3_thread_read", json!({"threadIds":["a","b","c"]})),
        ("t3_thread_read", json!({"threadId":"t","itemId":"i","textOffset":1500})),
        ("t3_thread_send", json!({"threadId":"t","message":"continue","mode":"steer"})),
        ("t3_tools", json!({"query":"worktree"})),
        ("t3_call", json!({"tool":"t3_thread_organize","args":{"threadId":"t","action":"archive"}})),
        ("point", json!({"spec":"arrow 640 400 Save button"})),
        ("look", json!({"app":"Safari"})),
        ("look", json!({})),
        ("drawing_mode", json!({"open":true})),
        ("bug_note", json!({"text":"t3_workers returned a wall of JSON at 12:32."})),
        ("bug_note", json!({"text":"Island stuck on Working","evidence":"log: turn ended 12:40"})),
        ("schedule_wake", json!({"at":"07:00","message":"Tell Toby whether the build passed"})),
        ("schedule_wake", json!({"in_minutes":45,"message":"Check the TTS research task"})),
        ("list_wakes", json!({})),
        ("cancel_wake", json!({"id":"wake-3f2a1c"})),
        ("refresh_plan", json!({})),
        ("name_voice", json!({"voice":"Speaker Fri 23 Oct 21h #3","name":"John"})),
        ("recognition_word", json!({"action":"accept","word":"Ivy"})),
        ("listen_to", json!({"speaker":"Vim","on":true})),
        ("taste_note", json!({"subject":"benchmark report","kind":"report","verdict":"like","words":"really well made","why":"rich, varied visuals with a clear hierarchy","at":"2026-10-24T01:16:00+02:00","lines":["49:text:utterance:session-1-a:12"],"screen_at":"2026-10-24T01:15:50+02:00","files":["/tmp/benchmark.html"],"follows":"taste-1-abc"})),
        ("taste_search", json!({"query":"reports","verdict":"dislike","since":"2026-10-17T00:00:00+02:00","limit":5})),
        ("personalise", json!({})),
        ("personalise", json!({"name":"Ivy","user_name":"Evelyn","wake_words":["Hey Ivy","Ivy"],"icon":"leaf","speaking_model":"phonon","voice":"Bryony"})),
        ("settings", json!({"action":"list"})),
        ("settings", json!({"action":"get","key":"microphone"})),
        ("settings", json!({"action":"set","key":"app_audio","item":"Ego Browser","value":true})),
        ("settings", json!({"action":"set","key":"agent","value":false,"owner_asked":"turn the agent off for tonight"})),
        ("settings", json!({"action":"set","key":"voice_speed","value":120})),
        ("personalise", json!({"icon_svg":"<svg viewBox=\"0 0 16 16\"><circle cx=\"8\" cy=\"8\" r=\"6\"/></svg>","wake_words":[]})),
        // Floating islands (night 1022).
        ("islands_put", json!({"id":"voices","title":"Male voices","state":"running","stage":"Rendering","summary":"Three voices, then a pick","steps":[{"title":"Render","state":"now"}],"items":[{"title":"Warm","group":"running","done":false}],"kv":[{"label":"Size","value":"20 GB"}],"image":"/tmp/a.png","open":"https://example.com","parts":[{"type":"button","label":"Go","action":"go"}],"side":"right","thread":"th-1","expanded":true})),
        ("islands_view", json!({"path":"/tmp/notes.md","title":"Notes","actions":[{"label":"Do all of it","action":"do-all"}]})),
        ("islands_remove", json!({"ids":["voices"]})),
        ("plan_edit", json!({"action":"add","item":"Arsenal: push branch","list":"goals","kind":"approve","goal":"g-arsenal","detail":"after tests","proposal":{"text":"git push","actions":[{"label":"Yes","action":"yes"}]}})),
    ];
    for (name, args) in cases {
        // The public edition has no bug notes: its contract refuses the tool (docs/personal/bugs.md).
        if cfg!(feature = "public") && name == "bug_note" {
            assert!(validate_tool(name, &args).is_err());
            continue;
        }
        validate_tool(name, &args).unwrap();
        let mut unknown = args.clone();
        unknown["unknown"] = json!(true);
        assert!(validate_tool(name, &unknown).is_err(), "{name}");
        assert!(validate_tool(name, &json!(null)).is_err());
        assert!(validate_tool(name, &json!([])).is_err());
        for (key, value) in args.as_object().unwrap() {
            if value.is_string() {
                let mut wrong = args.clone();
                wrong[key] = json!(7);
                assert!(validate_tool(name, &wrong).is_err());
                wrong[key] = json!("   ");
                assert!(validate_tool(name, &wrong).is_err());
            }
        }
    }
    // Non-string fields and required keys of the newer tools.
    assert!(validate_tool("drawing_mode", &json!({"open":"yes"})).is_err());
    assert!(validate_tool("drawing_mode", &json!({})).is_err());
    assert!(validate_tool("point", &json!({})).is_err());
    assert!(validate_tool("point", &json!({"spec":"x".repeat(agent::mcp_contract::SPEC_CHARS + 1)})).is_err());
    // Floating islands (night 1022): required keys, enums and nested shapes.
    assert!(validate_tool("islands_put", &json!({"title":"Tests"})).is_err());
    assert!(validate_tool("islands_put", &json!({"id":"t","state":"paused"})).is_err());
    assert!(validate_tool("islands_put", &json!({"id":"t","steps":[{"state":"now"}]})).is_err());
    assert!(validate_tool("islands_put", &json!({"id":"t","parts":["text"]})).is_err());
    assert!(validate_tool("islands_remove", &json!({"ids":[]})).is_err());
    assert!(validate_tool("plan_edit", &json!({"action":"rename","item":"x"})).is_err());
    assert!(validate_tool("plan_edit", &json!({"action":"add","item":"x","list":"later"})).is_err());
    assert!(validate_tool("plan_edit", &json!({"action":"add","item":"x","proposal":{"actions":[]}})).is_err());
}
#[test]
fn cross_field_bounds_dates_tags_and_unicode() {
    for (name, args) in [
        ("speak", json!({"text":"ok","language":42})),
        ("speak", json!({"text":"😀".repeat(4097)})),
        ("screen_frames", json!({"count":2})),
        ("archive_clip", json!({"start":"2026-10-23T22:47:00Z","end":"2026-10-23T22:40:00Z"})),
        ("archive_clip", json!({"start":"2026-10-23T20:00:00Z","end":"2026-10-23T22:00:01Z"})),
        ("archive_clip", json!({"start":"2026-10-23T22:40:00Z","end":"2026-10-23T22:47:00Z","path":"clip.mp4"})),
        ("archive_clip", json!({"start":"2026-10-23T22:40:00Z","end":"2026-10-23T22:47:00Z","path":"/tmp/clip.gif"})),
        ("archive_clip", json!({"start":"2026-10-23T22:40:00Z","end":"2026-10-23T22:47:00Z","fps":0})),
        ("archive_clip", json!({"start":"2026-10-23 22:40","end":"2026-10-23T22:47:00Z"})),
        ("screen_frames", json!({"at":"now","chunk_id":"x"})),
        ("screen_frames", json!({"quality":"ultra"})),
        ("timeline_search", json!({})),
        ("timeline_search", json!({"query":"x","limit":"10"})),
        ("timeline_search", json!({"query":"x","limit":0})),
        ("timeline_search", json!({"start":"2026-10-14"})),
        (
            "timeline_search",
            json!({"start":"2026-10-14T00:00:01Z","end":"2026-10-14T00:00:00Z"}),
        ),
        ("timeline_search", json!({"id":"x","query":"x"})),
        ("timeline_search", json!({"cursor":"x","limit":5})),
        ("timeline_search", json!({"query":"x","output":"pictures"})),
        ("timeline_search", json!({"query":"x","output":"summary"})),
        (
            "timeline_search",
            json!({"tags":[{"key":"bogus","value":"x"}]}),
        ),
        (
            "timeline_search",
            json!({"tags":[{"key":"speaker","value":"x","extra":true}]}),
        ),
        ("delegate_task", json!({"task":"y","title":"x","target":{"model":"m"},"path":"relative"})),
        ("delegate_task", json!({"task":"y","title":"x","target":{"model":"m"},"branch":"b"})),
        ("delegate_task", json!({"task":"y","title":"x","target":{"model":"m","options":{"effort":2}}})),
        ("delegate_task", json!({"task":"y","title":"x","target":{"provider":"p","model":"m"}})),
        ("t3_thread_read", json!({})),
        ("t3_thread_read", json!({"threadId":"a","threadIds":["b"]})),
        ("t3_thread_read", json!({"threadIds":["a","b","c","d","e","f"]})),
        ("t3_thread_read", json!({"threadIds":["a"],"itemId":"i"})),
        ("t3_thread_read", json!({"threadId":"a","textOffset":5})),
        ("t3_thread_read", json!({"threadId":"a","last":0})),
        ("t3_thread_send", json!({"threadId":"a","message":"x","mode":"later"})),
    ] {
        assert!(validate_tool(name, &args).is_err(), "{name}: {args}");
    }
    // Lane S (proposal 5): delegate_task's target is optional (Opus 5.5 at medium on the account with quota).
    validate_tool("delegate_task", &json!({"task":"y","title":"x"})).unwrap();
    validate_tool("speak", &json!({"text":"😀".repeat(4096)})).unwrap();
    validate_tool(
        "timeline_search",
        &json!({"tags":[{"key":"window_title","value":"Editor"}]}),
    )
    .unwrap();
    // Token diet (26 Oct): output.
    for args in [json!({"query":"x","output":"frames"}), json!({"vector":{"query":"x"},"output":"full"})] {
        validate_tool("timeline_search", &args).unwrap();
    }
    assert_eq!(TEXT_BYTES, 8192);
}
#[test]
fn island_notice_detail_and_ask_bounds() {
    for args in [
        json!({"text":"Table ready","detail":{"type":"table","headers":["Model","Speed"],"rows":[["A","42 tok/s"],["B",""]]}}),
        json!({"text":"Table ready","notice_id":"notice-1","detail":{"type":"table","headers":["Model"],"rows":[["A"]]}}),
        json!({"text":"Answer","detail":{"type":"text","text":"Long answer\nwith lines"}}),
        json!({"text":"Chart","detail":{"type":"svg","svg":"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'/>"}}),
        json!({"text":"This one","detail":{"type":"image","archive_id":"frame-123"}}),
    ] {
        validate_tool("island_notice", &args).unwrap_or_else(|e| panic!("{args}: {e}"));
    }
    // The retired `kind` (status icons, 19 Oct) is not advertised; a call that still sends it is told to remove it.
    assert!(tools().as_array().unwrap().iter().find(|t| t["name"] == "island_notice").unwrap()["inputSchema"]["properties"].get("kind").is_none());
    let e = validate_tool("island_notice", &json!({"text":"Done","kind":"success","detail":{"type":"text","text":"a"}})).unwrap_err().to_string();
    assert!(e.contains("kind: unknown field; this takes detail, notice_id, text"), "{e}");
    // 19 Oct: no agent status icons. A status line ("Working", kind) is refused; content needs its detail.
    for (args, why) in [
        (json!({"text":"x".repeat(41),"detail":{"type":"text","text":"a"}}), "41 characters; the limit is 1 to 40"),
        (json!({"text":"Working"}), "detail: required"),
        (json!({"text":"Table","detail":{"type":"table","headers":["A"],"rows":[["1","2"]]}}), "more cells than headers"),
        (json!({"text":"Table","detail":{"type":"table","headers":[],"rows":[["1"]]}}), "headers: 0 items; the limit is"),
        (json!({"text":"Chart","detail":{"type":"svg","svg":"not svg"}}), "one <svg>"),
        (json!({"text":"Pic","detail":{"type":"image"}}), "archive_id: required"),
        (json!({"text":"Pic","detail":{"type":"video","archive_id":"x"}}), "expected an object {text, type} or"),
        (json!({"text":"Text","detail":{"type":"text","text":"a","extra":1}}), "unknown field"),
    ] {
        let e = validate_tool("island_notice", &args).unwrap_err().to_string();
        assert!(e.contains(why), "{args}: {e}");
    }
    for args in [
        json!({"question":"Install?","options":["Yes"]}),
        json!({"question":"Install?","options":["A","B","C","D","E"]}),
        json!({"question":"Install?","options":["Yes","yes"]}),
        json!({"question":"Install?","options":["Yes","x".repeat(25)]}),
        json!({"question":"x".repeat(121),"options":["Yes","No"]}),
        json!({"question":"Install?"}),
    ] {
        assert!(validate_tool("ask", &args).is_err(), "{args}");
    }
    validate_tool("ask", &json!({"question":"Install?","options":["Today","Tomorrow","Friday","Never"]})).unwrap();
    assert!(validate_tool("ask_close", &json!({"request_id":"ask-1"})).is_err());
    assert!(validate_tool("ask_to_confirm", &json!({"question":"Continue?"})).is_err(), "ask replaces ask_to_confirm");
}
/// A one-question card: the legacy `ask` call (question and options), as its items.
fn card(question: &str, labels: &[&str]) -> Vec<AskItem> {
    vec![AskItem::one(question, labels)]
}
#[derive(Default)]
struct Sink {
    events: Mutex<Vec<String>>,
    ids: Mutex<std::collections::HashSet<String>>,
}
impl ActionSink for Sink {
    fn notice(&self, n: &Notice, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            self.events.lock().unwrap().push(n.id.clone());
            Ok(())
        })
    }
    fn question(&self, c: &Question, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            self.events.lock().unwrap().push(c.id.clone());
            Ok(())
        })
    }
    fn question_closed(&self, id: &str, answer: &str, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            self.events.lock().unwrap().push(format!("closed {id}: {answer}"));
            Ok(())
        })
    }
    fn deliver(&self, id: &str, text: &str, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            if self.ids.lock().unwrap().insert(id.into()) {
                self.events.lock().unwrap().push(text.into());
            }
            Ok(())
        })
    }
    fn reload(&self, id: &str, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            self.events.lock().unwrap().push(id.into());
            Ok(())
        })
    }
}
#[test]
fn an_uncertain_operation_is_not_replayed_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("receipts.db");
    let gate = Arc::new(DeliveryGate::new(true));
    let permit = gate.permit().unwrap();
    let a = Actions::open(&path).unwrap();
    let id = a.receipt("x", "computer", "fake", None, &permit).unwrap();
    assert!(a.begin_once(&id, &permit).unwrap());
    assert!(!a.begin_once(&id, &permit).unwrap());
    drop(a);
    assert!(!Actions::open(&path).unwrap().begin_once(&id, &permit).unwrap());
}

#[test]
fn durable_receipts_answers_replay_and_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("receipts.db");
    let gate = Arc::new(DeliveryGate::new(true));
    let p = gate.permit().unwrap();
    let sink = Arc::new(Sink::default());
    let a = Actions::open(&path).unwrap();
    a.attach(sink.clone());
    let notice = a.notice("n", "Testing", "info", None, &p).unwrap();
    assert_eq!(a.notice("n", "Testing", "info", None, &p).unwrap(), notice);
    assert!(a.notice("n", "Different", "info", None, &p).is_err());
    let yes_no = card("Ship?", &["Yes", "No"]);
    let question = a.ask("q", &yes_no, &p).unwrap();
    assert_eq!(a.ask("q", &yes_no, &p).unwrap(), question, "a replay is the same question");
    assert!(a.answer(&question, "Maybe", &p).is_err(), "only a listed option answers");
    a.answer(&question, "No", &p).unwrap();
    a.answer(&question, "No", &p).unwrap();
    assert_eq!(a.state(&question).unwrap(), "answered");
    let user = if cfg!(feature = "public") { "The user" } else { "Toby" };
    assert!(sink.events.lock().unwrap().last().unwrap().contains(&format!("{user} clicked No.")));
    assert_eq!(sink.events.lock().unwrap().iter().filter(|e| e.contains(&format!("{user} clicked"))).count(), 1, "answered once");
    // Answered by voice: the agent closes the card; nothing is delivered back and a later click does nothing.
    let spoken = a.ask("q2", &card("When should I install it?", &["Today", "Tomorrow", "Friday", "Never"]), &p).unwrap();
    assert_eq!(a.close_question(&spoken, "after lunch", &p).unwrap(), "closed");
    assert_eq!(a.close_question(&spoken, "after lunch", &p).unwrap(), "closed");
    assert_eq!(a.state(&spoken).unwrap(), "closed");
    assert!(sink.events.lock().unwrap().iter().any(|e| e == &format!("closed {spoken}: after lunch")));
    a.answer(&spoken, "Today", &p).unwrap();
    assert!(!sink.events.lock().unwrap().iter().any(|e| e.contains("Today")), "a click after a spoken close is not delivered");
    assert_eq!(a.close_question(&question, "no", &p).unwrap(), "already answered by click");
    assert!(a.close_question("ask-unknown", "no", &p).is_err());
    let reload = a.reload("r", &p).unwrap();
    drop(a);
    let a = Actions::open(&path).unwrap();
    a.attach(sink.clone());
    assert_eq!(a.reload("r", &p).unwrap(), reload);
    assert_eq!(
        sink.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| **e == reload)
            .count(),
        1
    );
    a.drain(&p).unwrap();
}
#[test]
fn agent_off_revokes_action_commit_and_outbox_delivery() {
    let d = tempfile::tempdir().unwrap();
    let a = Actions::open(&d.path().join("db")).unwrap();
    let sink = Arc::new(Sink::default());
    a.attach(sink.clone());
    let gate = Arc::new(DeliveryGate::new(true));
    let p = gate.permit().unwrap();
    a.enqueue("x", "private worker result", &p).unwrap();
    gate.store(false, Ordering::Release);
    gate.store(true, Ordering::Release);
    assert!(a.notice("n", "private", "info", None, &p).is_err());
    assert!(a.ask("q", &card("private?", &["Yes", "No"]), &p).is_err());
    assert!(a.reload("r", &p).is_err());
    assert!(a.drain(&p).is_err());
    assert!(sink.events.lock().unwrap().is_empty());
    a.drain(&gate.permit().unwrap()).unwrap();
    // A fresh On permit cannot revive an outbox entry accepted before Off.
    assert!(sink.events.lock().unwrap().is_empty());
}

#[test]
fn notice_updates_return_the_presentation_id_and_retired_receipts_still_deduplicate() {
    let d=tempfile::tempdir().unwrap();let path=d.path().join("db");let a=Actions::open(&path).unwrap();
    a.attach(Arc::new(Sink::default()));let gate=Arc::new(DeliveryGate::new(true));let p=gate.permit().unwrap();
    let first=a.notice("first","First","info",None,&p).unwrap();
    assert_eq!(a.notice("second","Second","success",Some(&first),&p).unwrap(),first);
    let archive=Arc::new(Mutex::new(vec![]));let store=archive.clone();
    a.attach_archive(Arc::new(move|v|{store.lock().unwrap().push(v.clone());Ok("reference".into())}));
    let unresolved=a.ask("unresolved",&card("Keep this question",&["Yes","No"]),&p).unwrap();
    a.retire().unwrap();
    assert_eq!(a.notice("second","Second","success",Some(&first),&p).unwrap(),first);
    assert!(a.notice("second","changed","success",Some(&first),&p).is_err());
    let db=rusqlite::Connection::open(path).unwrap();
    // The body is the card's items (24 Oct); the receipt still reads as the question it asked.
    let body: Value = serde_json::from_str(&db.query_row("SELECT body FROM receipts WHERE id=?",[&unresolved],|r|r.get::<_,String>(0)).unwrap()).unwrap();
    assert_eq!(body, json!({"questions":[{"allowOther":true,"id":"q1","multiSelect":false,"options":[{"label":"Yes"},{"label":"No"}],"question":"Keep this question"}]}));
    assert_eq!(archive.lock().unwrap().len(),2);
}

/// Old `declined` confirmations (from ask_to_confirm) still retire to the archive; a fast read still waiting for
/// Toby keeps its body (the restart report names it).
#[test]
fn retire_archives_declined_receipts_and_keeps_waiting_fast_reads() {
    let d=tempfile::tempdir().unwrap();let path=d.path().join("db");let a=Actions::open(&path).unwrap();
    a.attach(Arc::new(Sink::default()));let gate=Arc::new(DeliveryGate::new(true));let p=gate.permit().unwrap();
    let declined=a.receipt("old-confirm","confirm","Publish?",None,&p).unwrap();a.set_state(&declined,"declined",&p).unwrap();
    let reading=a.receipt("read","fastread",r#"["text",null]"#,None,&p).unwrap();a.set_state(&reading,"shown",&p).unwrap();
    let archive=Arc::new(Mutex::new(vec![]));let store=archive.clone();
    a.attach_archive(Arc::new(move|v|{store.lock().unwrap().push(v.clone());Ok("reference".into())}));
    a.retire().unwrap();
    let archived=archive.lock().unwrap().clone();
    assert!(archived.iter().any(|v|v["id"]==declined.as_str()&&v["state"]=="declined"),"{archived:?}");
    assert!(!archived.iter().any(|v|v["id"]==reading.as_str()),"{archived:?}");
    assert_eq!(a.receipts_in("fastread","shown").unwrap(),vec![(reading,r#"["text",null]"#.to_string())]);
}

/// Bug notes (bugnote worker, 19 Oct): plain text, optional evidence, nothing else. Personal edition only.
#[cfg(not(feature = "public"))]
#[test]
fn bug_note_takes_plain_text_and_optional_evidence() {
    assert!(validate_tool("bug_note", &json!({})).is_err());
    assert!(validate_tool("bug_note", &json!({"text":"   "})).is_err());
    assert!(validate_tool("bug_note", &json!({"text":"x".repeat(8001)})).is_err());
    assert!(validate_tool("bug_note", &json!({"text":"Zażółć gęślą ✓ ".repeat(500)})).is_ok());
    assert!(validate_tool("bug_note", &json!({"text":"x","evidence":"e".repeat(32_001)})).is_err());
    assert!(validate_tool("bug_note", &json!({"text":"x","evidence":"e".repeat(32_000)})).is_ok());
    assert!(validate_tool("bug_note", &json!({"text":"x","path":"/tmp/note.md"})).is_err());
    let list = tools();
    let tool = list.as_array().unwrap().iter().find(|t| t["name"] == "bug_note").unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], false);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
}

/// Scheduled wakes (selfwake, night 21 Oct): a local time or a delay, never both, and a note of 1–2000 characters.
#[test]
fn schedule_wake_takes_a_time_or_a_delay_and_a_bounded_note() {
    assert!(validate_tool("schedule_wake", &json!({"at":"2026-10-23 07:00","message":"x"})).is_ok());
    assert!(validate_tool("schedule_wake", &json!({"message":"x"})).is_err());
    assert!(validate_tool("schedule_wake", &json!({"at":"07:00","in_minutes":5,"message":"x"})).is_err());
    assert!(validate_tool("schedule_wake", &json!({"at":"7pm","message":"x"})).is_err());
    assert!(validate_tool("schedule_wake", &json!({"at":"07:00"})).is_err());
    assert!(validate_tool("schedule_wake", &json!({"in_minutes":0,"message":"x"})).is_err());
    assert!(validate_tool("schedule_wake", &json!({"in_minutes":43_201,"message":"x"})).is_err());
    assert!(validate_tool("schedule_wake", &json!({"in_minutes":5,"message":"x".repeat(8001)})).is_err());
    assert!(validate_tool("schedule_wake", &json!({"in_minutes":5,"message":"ż".repeat(8000)})).is_ok());
    // MCP rebuild (20 Nov): a repeat rhythm instead of re-sending the same note.
    assert!(validate_tool("schedule_wake", &json!({"at":"07:00","message":"x","repeat_minutes":1440})).is_ok());
    assert!(validate_tool("schedule_wake", &json!({"at":"07:00","message":"x","repeat_minutes":10})).is_err());
    assert!(validate_tool("cancel_wake", &json!({})).is_err());
    let list = tools();
    let read_only = |name: &str| list.as_array().unwrap().iter().find(|t| t["name"] == name).unwrap()["annotations"]["readOnlyHint"].clone();
    assert_eq!(read_only("list_wakes"), true);
    assert_eq!(read_only("schedule_wake"), false);
    assert_eq!(read_only("cancel_wake"), false);
}

/// 19 Oct 18:45–18:47: Toby answered "Start a thread…?" by voice, then clicked Later on the card that was still up; the
/// click came back as a second, contradicting answer. Voice overrides the card: whichever lands first wins the card,
/// a click after a voice close is dropped (and says so), and the agent's own ask_close after the host's is harmless.
#[test]
fn voice_and_click_race_for_one_card_and_only_the_first_answer_counts() {
    use agent::actions::{Clicked, Closed};
    let dir = tempfile::tempdir().unwrap();
    let gate = Arc::new(DeliveryGate::new(true));
    let p = gate.permit().unwrap();
    let sink = Arc::new(Sink::default());
    let a = Actions::open(&dir.path().join("receipts.db")).unwrap();
    a.attach(sink.clone());
    // Voice first, then a click: the click is dropped, never delivered.
    let q = a.ask("q1", &card("Start a thread on one test desktop widget?", &["Yes", "Later", "No"]), &p).unwrap();
    assert_eq!(a.close(&q, "Yes, but let's keep it as a separate project", &p).unwrap(), Closed::Closed);
    assert_eq!(a.answer(&q, "Later", &p).unwrap(), Clicked::ClosedByVoice);
    assert!(!sink.events.lock().unwrap().iter().any(|e| e.contains("clicked Later")), "{:?}", sink.events.lock().unwrap());
    assert_eq!(a.ask_answer(&q).unwrap().unwrap().1, "Yes, but let's keep it as a separate project");
    assert_eq!(a.ask_click(&q).unwrap(), None, "a spoken answer never counts as a click");
    // The agent's own ask_close after the host closed it: no second card update.
    assert_eq!(a.close_question(&q, "Yes", &p).unwrap(), "closed");
    assert_eq!(sink.events.lock().unwrap().iter().filter(|e| e.starts_with(&format!("closed {q}"))).count(), 1);
    // Click first, then voice: the click stands, the voice close reports it.
    let q2 = a.ask("q2", &card("Stop the widget thread?", &["Keep going", "Stop it"]), &p).unwrap();
    assert_eq!(a.answer(&q2, "Keep going", &p).unwrap(), Clicked::Delivered);
    assert_eq!(a.answer(&q2, "Keep going", &p).unwrap(), Clicked::AlreadyAnswered);
    assert_eq!(a.close(&q2, "stop it", &p).unwrap(), Closed::AnsweredByClick);
    assert_eq!(sink.events.lock().unwrap().iter().filter(|e| e.contains("clicked Keep going")).count(), 1);
    // A cancelled question (Agent Off) is not reopened by a late voice close.
    let q3 = a.ask("q3", &card("Install?", &["Yes", "No"]), &p).unwrap();
    a.cancel_question(&q3).unwrap();
    assert_eq!(a.close(&q3, "yes", &p).unwrap(), Closed::NotOpen);
    // A guarded T3 confirmation is click-only, by its exact words; other questions are not.
    a.require_click("Delete project 'Vella'?");
    let guarded = a.ask("q4", &card("Delete project 'Vella'?", &["Yes", "No"]), &p).unwrap();
    assert!(a.needs_click(&guarded));
    assert!(!a.needs_click(&q2) && !a.needs_click("ask-unknown"));
}

/// `phone_show` (9 Nov): in the personal catalog, last, with a path and a title of 1-60 characters; absent from the
/// public one, where a stray call is refused.
#[test]
fn phone_show_is_personal_only_and_strict() {
    let list = tools();
    let names: Vec<&str> = list.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    if cfg!(feature = "public") {
        assert!(!names.contains(&"phone_show"));
        assert!(validate_tool("phone_show", &json!({"path": "/tmp/r.html"})).is_err());
        return;
    }
    // Appended last on 9 Nov; only `computer` (night1111), the six crew tools (14 Nov), `write_at_caret` (16 Nov) and
    // `forget_range` (17 Nov) follow it.
    assert_eq!(names[names.len() - 11 - GAZE_TAIL], "phone_show", "appended last: the prompt prefix before it is unchanged");
    assert!(validate_tool("phone_show", &json!({"path": "/tmp/r.html"})).is_ok());
    assert!(validate_tool("phone_show", &json!({"path": "/tmp/r.html", "title": "Latency"})).is_ok());
    assert!(validate_tool("phone_show", &json!({"path": "/tmp/r.html", "title": "x".repeat(60)})).is_ok());
    assert!(validate_tool("phone_show", &json!({"path": "/tmp/r.html", "title": "x".repeat(61)})).is_err());
    assert!(validate_tool("phone_show", &json!({"path": "/tmp/r.html", "title": ""})).is_err());
    assert!(validate_tool("phone_show", &json!({"title": "x"})).is_err());
    assert!(validate_tool("phone_show", &json!({"path": "/tmp/r.html", "open": true})).is_err());
    assert!(!agent::mcp_contract::writes_state("phone_show"));
}

/// `computer` (bug note 2026-10-22T19-16-01): in both catalogs, last, with an action and an app; the rest strict.
#[test]
fn computer_is_last_and_strict() {
    let list = tools();
    let names: Vec<&str> = list.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    // Only the six crew tools (14 Nov), `write_at_caret` (16 Nov) and `forget_range` (17 Nov) follow it.
    assert_eq!(names[names.len() - 10 - GAZE_TAIL], "computer", "appended last: the prompt prefix before it is unchanged");
    assert_eq!(names[names.len() - 9 - GAZE_TAIL..names.len() - 3 - GAZE_TAIL], ["crew_add", "crew_tell", "crew_status", "crew_change", "crew_schedule", "crew_retire"]);
    for (args, ok) in [
        (json!({"action":"find","app":"Discord"}), true),
        (json!({"action":"menu","app":"Discord","title":"foster"}), true),
        (json!({"action":"pick","app":"Discord","title":"Mute","role":"menu item","index":2}), true),
        (json!({"action":"type","app":"Discord","text":"hi"}), true),
        (json!({"action":"click","app":"Discord","x":-120.5,"y":40,"button":"right"}), true),
        (json!({"action":"find"}), false),
        (json!({"app":"Discord"}), false),
        (json!({"action":"drag","app":"Discord"}), false),
        (json!({"action":"find","app":""}), false),
        (json!({"action":"find","app":"Discord","index":0}), false),
        (json!({"action":"find","app":"Discord","index":51}), false),
        (json!({"action":"find","app":"Discord","index":"2"}), false),
        (json!({"action":"click","app":"Discord","x":"10","y":10}), false),
        (json!({"action":"click","app":"Discord","x":1,"y":2,"button":"middle"}), false),
        (json!({"action":"type","app":"Discord","text":"x".repeat(4001)}), false),
        (json!({"action":"find","app":"Discord","keys":"cmd+q"}), false),
        // The work screen (14 Nov): open, see, numbered targets, keys, scrolling, done.
        (json!({"action":"open","app":"Discord"}), true),
        (json!({"action":"see","app":"Discord"}), true),
        (json!({"action":"click","app":"Discord","target":13}), true),
        (json!({"action":"click","app":"Discord","target":0}), false),
        (json!({"action":"key","app":"Discord","key":"return","owner_asked":"send a message"}), true),
        (json!({"action":"key","app":"Discord","key":""}), false),
        (json!({"action":"scroll","app":"Discord","direction":"up","target":4}), true),
        (json!({"action":"scroll","app":"Discord","direction":"sideways"}), false),
        (json!({"action":"done","app":"Discord"}), true),
        // night1111 fix-computer (review C3): Toby's words naming an outward button.
        (json!({"action":"press","app":"Mail","title":"Send","owner_asked":"press Send"}), true),
        // Toby, 19 Nov 13:13: type and send in one call.
        (json!({"action":"type","app":"Discord","text":"hi","send":true,"owner_asked":"send it"}), true),
        (json!({"action":"type","app":"Discord","text":"hi","send":1}), false),
        (json!({"action":"press","app":"Mail","title":"Send","owner_asked":""}), false),
        (json!({"action":"press","app":"Mail","title":"Send","owner_asked":"x".repeat(501)}), false),
    ] {
        assert_eq!(validate_tool("computer", &args).is_ok(), ok, "{args}");
    }
    assert!(!agent::mcp_contract::writes_state("computer"));
}

/// `write_at_caret` (Toby, 16 Nov 12:47): in both catalogs, appended last then (only `forget_range` follows it); text
/// and his words, nothing that targets.
#[test]
fn write_at_caret_is_last_and_strict() {
    let list = tools();
    let list = list.as_array().unwrap();
    let tool = &list[list.len() - 3 - GAZE_TAIL];
    assert_eq!(tool["name"], "write_at_caret", "appended last: the prompt prefix before it is unchanged");
    let description = tool["description"].as_str().unwrap();
    // Toby, 19 Nov 13:13: Return only with send, on his words asking to send, in the same call.
    assert!(description.contains("owner_asked") && description.contains("Return only with send") && description.contains("no confirmation"), "{description}");
    // 17 Nov: it checks the focused field and says what it saw.
    assert!(description.contains("checks that a text field") && description.contains("PASTED, NOT CONFIRMED") && description.contains("NOT_WRITTEN"), "{description}");
    for (args, ok) in [
        (json!({"text":"Cześć!","owner_asked":"napisz cześć"}), true),
        (json!({"text":"x".repeat(4000),"owner_asked":"type it in"}), true),
        (json!({"owner_asked":"write hi"}), false),
        // Bug note 2026-11-12T14-04-13: no words of the owner's needed.
        (json!({"text":"hi"}), true),
        (json!({"text":"","owner_asked":"write hi"}), false),
        (json!({"text":"x".repeat(4001),"owner_asked":"type it in"}), false),
        (json!({"text":"hi","owner_asked":"write hi","app":"Discord"}), false),
        (json!({"text":"hi","owner_asked":"write hi and send it","send":true}), true),
        (json!({"text":"hi","send":"yes"}), false),
    ] {
        assert_eq!(validate_tool("write_at_caret", &args).is_ok(), ok, "{args}");
    }
    assert!(!agent::mcp_contract::writes_state("write_at_caret"));
}

/// `forget_range` (17 Nov: footage forgotten without anyone looking at it): in both catalogs, last; a window of at
/// most two hours, screen only, and the user's words unless it only counts.
#[test]
fn forget_range_is_last_and_strict() {
    let list = tools();
    let list = list.as_array().unwrap();
    assert_eq!(list[list.len() - 1 - GAZE_TAIL]["name"], "more", "the continuation of cut results is last of the shared tools (20 Nov)");
    let tool = &list[list.len() - 2 - GAZE_TAIL];
    assert_eq!(tool["name"], "forget_range", "appended last: the prompt prefix before it is unchanged");
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("owner_asked") && description.contains("dry_run") && description.contains("cannot be undone"), "{description}");
    // The template names no one: `tools()` fills {user} with the configured name.
    let templates = agent::mcp_contract::templates();
    let template = templates.as_array().unwrap().iter().find(|t| t["name"] == "forget_range").unwrap()["description"].as_str().unwrap().to_owned();
    assert!(template.contains("{user}") && !template.contains("Toby"), "general text names no one: {template}");
    for (args, ok) in [
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00","owner_asked":"delete the last ten minutes of footage"}), true),
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00","kinds":["all"],"dry_run":true}), true),
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00","kinds":["screen"],"dry_run":true}), true),
        (json!({"start":"2026-11-17T20:42","end":"2026-11-17T20:55","dry_run":true}), true),
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00"}), false),
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00","dry_run":false}), false),
        (json!({"start":"2026-11-17T20:55:00+01:00","end":"2026-11-17T20:42:00+01:00","dry_run":true}), false),
        (json!({"start":"2026-11-17T18:00:00+01:00","end":"2026-11-17T20:00:01+01:00","dry_run":true}), false),
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00","kinds":["audio"],"dry_run":true}), false),
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00","kinds":[],"dry_run":true}), false),
        (json!({"end":"2026-11-17T20:55:00+01:00","dry_run":true}), false),
        (json!({"start":"2026-11-17T20:42:00+01:00","end":"2026-11-17T20:55:00+01:00","dry_run":true,"path":"/tmp"}), false),
    ] {
        assert_eq!(validate_tool("forget_range", &args).is_ok(), ok, "{args}");
    }
    assert!(!agent::mcp_contract::writes_state("forget_range"));
}

/// The personal edition's `gaze` (camera and gaze, night 1120) and the three persona tools (23 Nov) come after every
/// tool both editions share: the tests above count from the end past them. Personas stay out of the public edition
/// (its export's EXC-PERSONA, 4 Dec).
const GAZE_TAIL: usize = PANEL_TAIL + if cfg!(feature = "public") { 0 } else { 1 + PERSONA_TAIL };
/// `panel` and `capabilities` (panels/1, 13 Dec), both editions, appended after everything else.
const PANEL_TAIL: usize = 2;
/// `persona_start` and `persona_end` (persona agents, 23 Nov) and `persona_message` (night 1128), personal only,
/// after `gaze`.
const PERSONA_TAIL: usize = 3;
/// `gaze` (camera and gaze, night 1120): personal only, last; each action's arguments checked before the app reads.
#[test]
fn gaze_is_personal_only_and_checks_each_action() {
    let names: Vec<String> = tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
    assert_eq!(names.iter().any(|n| n == "gaze"), !cfg!(feature = "public"));
    assert_eq!(names.len() > PERSONA_TAIL + PANEL_TAIL && names[names.len() - 1 - PERSONA_TAIL - PANEL_TAIL] == "gaze", !cfg!(feature = "public"), "appended after the shared tools: the prompt prefix before it is unchanged");
    if cfg!(feature = "public") {
        return;
    }
    let t = "2026-11-20T10:00:00+01:00";
    let later = "2026-11-20T11:00:00+01:00";
    for (args, ok) in [
        (json!({"action":"status"}), true),
        (json!({"action":"calibrate"}), true),
        (json!({"action":"at","at":t}), true),
        (json!({"action":"at"}), false),
        (json!({"action":"dwell","start":t,"end":later,"match":"Safari"}), true),
        (json!({"action":"dwell","start":later,"end":t}), false),
        (json!({"action":"dwell","start":"2026-11-18T10:00:00+01:00","end":later}), false),
        (json!({"action":"looked_at","start":t,"end":later,"display":1,"region":[0.0,0.0,0.5,0.5]}), true),
        (json!({"action":"looked_at","start":t,"end":later,"display":1,"region":[0.6,0.0,0.5,0.5]}), false),
        (json!({"action":"looked_at","start":t,"end":later}), false),
        (json!({"action":"stare"}), false),
    ] {
        assert_eq!(validate_tool("gaze", &args).is_ok(), ok, "{args}");
    }
}

/// Review 20 Nov (N1): every listed tool has hints of its own; none falls back to the worst-case "Heimdall tool"
/// (destructive, open world), so a host that honours hints never asks for approval of a read.
#[test]
fn every_listed_tool_has_its_own_hints() {
    for t in agent::mcp_contract::templates().as_array().unwrap() {
        assert_ne!(t["annotations"]["title"], "Heimdall tool", "{} has no hints", t["name"]);
    }
    let gaze = agent::mcp_contract::hints("gaze");
    assert!(!gaze.destructive && !gaze.idempotent && !gaze.open_world, "gaze reads, its calibrate removes nothing, and a second run can replace the stored calibration");
}

/// Persona agents (23 Nov): `persona_start`, `persona_end` and `persona_message` (night 1128) are personal only and
/// last; a name is required.
#[test]
fn persona_tools_are_personal_only_last_and_strict() {
    let names: Vec<String> = tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
    for t in ["persona_start", "persona_end", "persona_message"] {
        assert_eq!(names.iter().any(|n| n == t), !cfg!(feature = "public"), "{t}");
    }
    if cfg!(feature = "public") {
        return;
    }
    assert_eq!(names[names.len() - 3 - PANEL_TAIL..names.len() - PANEL_TAIL], ["persona_start", "persona_end", "persona_message"]);
    assert!(validate_tool("persona_start", &json!({"name":"Socrates"})).is_ok());
    assert!(validate_tool("persona_start", &json!({})).is_err());
    assert!(validate_tool("persona_start", &json!({"name":""})).is_err());
    assert!(validate_tool("persona_end", &json!({})).is_ok());
    assert!(validate_tool("persona_end", &json!({"name":"x"})).is_err());
    assert!(!agent::mcp_contract::writes_state("persona_start"));
    // ---- night1128 persona-messaging (bug note 2026-11-28T05-40-49) ----
    assert!(validate_tool("persona_message", &json!({"name":"Lem","message":"What did you mean by that?"})).is_ok());
    assert!(validate_tool("persona_message", &json!({"name":"Lem","message":"Tell him.","aloud":true})).is_ok());
    for bad in [json!({"name":"Lem"}), json!({"message":"hi"}), json!({"name":"Lem","message":""}), json!({"name":"Lem","message":"x".repeat(4001)}),
                json!({"name":"Lem","message":"hi","aloud":"yes"}), json!({"name":"Lem","message":"hi","speak":true})] {
        assert!(validate_tool("persona_message", &bad).is_err(), "{bad}");
    }
    let d = tools().as_array().unwrap().iter().find(|t| t["name"] == "persona_message").unwrap()["description"].as_str().unwrap().to_owned();
    for must in ["never starts persona mode", "session", "aloud:true", "persona mode"] { assert!(d.contains(must), "{must}: {d}") }
}

// ---- night1206 secret (bug note 2026-12-06T23-47-01) ----
/// Heimdall's own secret card: `ask_secret`, right after `ask_close`, label and reason required, placeholder and
/// command optional and bounded, nothing else accepted; it names the one-use file and steers away from T3's card.
#[test]
fn ask_secret_is_listed_after_ask_close_and_strict() {
    let names: Vec<String> = tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
    let at = names.iter().position(|n| n == "ask_close").unwrap();
    assert_eq!(names[at + 1], "ask_secret");
    assert!(agent::mcp_contract::known("ask_secret"));
    let ok = json!({"label":"Mac password","reason":"powermetrics needs sudo for the night energy run"});
    assert!(validate_tool("ask_secret", &ok).is_ok());
    assert!(validate_tool("ask_secret", &json!({"label":"Mac password","reason":"r","placeholder":"Password","command":"powermetrics -n 1"})).is_ok());
    assert!(validate_tool("ask_secret", &json!({"label":"Mac password"})).is_err(), "reason is required");
    assert!(validate_tool("ask_secret", &json!({"reason":"r"})).is_err(), "label is required");
    assert!(validate_tool("ask_secret", &json!({"label":"x","reason":"r","value":"hunter2"})).is_err(), "no other field");
    assert!(validate_tool("ask_secret", &json!({"label":"x".repeat(61),"reason":"r"})).is_err());
    assert!(validate_tool("ask_secret", &json!({"label":"x","reason":"r","command":"x".repeat(201)})).is_err());
    let t = tools().as_array().unwrap().iter().find(|t| t["name"] == "ask_secret").unwrap().clone();
    let d = t["description"].as_str().unwrap();
    for needed in ["one-use", "request_secret", "sudo -S -p '' <command> < <path>", "notch"] {
        assert!(d.contains(needed), "description names {needed:?}: {d}");
    }
    assert_eq!(t["annotations"]["destructiveHint"], false);
    assert!(!agent::mcp_contract::writes_state("ask_secret"));
}

/// Panels (13 Dec, contract panels/1): `panel` and `capabilities` last, in both editions; a panel's blocks and
/// actions are checked before the app reads them.
#[test]
fn panel_tools_are_last_and_strict() {
    let names: Vec<String> = tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
    assert_eq!(names[names.len() - PANEL_TAIL..], ["panel", "capabilities"], "appended last: the prompt prefix before it is unchanged");
    let ok = json!({"op": "show", "id": "mics", "title": "Microphones", "target": "auto", "source": {"compose": [
        {"id": "m", "type": "capability", "capability": "mac.microphone"},
        {"id": "g", "type": "group", "text": "Phone", "children": [{"id": "p", "type": "capability", "capability": "phone.microphone"}]},
        {"id": "a", "type": "action", "action": {"id": "compare", "label": "Compare", "safety": "safe"}}]}});
    assert!(validate_tool("panel", &ok).is_ok());
    assert!(validate_tool("panel", &json!({"op": "show", "source": {"path": "/tmp/r.html"}})).is_ok());
    assert!(validate_tool("panel", &json!({"op": "update", "id": "mics", "patch": {"append": [{"id": "t", "type": "text", "text": "x"}]}})).is_ok());
    assert!(validate_tool("panel", &json!({"op": "scroll", "id": "mics", "anchor": "#m"})).is_ok());
    for bad in [
        json!({"op": "open"}),
        json!({"source": {"path": "/a", "compose": []}}),
        json!({"source": {"compose": [{"id": "x", "type": "chart"}]}}),
        json!({"target": "tv"}),
        json!({"actions": [{"id": "x", "label": "y", "safety": "maybe"}]}),
        json!({"source": {"compose": [{"id": "x", "type": "text", "text": "x", "colour": "red"}]}}),
        json!({"op": "update", "id": "mics", "patch": {"blocks": [{"id": "x", "type": "chart"}]}}),
        json!({"op": "update", "id": "mics", "patch": {"append": [{"id": "x", "type": "text", "colour": "red"}]}}),
    ] { assert!(validate_tool("panel", &bad).is_err(), "{bad}") }
    assert!(validate_tool("capabilities", &json!({"device": "phone"})).is_ok());
    assert!(validate_tool("capabilities", &json!({"device": "watch"})).is_err());
}

/// Shared panels (14 Dec): a report meant to be used on the Mac and the paired phone is one panel target, a stable id
/// with source.path, its controls as data-heimdall-action and data-heimdall-input, updated from the same file. The page
/// is declarative (no reliance on its own scripts, never confirms itself) and showing it shares nothing; islands_view
/// and phone_show keep their look-only jobs and their schemas.
#[test]
fn panel_description_teaches_one_shared_declarative_page() {
    let all = tools();
    let find = |n: &str| all.as_array().unwrap().iter().find(|t| t["name"] == n).cloned();
    let panel = find("panel").expect("panel");
    let d = panel["description"].as_str().unwrap();
    for needed in [
        "source.path", "target: auto|mac|phone|both",
        "data-heimdall-action", "data-heimdall-input",
        "actions with safety (safe|confirm)",
        "rewrite same file + same id to update",
        "declarative HTML", "private to devices, never published",
        "islands_view", "phone_show", "heimdall://guide",
    ] { assert!(d.contains(needed), "panel description names {needed:?}: {d}") }
    // The schema the words rely on: a stable id, both targets, a path source and declared actions with a safety.
    let p = &panel["inputSchema"]["properties"];
    assert_eq!(p["id"]["type"], "string");
    assert!(p["target"]["enum"].as_array().unwrap().contains(&json!("both")));
    assert!(p["source"]["oneOf"].as_array().unwrap().iter().any(|s| s["required"] == json!(["path"])));
    assert_eq!(p["actions"]["items"]["properties"]["safety"]["enum"], json!(["safe", "confirm"]));
    let shared = json!({"op": "show", "id": "trip-plan", "title": "Trip plan", "target": "both",
        "source": {"path": "/tmp/trip-plan/index.html"},
        "actions": [{"id": "pick", "label": "Pick", "safety": "safe"}, {"id": "book", "label": "Book", "safety": "confirm"}]});
    assert!(validate_tool("panel", &shared).is_ok());
    // An update is the same call again: same id, same file.
    assert!(validate_tool("panel", &shared).is_ok());
    // No new fields: a page cannot ask to be shared, published or confirmed for him.
    for bad in [
        json!({"op": "show", "id": "trip-plan", "source": {"path": "/tmp/p.html"}, "share": true}),
        json!({"op": "show", "id": "trip-plan", "source": {"path": "/tmp/p.html"}, "confirmed": true}),
        json!({"op": "show", "id": "trip-plan", "source": {"path": "/tmp/p.html"}, "target": "web"}),
    ] { assert!(validate_tool("panel", &bad).is_err(), "{bad}") }
    // islands_view and phone_show are unchanged: a path to look at, nothing about panels.
    let view = find("islands_view").expect("islands_view");
    assert_eq!(view["inputSchema"]["required"], json!(["path"]));
    assert!(!view["description"].as_str().unwrap().contains("data-heimdall"));
    if let Some(phone) = find("phone_show") {
        assert_eq!(phone["inputSchema"]["required"], json!(["path"]));
        assert!(!phone["description"].as_str().unwrap().contains("data-heimdall"));
    } else {
        assert!(cfg!(feature = "public"), "phone_show is in the personal edition");
    }
}

#[test]
fn pairing_is_an_explicit_local_window_only() {
    assert_eq!(validate_tool("settings", &json!({"action":"open_phone_pairing"})).is_ok(), !cfg!(feature="public"));
    for key in ["key","item","value","owner_asked","device","uri"] {
        assert!(validate_tool("settings", &json!({"action":"open_phone_pairing",(key):"camera"})).is_err());
    }
}
