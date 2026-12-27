//! `heimdall-emergency mcp` as Claude Code runs it: the real binary over stdio, one JSON message per line.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn session(data: &std::path::Path, thread: Option<&str>, lines: &[Value]) -> Vec<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_heimdall-emergency"));
    cmd.args(["--data-dir", data.to_str().unwrap(), "mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).env_remove("T3CODE_THREAD_ID");
    if let Some(t) = thread { cmd.env("T3CODE_THREAD_ID", t); }
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut answers = Vec::new();
    for l in lines {
        writeln!(stdin, "{l}").unwrap();
        if l.get("id").is_none() { continue; }
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        answers.push(serde_json::from_str(&line).unwrap());
    }
    drop(stdin);
    assert!(child.wait().unwrap().success(), "the server ends when Claude closes stdin");
    answers
}

/// Claude's handshake, then a list and a call, from a thread that is not the relay's: it is served, lists nothing,
/// and is refused.
#[test]
fn claude_s_handshake_works_and_another_thread_gets_nothing() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("emergency")).unwrap();
    std::fs::write(d.path().join("emergency/connection.json"), json!({"url":"http://127.0.0.1:9/mcp","token":"t","thread":"t-relay"}).to_string()).unwrap();
    let a = session(d.path(), Some("t-worker"), &[
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"claude-code","version":"2"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"speak","arguments":{"text":"hi"}}}),
    ]);
    assert_eq!(a[0]["result"]["serverInfo"]["name"], heimdall_emergency::mcp::NAME);
    assert_eq!(a[0]["result"]["capabilities"]["tools"]["listChanged"], true);
    assert_eq!(a[1]["result"]["tools"], json!([]));
    assert_eq!((a[2]["id"].clone(), a[2]["result"]["isError"].clone()), (json!(2), json!(true)));
    assert_eq!(a[2]["result"]["content"][0]["text"], heimdall_emergency::mcp::NOT_RELAY);
}

#[test]
fn relay_cli_explicit_root_requires_the_relay_and_reports_local_lookup_failure() {
    use std::io::Read;
    use std::time::Duration;
    let lab = tempfile::tempdir().unwrap();
    let home = lab.path().join("empty");
    std::fs::create_dir(&home).unwrap();
    let data = lab.path().join("Relay's Data");
    let path = data.join("emergency/connection.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    std::fs::write(&path, json!({"url":url,"token":"fixture-only","thread":"relay"}).to_string()).unwrap();
    let run = |id: Option<&str>, args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_heimdall-emergency"));
        cmd.env_clear().env("HOME", &home).arg("--data-dir").arg(&data).args(args);
        if let Some(id) = id { cmd.env("T3CODE_THREAD_ID", id); }
        cmd.output().unwrap()
    };
    let call = ["call", "emergency_status"];
    let mock = std::thread::spawn(move || {
        let (mut socket, _) = server.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut len = None;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" { break; }
            if let Some(n) = line.strip_prefix("Content-Length: ") { len = Some(n.trim().parse::<usize>().unwrap()); }
        }
        let mut body = vec![0; len.unwrap()];
        reader.read_exact(&mut body).unwrap();
        let request: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(request["params"]["name"], "emergency_status");
        let answer = json!({"result":{"content":[{"type":"text","text":"fixture answer"}]}}).to_string();
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{answer}", answer.len()).unwrap();
        server
    });
    let ok = run(Some("relay"), &call);
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(ok.stdout, b"fixture answer\n");
    let server = mock.join().unwrap();
    server.set_nonblocking(true).unwrap();
    for id in [None, Some("worker")] {
        for args in [&call[..], &["tools"]] {
            let out = run(id, args);
            assert_eq!(out.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&out.stderr).contains(heimdall_emergency::mcp::NOT_RELAY));
            assert_eq!(server.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        }
    }
    std::fs::remove_file(&path).unwrap();
    let missing = run(None, &call);
    assert_eq!(missing.status.code(), Some(2));
    let error = String::from_utf8(missing.stderr).unwrap();
    assert!(error.contains("Cannot read local connection file") && error.contains(path.to_str().unwrap()));
    assert!(!error.contains("revoked") && !error.contains("fixture-only"));
}
