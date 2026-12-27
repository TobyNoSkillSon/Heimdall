//! ---- pub1204 custom ---- The Custom provider through OpenCode in T3 Code: URL checks, the request shapes against a
//! local fake server, the failure kinds (the 3 Dec network rule), the settings OpenCode and T3 get, and the key never
//! in a log line, an error or a settings file. No model, no paid call: the server is a thread on 127.0.0.1.
use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

const KEY: &str = "sk-test-0123456789-SECRET";

/// One request as the fake server read it.
#[derive(Clone, Debug, Default)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: String,
}
impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// A fake OpenAI-compatible server: each request is answered by `answer(method and path)` → (status, body), and kept.
struct Fake {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}
fn fake(answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut s = Seen::default();
            reader.read_line(&mut s.line).unwrap();
            s.line = s.line.trim().to_owned();
            let mut length = 0usize;
            loop {
                let mut l = String::new();
                if reader.read_line(&mut l).unwrap_or(0) == 0 { break; }
                let l = l.trim_end().to_owned();
                if l.is_empty() { break; }
                if let Some((n, v)) = l.split_once(':') {
                    let (n, v) = (n.trim().to_ascii_lowercase(), v.trim().to_owned());
                    if n == "content-length" { length = v.parse().unwrap_or(0); }
                    s.headers.push((n, v));
                }
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).unwrap();
            s.body = String::from_utf8_lossy(&body).into_owned();
            let target = s.line.split(' ').take(2).collect::<Vec<_>>().join(" ");
            let (status, reply) = answer(&target);
            kept.lock().unwrap().push(s);
            let text = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
            let _ = stream.write_all(text.as_bytes());
        }
    });
    Fake { base: format!("http://127.0.0.1:{port}/v1"), seen }
}

/// The happy server: two models, a chat completion.
fn good() -> Fake {
    fake(|target| match target {
        "GET /v1/models" => (200, json!({"object": "list", "data": [{"id": "text-embedding-3"}, {"id": "qwen3-coder"}, {"id": "qwen3-coder"}]}).to_string()),
        "POST /v1/chat/completions" => (200, json!({"choices": [{"message": {"role": "assistant", "content": "OK"}}]}).to_string()),
        _ => (404, "{}".into()),
    })
}

/// The steps outside the files, faked: a Keychain in memory, an OpenCode binary that is a path, no reload.
#[derive(Default)]
struct FakeHost {
    saved: Mutex<Option<(String, Option<String>)>>,
    generation: Option<Generation>,
}
impl Host for FakeHost {
    fn save_endpoint(&self, base: &str, key: Option<&str>) -> Result<(), String> {
        *self.saved.lock().unwrap() = Some((base.into(), key.map(str::to_owned)));
        Ok(())
    }
    fn forget_endpoint(&self) -> Result<(), String> { *self.saved.lock().unwrap() = None; Ok(()) }
    fn opencode(&self, env: &Env, _t3: Option<&Path>) -> Result<(PathBuf, Generation), String> {
        Ok((env.home.join(".opencode/bin/opencode"), self.generation.unwrap_or(Generation::V2)))
    }
    fn reload(&self, _binary: &Path, _generation: Generation) -> Option<String> { None }
}

/// A home with T3 Code's settings (one Claude instance) and a data folder.
fn home() -> (tempfile::TempDir, Env) {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("home");
    std::fs::create_dir_all(home.join(".t3/userdata")).unwrap();
    std::fs::write(home.join(".t3/userdata/settings.json"), json!({"providerInstances": {"claudeAgent": {"driver": "claudeAgent"}}, "idleCompaction": "onReturn"}).to_string()).unwrap();
    let env = Env { home, data: d.path().join("data") };
    (d, env)
}

#[test]
fn the_base_url_is_https_or_plain_http_on_this_mac() {
    assert_eq!(validate_base_url("https://api.example.com/v1/").unwrap(), "https://api.example.com/v1");
    assert_eq!(validate_base_url("  https://api.example.com/v1/models ").unwrap(), "https://api.example.com/v1", "a pasted /models is trimmed");
    for local in ["http://localhost:8080/v1", "http://127.0.0.1:1234/v1", "http://[::1]:8000/v1", "http://127.1.2.3/v1", "http://gpu.localhost/v1"] {
        assert!(validate_base_url(local).is_ok(), "{local}");
    }
    for (bad, why) in [
        ("http://example.com/v1", "https"),
        ("http://192.168.1.20:8080/v1", "https"),
        ("http://localhost.example.com/v1", "https"),
        ("https://user:pass@example.com/v1", "key field"),
        ("https://example.com/v1?key=abc", "query"),
        ("https://example.com/v1#x", "fragment"),
        ("ftp://example.com/v1", "http"),
        ("", "URL"),
        ("not a url", "URL"),
    ] {
        let e = validate_base_url(bad).unwrap_err();
        assert!(e.contains(why), "{bad}: {e}");
    }
}

#[test]
fn a_key_is_optional_and_checked() {
    assert_eq!(key_of("  ").unwrap(), None);
    assert_eq!(key_of(agent::provider::NO_KEY).unwrap(), None, "the Keychain's keyless marker is no key");
    assert_eq!(key_of(&format!(" {KEY}\n")).unwrap().as_deref(), Some(KEY));
    assert!(key_of("two words").is_err());
}

