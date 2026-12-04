//! Secrets never reach the journal (integrator's decision, 20 Nov; Vault rule "never expose credentials"): tool inputs and
//! outputs are masked with Heimdall's tool-log redaction (`crates/agent/src/tool_log.rs` `redact`, copied byte for byte
//! below as [`redact_line`]; a test in the agent crate keeps the two equal), plus PEM private-key blocks. Everything
//! else is kept byte for byte.

use crate::{Kind, Record};
use serde_json::Value;

const MASK: &[u8] = b"[redacted]";
/// Prefixes of API keys and access tokens; the token after one (8 characters or more) is masked.
const KEY_PREFIXES: [&str; 12] = ["sk-", "sk_", "pk_live_", "rk_live_", "ghp_", "gho_", "ghs_", "github_pat_", "xox", "hf_", "glpat-", "aiza"];
/// Names whose value is a secret: an identifier ending in one of these, then `=` or `:`, masks its value.
const SECRET_NAMES: [&str; 11] = ["api_key", "apikey", "api-key", "token", "secret", "password", "passwd", "private_key", "access_key", "credential", "credentials"];
/// Secrets never reach the log (review 19 Oct): the text with every API key, `Bearer`/`Basic` credential and secret
/// `name=value` value replaced by `[redacted]`. Everything else is kept byte for byte.
pub fn redact_line(text: &str) -> String {
    let b = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let lower = lower.as_bytes();
    let token = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'/' | b'+' | b'=' | b'~');
    let ident = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
    let run = |from: usize, ok: &dyn Fn(u8) -> bool| (from..b.len()).find(|&j| !ok(b[j])).unwrap_or(b.len());
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if boundary {
            // `sk-…`, `ghp_…`: the whole token.
            if let Some(p) = KEY_PREFIXES.iter().find(|p| lower[i..].starts_with(p.as_bytes())) {
                let end = run(i + p.len(), &token);
                if end - i - p.len() >= 8 {
                    out.extend_from_slice(MASK);
                    i = end;
                    continue;
                }
            }
            // `Bearer …`, `Basic …`: the scheme stays, the credential goes.
            if let Some(scheme) = ["bearer ", "basic "].iter().find(|s| lower[i..].starts_with(s.as_bytes())) {
                let start = run(i + scheme.len(), &|c| c == b' ');
                let end = run(start, &token);
                if end - start >= 8 {
                    out.extend_from_slice(&b[i..start]);
                    out.extend_from_slice(MASK);
                    i = end;
                    continue;
                }
            }
            // `api_key=…`, `"token": "…"`, `OPENAI_API_KEY: …`: the value.
            let name_end = run(i, &ident);
            if name_end > i && SECRET_NAMES.iter().any(|n| lower[i..name_end].ends_with(n.as_bytes())) {
                let mut j = name_end;
                let skip = |j: &mut usize, set: &[u8]| while *j < b.len() && set.contains(&b[*j]) { *j += 1; };
                skip(&mut j, b"\\\"' ");
                if j < b.len() && (b[j] == b'=' || b[j] == b':') {
                    j += 1;
                    skip(&mut j, b"\\\"' ");
                    let end = (j..b.len()).find(|&k| b"\"'\\ \t&,;}])".contains(&b[k])).unwrap_or(b.len());
                    if end - j >= 4 {
                        out.extend_from_slice(&b[i..j]);
                        out.extend_from_slice(MASK);
                        i = end;
                        continue;
                    }
                }
                out.extend_from_slice(&b[i..name_end]);
                i = name_end;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}
/// [`redact_line`] on each line, and the body of every `-----BEGIN … PRIVATE KEY-----` block masked (also inside JSON text, where
/// its line breaks are `\n` escapes).
pub fn redact(text: &str) -> String {
    // Key blocks first, then each line on its own: the tool log masks one-line text, where a value never runs into the
    // next line (a value's end is a quote, space or punctuation, never a line break).
    let text = pem(text);
    let lines: Vec<String> = text.split('\n').map(redact_line).collect();
    lines.join("\n")
}

fn pem(text: &str) -> String {
    if !text.contains("PRIVATE KEY-----") {
        return text.to_owned();
    }
    let text = text.to_owned();
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find("-----BEGIN ") {
        let after = at + "-----BEGIN ".len();
        // The header's closing dashes, within a short label ("RSA PRIVATE KEY", "OPENSSH PRIVATE KEY", …).
        let close = rest[after..].find("-----").filter(|&c| c <= 40).map(|c| after + c + 5);
        match close.filter(|&c| rest[after..c].contains("PRIVATE KEY")) {
            Some(head_end) => {
                out.push_str(&rest[..head_end]);
                out.push_str("[redacted]");
                rest = match rest[head_end..].find("-----END ") {
                    Some(e) => &rest[head_end + e..],
                    None => "",
                };
            }
            None => {
                out.push_str(&rest[..after]);
                rest = &rest[after..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The prefix of a one-time relay binding token (`heimdall_emergency::binding::issue`: `hb-` and 48 hex digits).
const BINDING_PREFIX: &str = "hb-";
/// Binding tokens masked wherever they appear (integration review 21 Nov, F06: Heimdall's resume message carries one into
/// the relay's thread, and its `user_message` was kept whole, so the journal, the chat history and the next relay's
/// context held a live credential). A token is `hb-` and at least 16 hex digits after a word boundary.
pub fn binding_tokens(text: &str) -> String {
    if !text.contains(BINDING_PREFIX) {
        return text.to_owned();
    }
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if boundary && text[i..].starts_with(BINDING_PREFIX) {
            let start = i + BINDING_PREFIX.len();
            let end = (start..b.len()).find(|&j| !b[j].is_ascii_hexdigit()).unwrap_or(b.len());
            if end - start >= 16 {
                out.push_str("hb-[redacted]");
                i = end;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Masks a tool call's or tool result's text and data (other kinds keep their bytes, but for binding tokens, masked in
/// every record). The data is masked as its JSON text (as the tool log does), so `{"api_key": "…"}` loses its value;
/// string leaves are masked if that text would not parse.
pub fn redact_record(r: &mut Record) {
    if !matches!(r.kind, Kind::ToolCall | Kind::ToolResult) {
        r.text = binding_tokens(&r.text);
        if !r.data.is_null() && r.data.to_string().contains(BINDING_PREFIX) {
            binding_leaves(&mut r.data);
        }
        return;
    }
    r.text = binding_tokens(&r.text);
    if !r.data.is_null() && r.data.to_string().contains(BINDING_PREFIX) {
        binding_leaves(&mut r.data);
    }
    r.text = redact(&r.text);
    if r.data.is_null() {
        return;
    }
    let raw = r.data.to_string();
    let masked = redact(&raw);
    if masked == raw {
        return;
    }
    match serde_json::from_str::<Value>(&masked) {
        Ok(v) => r.data = v,
        Err(_) => leaves(&mut r.data),
    }
}

fn leaves(v: &mut Value) {
    match v {
        Value::String(s) => *s = redact(s),
        Value::Array(a) => a.iter_mut().for_each(leaves),
        Value::Object(o) => o.values_mut().for_each(leaves),
        _ => {}
    }
}

fn binding_leaves(v: &mut Value) {
    match v {
        Value::String(s) => *s = binding_tokens(s),
        Value::Array(a) => a.iter_mut().for_each(binding_leaves),
        Value::Object(o) => o.values_mut().for_each(binding_leaves),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_tokens_are_masked_in_every_kind_of_record() {
        // Integration review 21 Nov (F06).
        let token = "hb-0123456789abcdef0123456789abcdef0123456789abcdef";
        let words = format!("Your run stopped. First call Heimdall's bind_session tool once with token {token} (it works once).");
        let mut r = Record::now(Kind::UserMessage, "heimdall", words.clone()).data(serde_json::json!({"t3": {"text": words}}));
        redact_record(&mut r);
        let all = serde_json::to_string(&r).unwrap();
        assert!(!all.contains("0123456789abcdef0123"), "{all}");
        assert!(r.text.contains("with token hb-[redacted] (it works once)"), "{}", r.text);
        let mut call = Record::now(Kind::ToolCall, "agent", format!("bind_session {{\"token\":\"{token}\"}}"));
        redact_record(&mut call);
        assert!(!call.text.contains("0123456789abcdef0123"), "{}", call.text);
        // Words that only look like it stay.
        assert_eq!(binding_tokens("the hb-12 and ahb-0123456789abcdef0123 stay"), "the hb-12 and ahb-0123456789abcdef0123 stay");
    }
}