#[test]
fn the_model_list_and_the_test_have_the_openai_shape() {
    let server = good();
    let models = list_models(&server.base, Some(KEY)).unwrap();
    assert_eq!(models, ["text-embedding-3", "qwen3-coder"], "in the server's order, each once");
    assert_eq!(test_pick(&models), Some("qwen3-coder"), "the test skips an embedding model");
    test_model(&server.base, Some(KEY), "qwen3-coder").unwrap();
    let seen = server.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].line.starts_with("GET /v1/models "), "{}", seen[0].line);
    assert_eq!(seen[0].header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    assert!(seen[1].line.starts_with("POST /v1/chat/completions "), "{}", seen[1].line);
    assert_eq!(seen[1].header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    assert!(seen[1].header("content-type").is_some_and(|t| t.starts_with("application/json")));
    let body: Value = serde_json::from_str(&seen[1].body).unwrap();
    assert_eq!(body, test_body("qwen3-coder"));
    assert_eq!(body["stream"], false);
    assert_eq!(body["messages"][0]["role"], "user");
    assert!(body["max_tokens"].as_u64().is_some_and(|n| n <= 16), "a tiny request");
}

#[test]
fn a_keyless_server_gets_no_authorization() {
    let server = good();
    list_models(&server.base, None).unwrap();
    test_model(&server.base, None, "qwen3-coder").unwrap();
    assert!(server.seen.lock().unwrap().iter().all(|s| s.header("authorization").is_none()));
}

#[test]
fn model_lists_in_other_shapes_are_read() {
    assert_eq!(parse_models(r#"{"models":[{"name":"llama3"},{"name":"qwen"}]}"#).unwrap(), ["llama3", "qwen"]);
    assert_eq!(parse_models(r#"["a","b","a"]"#).unwrap(), ["a", "b"]);
    assert!(parse_models(r#"{"data":[]}"#).is_err());
    assert!(parse_models("<html>").is_err());
    let many = json!({"data": (0..400).map(|i| json!({"id": format!("m{i}")})).collect::<Vec<_>>()}).to_string();
    assert_eq!(parse_models(&many).unwrap().len(), MAX_MODELS);
}

#[test]
fn http_failures_map_to_heimdalls_failure_kinds() {
    use agent::accounts::GoneReason;
    let server = fake(|target| match target {
        "GET /v1/models" => (401, json!({"error": {"message": format!("Incorrect API key provided: {KEY}")}}).to_string()),
        _ => (404, "{}".into()),
    });
    let f = list_models(&server.base, Some(KEY)).unwrap_err();
    assert_eq!(f.kind, Some(Fault::Gone(GoneReason::SignIn)));
    assert!(f.is_account() && f.stops_connect());
    assert!(!f.words.contains(KEY), "{}", f.words);

    let host = "api.example.com";
    let kind = |status: Option<u16>, text: &str| Failure::classify(status, text, Some(KEY), host).kind;
    assert_eq!(kind(Some(402), r#"{"error":{"message":"Payment required"}}"#), Some(Fault::Gone(GoneReason::Billing)));
    assert_eq!(kind(Some(402), "{}"), Some(Fault::Gone(GoneReason::Billing)), "a bare 402 is the payment too");
    assert_eq!(kind(Some(429),r#"{"error":{"message":"Rate limit reached"}}"#), Some(Fault::Spent));
    assert_eq!(kind(Some(503), "upstream unavailable"), Some(Fault::Down));
    let refused = Failure::classify(Some(404), r#"{"error":{"message":"The model `x` does not exist"}}"#, Some(KEY), host);
    assert_eq!(refused.kind, None, "one model refused marks nothing");
    assert!(!refused.stops_connect());
    assert_eq!(refused.words, "api.example.com: The model `x` does not exist");
}

#[test]
fn an_unreachable_endpoint_is_never_an_account_failure() {
    use agent::accounts::GoneReason;
    let host = "api.example.com";
    // DNS gone: the network.
    let f = Failure::classify(None, "error sending request for url (https://api.example.com/v1/models): dns error: failed to lookup address information: nodename nor servname provided", Some(KEY), host);
    assert_eq!(f.kind, Some(Fault::Offline));
    assert!(!f.is_account());
    // A sign-in word beside a drop is still the network (the 30 Nov rule).
    let f = Failure::classify(None, "OAuth token refresh failed: getaddrinfo ENOTFOUND api.example.com", Some(KEY), host);
    assert_ne!(f.kind, Some(Fault::Gone(GoneReason::SignIn)));
    assert!(!f.is_account());
    // A timeout: down, not the account.
    let f = Failure::classify(None, "error sending request: operation timed out", Some(KEY), host);
    assert_eq!(f.kind, Some(Fault::Down));
    // Nothing listening on this Mac: a real refused connection.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let f = list_models(&format!("http://127.0.0.1:{port}/v1"), Some(KEY)).unwrap_err();
    assert_eq!(f.kind, Some(Fault::Down), "{f:?}");
    assert!(!f.is_account() && f.stops_connect());
}

#[test]
fn opencode_gets_one_provider_in_its_own_shape_and_keeps_the_rest() {
    let models = vec!["qwen3-coder".to_string(), "org/model:tag".to_string()];
    let old = json!({"model": "anthropic/claude", "permission": {"*": "allow"}, "mcp": {"heimdall": {"type": "local"}}, "provider": {"other": {"npm": "x"}}});
    let v2 = with_provider(old.clone(), Generation::V2, "https://api.example.com/v1", &models, Some("{file:/k}"));
    assert_eq!(v2["providers"][PROVIDER_ID], json!({"name": "Custom (api.example.com)", "package": "@opencode/ai/providers/openai-compatible",
        "settings": {"baseURL": "https://api.example.com/v1", "apiKey": "{file:/k}"},
        "models": {"qwen3-coder": {"name": "qwen3-coder"}, "org/model:tag": {"name": "org/model:tag"}}}));
    for k in ["model", "mcp"] { assert_eq!(v2[k], old[k], "{k} kept"); }
    assert_eq!(v2["permission"], old["permission"], "the user's permission rules stay (review1214)");
    assert_eq!(v2["provider"]["other"], json!({"npm": "x"}), "another provider kept");
    let v1 = with_provider(v2.clone(), Generation::V1, "http://localhost:8080/v1", &models[..1], None);
    assert_eq!(v1["provider"][PROVIDER_ID], json!({"npm": "@ai-sdk/openai-compatible", "name": "Custom (localhost)",
        "options": {"baseURL": "http://localhost:8080/v1"}, "models": {"qwen3-coder": {"name": "qwen3-coder"}}}), "keyless: no apiKey");
    assert!(v1.get("providers").is_none(), "the other shape's entry goes, and its empty section");
    let gone = without_provider(v1);
    assert!(gone["provider"].get(PROVIDER_ID).is_none());
    assert_eq!(gone["provider"]["other"], json!({"npm": "x"}));
}

/// ---- review1214 ---- OpenCode's provider allow and block lists are the user's: a connect never widens or overrides
/// them. One that keeps the provider out refuses the connect with words saying where; one that lets it in is left
/// byte for byte, and a disconnect leaves both lists as they are.
#[test]
fn opencodes_provider_lists_are_never_widened_or_overridden() {
    let models = vec!["qwen".to_string()];
    let refused = [
        (json!({"enabled_providers": ["opencode-go"], "model": "opencode-go/glm"}), "enabled_providers"),
        (json!({"enabled_providers": []}), "enabled_providers"),
        (json!({"disabled_providers": ["openai", "heimdall-custom"]}), "disabled_providers"),
        (json!({"enabled_providers": ["heimdall-custom"], "disabled_providers": ["heimdall-custom"]}), "disabled_providers"),
        (json!({"enabled_providers": "heimdall-custom"}), "enabled_providers"),
    ];
    for (old, list) in refused {
        let e = check_opencode(&old.to_string(), "{file:/k}", true).unwrap_err();
        assert!(e.contains(list), "{old}: {e}");
        for generation in [Generation::V1, Generation::V2] {
            assert!(plan_connect(&old.to_string(), generation, "http://127.0.0.1:8123/v1", &models, None, "{file:/k}", None).is_err(), "{old}");
        }
    }
    // Listed there already: allowed, and the lists stay exactly as written.
    let text = "{\n  \"enabled_providers\": [\"opencode-go\", \"heimdall-custom\"],\n  \"disabled_providers\": [\"openai\"],\n  \"model\": \"opencode-go/glm\"\n}\n";
    for generation in [Generation::V1, Generation::V2] {
        let on = plan_connect(text, generation, "http://127.0.0.1:8123/v1", &models, None, "{file:/k}", None).unwrap();
        assert!(on.starts_with("{\n  \"enabled_providers\": [\"opencode-go\", \"heimdall-custom\"],\n  \"disabled_providers\": [\"openai\"],\n  \"model\": \"opencode-go/glm\""), "{on}");
        let again = plan_connect(&on, generation, "http://127.0.0.1:8123/v1", &models, None, "{file:/k}", None).unwrap();
        assert_eq!(again, on, "{generation:?}: a second connect changes nothing");
        assert_eq!(plan_disconnect(&on, "{file:/k}").unwrap(), text, "{generation:?}: disconnect leaves the lists and restores the file");
    }
    // No lists: none is made; the Value shapes never touch them either.
    let none = with_provider(json!({}), Generation::V1, "http://127.0.0.1:8123/v1", &models, None);
    assert!(none.get("enabled_providers").is_none() && none.get("disabled_providers").is_none());
    let lists = json!({"enabled_providers": ["heimdall-custom"], "disabled_providers": ["x"]});
    assert_eq!(without_provider(with_provider(lists.clone(), Generation::V2, "http://127.0.0.1:8123/v1", &models, None)), lists);
}

/// ---- review1214 ---- A restrictive OpenCode file with ordered permission rules (nested ones included) and comments,
/// in both generations: connect adds only the provider and the title model, every other byte stays where it was, and
/// disconnect gives back the file exactly. No permission is written or reordered.
const RESTRICTIVE: &str = "{\n  // Toby's rules: the order is the precedence\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"permission\": {\n    \"*\": \"deny\",\n    \"bash\": {\n      \"git status\": \"allow\",\n      \"git *\": \"ask\",\n      \"*\": \"deny\", // last wins\n    },\n    \"edit\": \"ask\",\n    \"read\": { \"*.env\": \"deny\", \"*\": \"allow\" },\n  },\n  /* other providers */\n  \"provider\": { \"other\": { \"npm\": \"x\" } },\n  \"model\": \"opencode-go/glm\",\n}\n";

fn permission_block(text: &str) -> &str {
    let a = text.find("\"permission\"").unwrap();
    let b = a + text[a..].find("\n  },\n").unwrap();
    &text[a..b]
}

fn read_settings_text(text: &str) -> (Value, bool) {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("o.jsonc");
    std::fs::write(&f, text).unwrap();
    read_settings(&f).unwrap()
}

#[test]
fn connect_keeps_restrictive_ordered_permissions_and_comments_byte_for_byte() {
    let models = vec!["qwen3-coder".to_string()];
    for generation in [Generation::V1, Generation::V2] {
        let on = plan_connect(RESTRICTIVE, generation, "https://api.example.com/v1", &models, Some("{file:/k}"), "{file:/k}", Some("heimdall-custom/qwen3-coder")).unwrap();
        assert_eq!(permission_block(&on), permission_block(RESTRICTIVE), "{generation:?}");
        assert!(on.contains("// Toby's rules") && on.contains("/* other providers */") && on.contains("// last wins"), "{on}");
        assert_eq!(on.matches("allow").count(), RESTRICTIVE.matches("allow").count(), "no grant added: {on}");
        let (v, _) = read_settings_text(&on);
        // The order in the text is the order OpenCode reads (whatever serde_json's map keeps): nested rules included.
        let at = |k: &str| on.find(k).unwrap();
        assert!(at("\"git status\"") < at("\"git *\"") && at("\"git *\"") < at("\"*\": \"deny\", // last wins"), "{generation:?}: nested rules keep their order");
        assert!(at("\"*\": \"deny\",\n    \"bash\"") < at("\"edit\"") && at("\"edit\"") < at("\"read\""));
        assert_eq!(v["permission"], read_settings_text(RESTRICTIVE).0["permission"]);
        assert_eq!(v["provider"]["other"], json!({"npm": "x"}));
        assert_eq!(v["small_model"], "heimdall-custom/qwen3-coder");
        let section = match generation { Generation::V1 => "provider", Generation::V2 => "providers" };
        assert_eq!(v[section][PROVIDER_ID]["models"], json!({"qwen3-coder": {"name": "qwen3-coder"}}));
        assert_eq!(plan_disconnect(&on, "{file:/k}").unwrap(), RESTRICTIVE, "{generation:?}: disconnect restores the file exactly");
    }
    // On a real file through connect and disconnect: the same bytes come back.
    let server = good();
    for generation in [Generation::V1, Generation::V2] {
        let (_d, env) = home();
        let file = opencode_dir(&env.home).join("opencode.jsonc");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, RESTRICTIVE).unwrap();
        let host = FakeHost { generation: Some(generation), ..FakeHost::default() };
        connect(&env, &server.base, KEY, &host).unwrap();
        let on = std::fs::read_to_string(&file).unwrap();
        assert_eq!(permission_block(&on), permission_block(RESTRICTIVE));
        assert!(!on.contains(KEY));
        disconnect(&env, &host).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), RESTRICTIVE, "{generation:?}");
    }
}

/// ---- review1214 ---- Files Heimdall cannot edit exactly are refused before any side effect: nothing in the
/// Keychain, no key file, no T3 change, the file untouched; a disconnect refused the same way forgets nothing.
#[test]
fn uneditable_or_conflicting_opencode_files_are_refused_before_any_side_effect() {
    let server = good();
    let foreign_v1 = json!({"provider": {"heimdall-custom": {"npm": "@ai-sdk/openai-compatible", "name": "Mine", "options": {"baseURL": "https://x/v1", "apiKey": "{env:MY_KEY}"}}}}).to_string();
    let foreign_v2 = json!({"providers": {"heimdall-custom": {"name": "Custom (x)", "package": "@opencode/ai/providers/openai-compatible", "settings": {"baseURL": "https://x/v1"}, "models": {"m": {"name": "m", "limit": {"context": 8}}}}}}).to_string();
    let cases = [
        ("{\"model\": \"a\", \"model\": \"b\"}".to_string(), "twice"),
        ("{\"permission\": {\"bash\": {\"*\": \"deny\", \"*\": \"allow\"}}}".to_string(), "twice"),
        ("[1, 2]".to_string(), "not an object"),
        ("{\"model\": \"a\"".to_string(), "not JSON"),
        ("{\"provider\": [\"heimdall-custom\"]}".to_string(), "not an object"),
        ("{\"providers\": \"x\"}".to_string(), "not an object"),
        ("{\"enabled_providers\": [\"opencode-go\"]}".to_string(), "enabled_providers"),
        (foreign_v1, "did not write"),
        (foreign_v2, "did not write"),
    ];
    for (text, why) in cases {
        let (_d, env) = home();
        let file = opencode_config(&env.home);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, &text).unwrap();
        let t3_before = std::fs::read_to_string(t3_settings(&env.home)).unwrap();
        let host = FakeHost::default();
        let e = connect(&env, &server.base, KEY, &host).unwrap_err();
        assert!(e.contains(why), "{text}: {e}");
        assert!(!e.contains(KEY));
        assert!(host.saved.lock().unwrap().is_none(), "{text}: nothing kept in the Keychain");
        assert!(!opencode_dir(&env.home).join(KEY_FILE).exists(), "{text}: no key file");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "{text}: untouched");
        assert_eq!(std::fs::read_to_string(t3_settings(&env.home)).unwrap(), t3_before, "{text}: T3 untouched");
        assert!(!env.data.join("harness-backups").exists(), "{text}: no backup either");
        if why == "enabled_providers" { continue; }
        // Disconnect refuses the same file and forgets nothing.
        std::fs::write(opencode_dir(&env.home).join(KEY_FILE), "kept").unwrap();
        *host.saved.lock().unwrap() = Some(("b".into(), None));
        assert!(disconnect(&env, &host).is_err(), "{text}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        assert!(opencode_dir(&env.home).join(KEY_FILE).exists() && host.saved.lock().unwrap().is_some(), "{text}: nothing forgotten");
    }
}

/// ---- review1214 ---- Retries and upgrades of Heimdall's own entry keep working: a second connect with the same
/// endpoint writes nothing, a new URL or key replaces the owned entry in place, 1.x to 2.x moves it, and a second
/// disconnect is a no-op.
#[test]
fn owned_provider_updates_retries_and_disconnects_keep_working() {
    let models = vec!["qwen".to_string()];
    let k = "{file:/k}";
    let v1 = plan_connect("", Generation::V1, "http://127.0.0.1:1/v1", &models, Some(k), k, None).unwrap();
    assert_eq!(plan_connect(&v1, Generation::V1, "http://127.0.0.1:1/v1", &models, Some(k), k, None).unwrap(), v1, "a retry changes nothing");
    let moved = plan_connect(&v1, Generation::V1, "https://api.example.com/v1", &["a".to_string(), "b".to_string()], None, k, None).unwrap();
    let (v, _) = read_settings_text(&moved);
    assert_eq!(v["provider"][PROVIDER_ID]["options"], json!({"baseURL": "https://api.example.com/v1"}));
    assert_eq!(v["provider"][PROVIDER_ID]["models"].as_object().unwrap().len(), 2);
    let v2 = plan_connect(&moved, Generation::V2, "https://api.example.com/v1", &models, Some(k), k, None).unwrap();
    let (v, _) = read_settings_text(&v2);
    assert!(v.get("provider").is_none(), "the 1.x entry and its emptied section go: {v2}");
    assert!(v["providers"][PROVIDER_ID].is_object());
    let off = plan_disconnect(&v2, k).unwrap();
    assert_eq!(read_settings_text(&off).0, json!({}));
    assert_eq!(plan_disconnect(&off, k).unwrap(), off, "a second disconnect is a no-op");
    // A real home: connect twice, the second writes nothing; disconnect twice.
    let server = good();
    let (_d, env) = home();
    let host = FakeHost::default();
    connect(&env, &server.base, KEY, &host).unwrap();
    let first = std::fs::read_to_string(opencode_config(&env.home)).unwrap();
    let again = connect(&env, &server.base, KEY, &host).unwrap();
    assert!(again.lines.iter().any(|l| l.contains("OpenCode settings unchanged")), "{:?}", again.lines);
    assert_eq!(std::fs::read_to_string(opencode_config(&env.home)).unwrap(), first);
    disconnect(&env, &host).unwrap();
    disconnect(&env, &host).unwrap();
    assert!(!opencode_dir(&env.home).join(KEY_FILE).exists());
}

/// ---- review1214 ---- A file changed on disk between Heimdall's read and its write is never overwritten.
#[test]
fn a_file_changed_on_disk_is_not_overwritten() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("opencode.json");
    std::fs::write(&f, "{\"a\": 2}").unwrap();
    assert!(write_text(&f, Some("{\"a\": 1}"), "{\"a\": 3}").unwrap_err().contains("changed"));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"a\": 2}");
    assert!(write_text(&d.path().join("new.json"), Some("{}"), "{}").is_err(), "a file that vanished is refused too");
    assert!(write_text(&f, None, "{}").is_err(), "a file that appeared is refused too");
    write_text(&f, Some("{\"a\": 2}"), "{\"a\": 3}").unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"a\": 3}");
}

#[test]
fn t3_codes_opencode_instance_is_turned_on_and_nothing_else_moves() {
    let bin = Path::new("/Users/u/.opencode/bin/opencode");
    let (v, id) = with_opencode_enabled(json!({"providerInstances": {"claudeAgent": {"driver": "claudeAgent", "enabled": true}}, "x": 1}), bin);
    assert_eq!(id, T3_INSTANCE);
    assert_eq!(v["providerInstances"]["opencode"], json!({"driver": "opencode", "enabled": true, "config": {"binaryPath": "/Users/u/.opencode/bin/opencode"}}));
    assert_eq!(v["providerInstances"]["claudeAgent"], json!({"driver": "claudeAgent", "enabled": true}));
    assert_eq!(v["x"], 1);
    // One already there under its own id, off twice over, with a path that exists: on, its path kept.
    let exists = std::env::current_exe().unwrap();
    let (v, id) = with_opencode_enabled(json!({"providerInstances": {"oc_work": {"driver": "opencode", "enabled": false, "displayName": "OC", "config": {"enabled": false, "binaryPath": exists.display().to_string()}}}}), bin);
    assert_eq!(id, "oc_work");
    let i = &v["providerInstances"]["oc_work"];
    assert_eq!((i["enabled"].clone(), i["config"]["enabled"].clone(), i["displayName"].clone()), (json!(true), json!(true), json!("OC")));
    assert_eq!(i["config"]["binaryPath"], json!(exists.display().to_string()));
    // A path that no longer exists is replaced.
    let (v, _) = with_opencode_enabled(json!({"providerInstances": {"opencode": {"driver": "opencode", "config": {"binaryPath": "/gone/opencode"}}}}), bin);
    assert_eq!(v["providerInstances"]["opencode"]["config"]["binaryPath"], json!(bin.display().to_string()));
    // The id taken by another driver: a second id.
    let (_, id) = with_opencode_enabled(json!({"providerInstances": {"opencode": {"driver": "acpRegistry"}}}), bin);
    assert_eq!(id, "opencode_heimdall");
}

#[test]
fn jsonc_is_read_without_its_comments_and_strings_stay() {
    let text = "{\n  // the model\n  \"model\": \"a//b\", /* block, with } */\n  \"url\": \"http://x/*y*/\",\n  \"list\": [1, 2,],\n  \"s\": \"q\\\"//\",\n}\n";
    let v: Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
    assert_eq!(v, json!({"model": "a//b", "url": "http://x/*y*/", "list": [1, 2], "s": "q\"//"}));
}

#[test]
fn the_generation_is_read_from_the_version() {
    assert_eq!(generation_of("2.4.4\n"), Some(Generation::V2));
    assert_eq!(generation_of("opencode 1.18.31"), Some(Generation::V1));
    assert_eq!(generation_of("v2.0.0"), Some(Generation::V2));
    assert_eq!(generation_of("command not found"), None);
}

#[test]
fn opencode_is_looked_for_in_t3s_path_first_then_the_usual_places() {
    let home = Path::new("/Users/u");
    let c = opencode_candidates(home, Some(Path::new("/custom/opencode")), Some("/usr/bin:/opt/homebrew/bin"));
    assert_eq!(c[0], PathBuf::from("/custom/opencode"));
    assert_eq!(c[1], home.join(".opencode/bin/opencode"));
    assert!(c.contains(&PathBuf::from("/usr/bin/opencode")));
    assert_eq!(c.iter().filter(|p| **p == PathBuf::from("/opt/homebrew/bin/opencode")).count(), 1, "PATH adds no duplicate");
    assert!(opencode_candidates(home, Some(Path::new("relative/opencode")), None)[0] != PathBuf::from("relative/opencode"));
}

#[test]
fn connect_writes_opencode_and_t3_and_the_key_is_in_no_log_or_settings_file() {
    use std::os::unix::fs::PermissionsExt;
    let server = good();
    let (_d, env) = home();
    let host = FakeHost::default();
    let done = connect(&env, &server.base, KEY, &host).unwrap();
    assert_eq!(done.models, ["text-embedding-3", "qwen3-coder"]);
    assert_eq!(done.instance, T3_INSTANCE);
    assert_eq!(Connected::slug("qwen3-coder"), "heimdall-custom/qwen3-coder");
    assert_eq!(host.saved.lock().unwrap().clone(), Some((server.base.clone(), Some(KEY.to_string()))), "the Keychain keeps the key");
    // The key: in its own 0600 file, and nowhere else.
    let key_file = opencode_dir(&env.home).join(KEY_FILE);
    assert_eq!(std::fs::read_to_string(&key_file).unwrap(), KEY);
    assert_eq!(std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777, 0o600);
    let config = std::fs::read_to_string(opencode_config(&env.home)).unwrap();
    let t3 = std::fs::read_to_string(t3_settings(&env.home)).unwrap();
    for (what, text) in [("log", done.lines.join("\n")), ("OpenCode settings", config.clone()), ("T3 settings", t3.clone())] {
        assert!(!text.contains(KEY), "the key is in the {what}: {text}");
    }
    let config: Value = serde_json::from_str(&config).unwrap();
    assert_eq!(config["providers"][PROVIDER_ID]["settings"]["apiKey"], json!(format!("{{file:{}}}", key_file.display())));
    let t3: Value = serde_json::from_str(&t3).unwrap();
    assert_eq!(t3["providerInstances"]["opencode"]["enabled"], true);
    assert_eq!(t3["idleCompaction"], "onReturn", "T3's other settings stay");
    // Disconnect: the provider and the key file go; T3's instance stays on.
    disconnect(&env, &host).unwrap();
    assert!(!key_file.exists());
    let config: Value = serde_json::from_str(&std::fs::read_to_string(opencode_config(&env.home)).unwrap()).unwrap();
    assert!(config.get("providers").is_none_or(|p| p.get(PROVIDER_ID).is_none()));
    assert_eq!(host.saved.lock().unwrap().clone(), None);
}

/// VM run C, 5 Dec: a new T3 Code with no agent account has run (its data folder) but written no settings.json yet;
/// connect creates it with only the OpenCode instance. With no data folder at all, T3 Code has not run: refused.
#[test]
fn connect_creates_t3s_settings_when_t3_has_run_but_written_none() {
    let server = good();
    let (_d, env) = home();
    std::fs::remove_file(t3_settings(&env.home)).unwrap();
    let done = connect(&env, &server.base, KEY, &FakeHost::default()).unwrap();
    assert_eq!(done.instance, T3_INSTANCE);
    let t3: Value = serde_json::from_str(&std::fs::read_to_string(t3_settings(&env.home)).unwrap()).unwrap();
    assert_eq!(t3["providerInstances"]["opencode"]["enabled"], true);
    assert_eq!(t3.as_object().unwrap().len(), 1, "only the instance: T3 keeps its defaults for the rest");
    std::fs::remove_dir_all(env.home.join(".t3")).unwrap();
    let e = connect(&env, &server.base, KEY, &FakeHost::default()).unwrap_err();
    assert!(e.contains("open it once"), "{e}");
    assert!(!t3_settings(&env.home).exists());
}

#[test]
fn a_refused_key_stops_connect_with_nothing_written_and_no_key_in_the_words() {
    let server = fake(|target| match target {
        "GET /v1/models" => (200, json!({"data": [{"id": "m"}]}).to_string()),
        "POST /v1/chat/completions" => (401, json!({"error": {"message": format!("invalid api key {KEY}")}}).to_string()),
        _ => (404, "{}".into()),
    });
    let (_d, env) = home();
    let host = FakeHost::default();
    let before = std::fs::read_to_string(t3_settings(&env.home)).unwrap();
    let e = connect(&env, &server.base, KEY, &host).unwrap_err();
    assert!(!e.contains(KEY), "{e}");
    assert!(e.contains("refused the key"), "{e}");
    assert_eq!(host.saved.lock().unwrap().clone(), None, "nothing kept");
    assert!(!opencode_dir(&env.home).join(KEY_FILE).exists());
    assert!(!opencode_config(&env.home).exists());
    assert_eq!(std::fs::read_to_string(t3_settings(&env.home)).unwrap(), before);
}

#[test]
fn a_commented_opencode_file_is_backed_up_and_keeps_its_comments() {
    let server = good();
    let (_d, env) = home();
    let dir = opencode_dir(&env.home);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("opencode.jsonc"), "{\n  // mine\n  \"model\": \"anthropic/claude\",\n}\n").unwrap();
    connect(&env, &server.base, "", &FakeHost { generation: Some(Generation::V1), ..Default::default() }).unwrap();
    let text = std::fs::read_to_string(dir.join("opencode.jsonc")).unwrap();
    assert!(text.starts_with("{\n  // mine\n  \"model\": \"anthropic/claude\","), "comments kept in place (review1214): {text}");
    let (v, _) = read_settings(&dir.join("opencode.jsonc")).unwrap();
    assert_eq!(v["model"], "anthropic/claude");
    assert!(v["provider"][PROVIDER_ID]["options"].get("apiKey").is_none(), "keyless");
    let backups: Vec<_> = std::fs::read_dir(env.data.join("harness-backups")).unwrap().flatten().collect();
    assert_eq!(backups.len(), 1);
    assert!(std::fs::read_to_string(backups[0].path()).unwrap().contains("// mine"));
}

#[test]
fn an_agents_setup_of_a_custom_server_reaches_opencode_and_t3_like_a_paste() {
    // `Heimdall setup --provider custom --custom-url …` in Heimdall T3 (4 Dec 21:45: it kept only the Keychain items).
    if !ROUTED { return; }
    let server = good();
    let (_d, env) = home();
    let host = FakeHost::default();
    agent::accounts::isolate_this_thread();
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into(), "codex".into()]));
    assert_eq!(crate::setup_cli::connect_custom(agent::provider::CUSTOM, &server.base, "", &env, &host).unwrap().map(|d| d.instance).as_deref(), Some(T3_INSTANCE),
        "the app hears which instance joins the allowed accounts");
    assert_eq!(host.saved.lock().unwrap().clone(), Some((server.base.clone(), None)), "the Keychain keeps the URL");
    let (opencode, _) = read_settings(&opencode_config(&env.home)).unwrap();
    assert!(opencode["providers"][PROVIDER_ID]["models"]["qwen3-coder"].is_object(), "OpenCode has the endpoint's models: {opencode}");
    let (t3, _) = read_settings(&t3_settings(&env.home)).unwrap();
    assert_eq!(t3["providerInstances"][T3_INSTANCE]["enabled"], true, "T3's OpenCode instance is on");
    // A dead endpoint stops it with nothing written.
    let (_d2, env2) = home();
    assert!(crate::setup_cli::connect_custom(agent::provider::CUSTOM, "http://127.0.0.1:9/v1", "", &env2, &host).is_err());
    assert!(!opencode_config(&env2.home).exists());
}

#[test]
fn connect_needs_t3_code_set_up() {
    let server = good();
    let (_d, env) = home();
    std::fs::remove_dir_all(env.home.join(".t3")).unwrap();   // T3 Code never ran (a missing settings.json alone is fine)
    let host = FakeHost::default();
    assert!(connect(&env, &server.base, KEY, &host).unwrap_err().contains("T3 Code"));
    assert!(host.saved.lock().unwrap().is_none(), "nothing kept in the Keychain");
    assert!(!opencode_config(&env.home).exists(), "nothing written");
    // A dead server says so first, before T3 Code is opened (review 1205).
    assert!(!connect(&env, "http://127.0.0.1:9/v1", KEY, &host).unwrap_err().contains("T3 Code"));
}

/// Review 1205 / VM run D: T3 Code installed and connected but never run (no data folder): connect opens it (the
/// host's `start_t3`) and goes on once its data folder is there; the settings file is then created.
#[test]
fn connect_opens_t3_code_when_it_never_ran() {
    struct Starts(FakeHost);
    impl Host for Starts {
        fn save_endpoint(&self, base: &str, key: Option<&str>) -> Result<(), String> { self.0.save_endpoint(base, key) }
        fn forget_endpoint(&self) -> Result<(), String> { self.0.forget_endpoint() }
        fn opencode(&self, env: &Env, t3: Option<&Path>) -> Result<(PathBuf, Generation), String> { self.0.opencode(env, t3) }
        fn reload(&self, b: &Path, g: Generation) -> Option<String> { self.0.reload(b, g) }
        fn start_t3(&self, env: &Env) -> bool { std::fs::create_dir_all(env.home.join(".t3/userdata")).is_ok() }
    }
    let server = good();
    let (_d, env) = home();
    std::fs::remove_dir_all(env.home.join(".t3")).unwrap();
    let done = connect(&env, &server.base, KEY, &Starts(FakeHost::default())).unwrap();
    assert_eq!(done.instance, T3_INSTANCE);
    assert!(t3_settings(&env.home).is_file());
}

#[test]
fn scrub_takes_the_key_out() {
    assert_eq!(scrub(&format!("bad key {KEY}!"), Some(KEY)), "bad key [key]!");
    assert_eq!(scrub("abc", Some("ab")), "abc", "too short to be a key");
    assert_eq!(scrub("abc", None), "abc");
}

#[test]
fn only_the_t3_edition_routes_the_custom_provider() {
    assert_eq!(routes(agent::provider::CUSTOM), crate::edition::RELAY_ONLY);
    assert!(!routes(agent::provider::CUSTOM_ANTHROPIC));
    assert!(!routes(agent::provider::ANTHROPIC));
}

/// ---- custom1204 ---- Lab: the fixed connect on this Mac's real OpenCode and T3 settings, for a build that is not
/// installed yet. Opt-in: `HEIMDALL_LAB_CUSTOM_URL=http://127.0.0.1:8124/v1 cargo test … lab_connect_this_mac -- --ignored`.
/// The Keychain step is skipped (the installed app's `Heimdall setup --provider custom` keeps the URL there, signed as
/// the app, so the app never asks for Keychain access); OpenCode is found and reloaded for real.
#[test]
#[ignore = "lab: writes this Mac's real OpenCode and T3 settings"]
fn lab_connect_this_mac() {
    struct NoKeychain;
    impl Host for NoKeychain {
        fn save_endpoint(&self, _base: &str, _key: Option<&str>) -> Result<(), String> { Ok(()) }
        fn forget_endpoint(&self) -> Result<(), String> { Ok(()) }
        fn opencode(&self, env: &Env, t3: Option<&Path>) -> Result<(PathBuf, Generation), String> { Real.opencode(env, t3) }
        fn reload(&self, binary: &Path, generation: Generation) -> Option<String> { Real.reload(binary, generation) }
    }
    let url = std::env::var("HEIMDALL_LAB_CUSTOM_URL").expect("HEIMDALL_LAB_CUSTOM_URL");
    let env = Env { home: PathBuf::from(std::env::var("HOME").unwrap()), data: PathBuf::from(std::env::var("HEIMDALL_LAB_DATA").expect("HEIMDALL_LAB_DATA")) };
    let done = connect(&env, &url, "", &NoKeychain).unwrap();
    for l in &done.lines { println!("{l}"); }
}

/// ---- custom1204 allow ---- Found live 4 Dec 22:11: Background Tasks ▸ Model took the Custom Qwen, but its jobs ran on
/// Haiku because `opencode` was not on the allowed accounts. Pasting the endpoint is the user's choice to use it: the
/// connect says the instance joins the list and sends the app the action that adds it.
#[test]
fn a_custom_connect_puts_its_opencode_instance_on_the_allowed_accounts() {
    if !ROUTED { return; }
    let server = good();
    let (_d, env) = home();
    agent::accounts::isolate_this_thread();
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into(), "codex".into(), "antigravity".into()]));
    let done = connect(&env, &server.base, "", &FakeHost::default()).unwrap();
    assert_eq!(done.instance, T3_INSTANCE);
    assert!(done.lines.iter().any(|l| l.contains("`opencode` joins the allowed accounts")), "said in its result: {:?}", done.lines);
    assert_eq!(allow_action(&done.instance), ui::UiAction::AllowAccount { instance: "opencode".into(), why: ALLOW_WHY.into() });
    // Already allowed (or every account allowed): nothing to say.
    agent::accounts::set_allowed(None);
    let (_d2, env2) = home();
    assert!(!connect(&env2, &server.base, "", &FakeHost::default()).unwrap().lines.iter().any(|l| l.contains("joins the allowed")));
    // ---- agent install ---- `setup --verify` reads the endpoint back from OpenCode's settings; the adopt action names
    // the tested model.
    let (base, key, models) = saved_in_opencode(&env.home).unwrap();
    assert_eq!((base, key, models.contains(&"qwen3-coder".to_string())), (server.base.clone(), None, true));
    assert!(probe_saved(&env.home).unwrap().is_ok());
    assert!(saved_in_opencode(&home().1.home).is_none() && probe_saved(&home().1.home).is_none());
    assert!(matches!(adopt_action("opencode", &done.models), Some(ui::UiAction::AdoptCustomModel { ref model, .. }) if model.starts_with("heimdall-custom/")));
    assert!(is_custom_model("heimdall-custom/unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M") && !is_custom_model("heimdall-customer/x") && !is_custom_model("opencode-go/glm-5.3-flash"));
}

// ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58 point 3)
/// OpenCode titles a thread on the chosen local model, never one it picks for itself: connect names the endpoint's
/// model when no title model is set, the relay's start names the model it runs, a cloud title model the user chose
/// stays, and Disconnect takes the Custom one away.
#[test]
fn opencodes_title_model_is_the_chosen_local_model() {
    assert_eq!(with_small_model(json!({"model": "x"}), Some("heimdall-custom/qwen")), json!({"model": "x", "small_model": "heimdall-custom/qwen"}));
    assert_eq!(with_small_model(json!({"small_model": "heimdall-custom/old"}), Some("heimdall-custom/qwen"))["small_model"], "heimdall-custom/qwen");
    assert_eq!(with_small_model(json!({"small_model": "ollama/qwen3"}), Some("heimdall-custom/qwen"))["small_model"], "heimdall-custom/qwen", "local to local follows the choice");
    assert_eq!(with_small_model(json!({"small_model": "anthropic/claude-haiku"}), Some("heimdall-custom/qwen"))["small_model"], "anthropic/claude-haiku", "his own cloud pick stays");
    assert!(with_small_model(json!({"small_model": "heimdall-custom/qwen", "a": 1}), None).get("small_model").is_none());
    assert_eq!(with_small_model(json!({"small_model": "ollama/qwen3"}), None)["small_model"], "ollama/qwen3", "Disconnect takes only the Custom one");
    // Connect: the tested model, in both generations' files.
    let server = good();
    for generation in [Generation::V1, Generation::V2] {
        let (_d, env) = home();
        connect(&env, &server.base, "", &FakeHost { generation: Some(generation), ..FakeHost::default() }).unwrap();
        let config: Value = serde_json::from_str(&std::fs::read_to_string(opencode_config(&env.home)).unwrap()).unwrap();
        assert_eq!(config["small_model"], "heimdall-custom/qwen3-coder", "{generation:?}");
        // The relay starts on another of its models: titles follow; written once.
        assert!(set_title_model(&env, "heimdall-custom/text-embedding-3").unwrap());
        assert!(!set_title_model(&env, "heimdall-custom/text-embedding-3").unwrap(), "unchanged: not written again");
        let config: Value = serde_json::from_str(&std::fs::read_to_string(opencode_config(&env.home)).unwrap()).unwrap();
        assert_eq!(config["small_model"], "heimdall-custom/text-embedding-3");
        disconnect(&env, &FakeHost::default()).unwrap();
        let config: Value = serde_json::from_str(&std::fs::read_to_string(opencode_config(&env.home)).unwrap()).unwrap();
        assert!(config.get("small_model").is_none(), "no title model left pointing at a provider that is gone");
    }
    // A title model he set is kept by connect; no OpenCode file: nothing is made.
    let (_d, env) = home();
    std::fs::create_dir_all(opencode_dir(&env.home)).unwrap();
    std::fs::write(opencode_config(&env.home), json!({"small_model": "anthropic/claude-haiku"}).to_string()).unwrap();
    connect(&env, &server.base, "", &FakeHost::default()).unwrap();
    let config: Value = serde_json::from_str(&std::fs::read_to_string(opencode_config(&env.home)).unwrap()).unwrap();
    assert_eq!(config["small_model"], "anthropic/claude-haiku");
    let (_d, env) = home();
    assert!(!set_title_model(&env, "heimdall-custom/qwen").unwrap());
    assert!(!opencode_config(&env.home).exists());
    // ---- review1214 ---- The relay's title edit keeps comments and rule order, and refuses an ambiguous file.
    let (_d, env) = home();
    let file = opencode_dir(&env.home).join("opencode.jsonc");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, RESTRICTIVE).unwrap();
    assert!(set_title_model(&env, "heimdall-custom/qwen").unwrap());
    let on = std::fs::read_to_string(&file).unwrap();
    assert_eq!(permission_block(&on), permission_block(RESTRICTIVE));
    assert!(on.starts_with(&RESTRICTIVE[..RESTRICTIVE.len() - 3]) && on.contains("\"small_model\": \"heimdall-custom/qwen\""), "{on}");
    assert!(set_title_model(&env, "heimdall-custom/other").unwrap());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), on.replace("heimdall-custom/qwen", "heimdall-custom/other"), "replaced in place");
    let dup = "{\"small_model\": \"ollama/a\", \"small_model\": \"anthropic/b\"}";
    std::fs::write(&file, dup).unwrap();
    assert!(set_title_model(&env, "heimdall-custom/qwen").unwrap_err().contains("twice"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), dup);
}

/// VM run C, 5 Dec: T3's short list per provider left the Custom models out; the search's are added to the same
/// instance, once, and nothing else moves.
#[test]
fn t3s_search_adds_the_custom_models_its_short_list_left_out() {
    let mut catalog = json!({"providers": [
        {"providerInstanceId": "opencode", "driverKind": "opencode", "models": [{"id": "opencode/beam-free"}]},
        {"providerInstanceId": "claudeAgent", "driverKind": "claudeAgent", "models": [{"id": "claude-haiku-5-5"}]}
    ]});
    let found = json!({"providers": [
        {"providerInstanceId": "opencode", "driverKind": "opencode", "models": [{"id": "heimdall-custom/stub-1", "options": [{"id": "agent"}]}, {"id": "opencode/beam-free"}]},
        {"providerInstanceId": "claudeAgent", "models": []}
    ]});
    add_custom_models(&mut catalog, &found);
    add_custom_models(&mut catalog, &found);
    let ids = |i: usize| catalog["providers"][i]["models"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(ids(0), ["opencode/beam-free", "heimdall-custom/stub-1"]);
    assert_eq!(ids(1), ["claude-haiku-5-5"]);
    assert_eq!(catalog["providers"][0]["models"][1]["options"][0]["id"], "agent", "its options come along");
}
