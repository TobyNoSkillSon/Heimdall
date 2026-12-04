//! What a shared report's copy may take along (review 22 Nov, B4). The agent writes the page and picks its folder, and
//! the copy leaves the Mac, so where the page lies, where a file lies, what it is called and, for text, what it holds
//! decide.
//!
//! - A folder that is nobody's report bundles nothing: the home folder, the Vault, a folder directly in either, the
//!   disk's and the system's roots, anything under `Library` or an app's data folder, a hidden folder of the home
//!   (a repository's `.claude/worktrees` aside). Compared by device and inode, never by spelling
//!   (`/System/Volumes/Data/Users/x` is the home folder too).
//! - A folder that holds many things (`Assistant/Research`, `Projects/<name>`, a `lab`, a checkout) is not one report's
//!   folder: scripts, data and documents come from it only when they are the page's own by name (`<page>-data.json`,
//!   `<page>_files/`), scripts also from its `assets`, `js`, `lib` and `vendor` folders. Pictures, sound and video the
//!   page names still come along.
//! - Names that say secret are refused on every component below the page's folder, as is text that holds a credential.
//!   A page inside a folder named so bundles nothing.

use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// The folders the bounds are measured from.
#[derive(Debug, Clone, Default)]
pub struct Places {
    pub home: Option<PathBuf>,
    /// The folder a page may read whole (`FLOATING_ISLANDS_READ_ROOT`: the Vault).
    pub vault: Option<PathBuf>,
}

impl Places {
    pub fn of_this_mac() -> Places {
        let path = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        Places { home: path("HOME"), vault: path("FLOATING_ISLANDS_READ_ROOT") }
    }
}

/// How a carried file is bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    /// Pictures, sound, video.
    Media,
    /// Fonts and stylesheets.
    Look,
    /// Scripts, data and documents: what could hold someone's words.
    Readable,
}

impl Class {
    pub(super) fn of(mime: &str) -> Class {
        if mime.starts_with("font/") || mime == "text/css" {
            Class::Look
        } else if ["image/", "audio/", "video/"].iter().any(|k| mime.starts_with(k)) || mime == "text/vtt" {
            Class::Media
        } else {
            Class::Readable
        }
    }
}

/// The same file by device and inode.
pub(super) fn same(a: &Path, b: &Path) -> bool {
    matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
}

/// How many folders `dir` lies below `root`, by identity (0: it is `root`).
fn below(dir: &Path, root: Option<&Path>) -> Option<usize> {
    let root = root?;
    dir.ancestors().position(|a| same(a, root))
}

/// An app's data folder, by what only one holds.
pub(super) fn app_data(dir: &Path) -> bool {
    dir.join("emergency/connection.json").exists() || dir.join("switchover-secrets.json").exists() || (dir.join("remote.json").exists() && dir.join("settings.json").exists())
}

/// Whether a page in `dir` (canonical) bundles nothing. `vault`: the root of the page's wider scope, else the known one.
pub(super) fn bundles_nothing(dir: &Path, home: Option<&Path>, vault: Option<&Path>) -> bool {
    let Some(parent) = dir.parent() else { return true };
    if [home, vault].into_iter().any(|root| below(dir, root).is_some_and(|n| n <= 1)) {
        return true;
    }
    let is = |roots: &[&str], p: &Path| roots.iter().any(|r| same(p, Path::new(r)));
    if is(&["/", "/Users", "/Users/Shared", "/Volumes", "/Applications", "/tmp", "/private", "/private/var", "/var/tmp"], dir)
        || is(&["/Users", "/Volumes"], parent)
        || same(dir, &std::env::temp_dir())
    {
        return true;
    }
    let library = home.map(|h| h.join("Library"));
    let data_roots = [library.as_deref(), Some(Path::new("/Library")), Some(Path::new("/private/etc"))];
    for a in dir.ancestors() {
        if data_roots.iter().flatten().any(|r| same(a, r)) || a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Application Support")) || app_data(a) {
            return true;
        }
    }
    let names: Vec<String> = dir.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    // A folder that says secret, the page's own or one above it up to the home folder or the scope (re-review R2).
    let depth_below = [home, vault].into_iter().filter_map(|root| below(dir, root)).max().unwrap_or(names.len());
    if names[names.len() - depth_below..].iter().any(|n| secret_folder(n)) {
        return true;
    }
    // Hidden, below the home folder.
    let Some(depth) = below(dir, home) else { return false };
    let inside = &names[names.len() - depth..];
    inside.iter().enumerate().any(|(i, n)| n.starts_with('.') && !(n == ".claude" && inside.get(i + 1).is_some_and(|next| next == "worktrees")))
}

/// Whether `dir` holds many things rather than one report.
pub(super) fn holds_many(dir: &Path, vault: Option<&Path>) -> bool {
    let shared_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .is_some_and(|n| ["lab", "docs", "temp", "tmp", "scratch", "research", "reports", "downloads"].contains(&n.as_str()));
    // A checkout's root: `.git` is a folder with a HEAD, or a worktree's file.
    let git = dir.join(".git");
    shared_name || below(dir, vault).is_some_and(|n| n <= 2) || git.is_file() || git.join("HEAD").is_file()
}

/// Whether `inside` (a path below the page's folder, which holds many things) is the page's own by name.
pub(super) fn pages_own(inside: &Path, stem: &str, mime: &str) -> bool {
    let mut parts = inside.components().filter_map(|c| match c {
        Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
        _ => None,
    });
    let Some(first) = parts.next() else { return false };
    if mime == "text/javascript" && parts.next().is_some() && ["assets", "js", "lib", "vendor"].contains(&first.as_str()) {
        return true;
    }
    !stem.is_empty() && first.strip_prefix(&stem.to_lowercase()).is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_', '.', ' ']))
}

/// A folder beside a report that the report reads from (`../data/`).
pub(super) fn sidecar_folder(inside: &Path) -> bool {
    let mut parts = inside.components();
    let first = parts.next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    parts.next().is_some() && first.is_some_and(|f| ["data", "assets", "shared", "common", "js", "lib", "vendor", "static"].contains(&f.as_str()))
}

/// A name's words, split at what is not a letter or digit and where camel case turns.
fn words(name: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() || (lower && c.is_uppercase()) {
            out.push(String::new());
        }
        if c.is_alphanumeric() {
            out.last_mut().expect("never empty").extend(c.to_lowercase());
        }
        lower = c.is_lowercase();
    }
    out
}

/// Whether a name on the way to a file says secret. The clear words refuse every kind of file; the words a report may
/// also use for a picture ("key-visual.png", "tokens-per-second.png", "tokens.css") refuse scripts, data and documents,
/// and any file in a folder called so.
pub(super) fn secret_named(inside: &Path, class: Class) -> bool {
    let names: Vec<String> = inside.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    names.iter().enumerate().any(|(i, name)| {
        let lower = name.to_lowercase();
        if says_secret(&lower) || lower == "connection.json" || lower == "remote.json" {
            return true;
        }
        if i + 1 < names.len() {
            return secret_folder(name);
        }
        class == Class::Readable && words(name).iter().any(|w| ALSO.contains(&w.as_str()))
    })
}

const CLEAR: [&str; 14] = [
    "secret", "credential", "keychain", "password", "passwd", "passphrase", "apikey", "api-key", "api_key", "privatekey", "private_key", "private-key", "id_rsa", "id_ed25519",
];
const ALSO: [&str; 9] = ["key", "keys", "token", "tokens", "auth", "oauth", "bearer", "cookie", "cookies"];

/// Whether a name in lower case holds a clear word.
fn says_secret(lower: &str) -> bool {
    CLEAR.iter().any(|w| lower.contains(w))
}

/// Whether a folder of this name says secret.
fn secret_folder(name: &str) -> bool {
    let lower = name.to_lowercase();
    says_secret(&lower) || ALSO.contains(&lower.as_str())
}

/// Text that holds a credential, whatever the file is called: a private key, a key that shows itself by its prefix,
/// or a long value with a digit in it under a field named for one. The field's name may end in the word
/// (`ANTHROPIC_API_KEY`, `botToken`), and the value may stand without quotes (`token: …`; re-review R2).
pub(super) fn holds_credential(text: &str) -> bool {
    const FIELDS: [&str; 22] = [
        "token", "auth_token", "authtoken", "access_token", "accesstoken", "refresh_token", "refreshtoken", "bearer", "bearertoken", "bearer_token", "api_key", "apikey", "api-key",
        "client_secret", "secret", "secret_key", "secretkey", "private_key", "access_key", "accesskey", "password", "authorization",
    ];
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        return true;
    }
    if known_key(text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    FIELDS.iter().any(|field| lower.match_indices(field).any(|(at, _)| begins_word(text, at) && long_value(&text[at + field.len()..])))
}

/// Whether a field's word may begin at `at`: the name's start, or after `_`, `-` or a turn of camel case.
fn begins_word(text: &str, at: usize) -> bool {
    let mut here = text[at..].chars();
    let (first, second) = (here.next(), here.next());
    match text[..at].chars().next_back() {
        Some(before) if before.is_ascii_alphanumeric() => {
            first.is_some_and(|c| c.is_ascii_uppercase()) && (!before.is_ascii_uppercase() || second.is_some_and(|c| c.is_ascii_lowercase()))
        }
        _ => true,
    }
}

/// Whether what follows a field's name sets it to a long value with a digit. A value without quotes ends its line or
/// stands before a separator, so code (`token = next.token()`) is none.
fn long_value(after: &str) -> bool {
    let rest = after.trim_start_matches(['"', '\'']);
    let Some(value) = rest.trim_start().strip_prefix([':', '=']) else { return false };
    let long = |v: &str| v.len() >= 16 && v.chars().any(|c| c.is_ascii_digit());
    if let Some(quote) = value.trim_start().chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let value = &value.trim_start()[1..];
        let Some(value) = value.find(quote).map(|end| &value[..end]) else { return false };
        let value = value.strip_prefix("Bearer ").unwrap_or(value);
        return long(value) && value.chars().all(|c| c.is_ascii_graphic());
    }
    let value = value.trim_start_matches([' ', '\t']);
    let value = value.strip_prefix("Bearer ").unwrap_or(value);
    let end = value.find(|c: char| !(c.is_ascii_alphanumeric() || "_-+/=.~".contains(c))).unwrap_or(value.len());
    let (value, next) = (&value[..end], value[end..].chars().next());
    // Dots are code's, but for a JWT.
    long(value)
        && !value.starts_with('=')
        && (!value.contains('.') || value.starts_with("eyJ"))
        && next.is_none_or(|c| c.is_whitespace() || ",;&\"'<}]".contains(c))
}

/// A key known by its prefix, whatever field holds it.
fn known_key(text: &str) -> bool {
    const PREFIXES: [&str; 9] = ["sk-", "ghp_", "gho_", "github_pat_", "hf_", "xoxb-", "xoxp-", "xoxa-", "xapp-"];
    PREFIXES.iter().any(|prefix| {
        text.match_indices(prefix).any(|(at, _)| {
            let before = &text[..at];
            // `/sk-…` and `-sk-…` are addresses' slugs (OLX's "falownik-sk-…-ID…" links); a token can follow a `/`
            // (`https://ghp_…@github.com`).
            if before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') || (*prefix == "sk-" && before.ends_with(['/', '-'])) {
                return false;
            }
            let rest = &text[at + prefix.len()..];
            let body = &rest[..rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len())];
            // `sk-loading-animation-2` is a class name: a key has capitals or one long unbroken piece.
            body.len() >= 20
                && body.chars().any(|c| c.is_ascii_digit())
                && (body.chars().any(|c| c.is_ascii_uppercase()) || body.split(['-', '_']).any(|piece| piece.len() >= 16))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_say_secret() {
        for name in ["secrets/a.png", "credentials.json", "my-secret.txt", "token.json", "authToken.json", "connection.json", "remote.json", "keys/a.png", "api_key.csv", "Keychain.pdf", "auth/data.csv"] {
            assert!(secret_named(Path::new(name), Class::of(super::super::share::mime_of(Path::new(name)))), "{name}");
        }
        for name in ["img/key-visual.png", "tokens-per-second.png", "css/tokens.css", "keyboard.json", "data/results.json", "monkey.js", "author.txt"] {
            assert!(!secret_named(Path::new(name), Class::of(super::super::share::mime_of(Path::new(name)))), "{name}");
        }
    }

    #[test]
    fn text_that_holds_a_credential() {
        for text in [
            r#"{"token": "0123456789abcdef0123"}"#,
            "const apiKey = 'sk-test-0123456789abcdef';",
            r#"{"Authorization":"Bearer 0123456789abcdef0123"}"#,
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc",
            // Re-review R2: the five that passed as clean.
            r#"{"ANTHROPIC_API_KEY": "0123456789abcdef0123"}"#,
            r#"{"github_token": "0123456789abcdef0123"}"#,
            r#"{"botToken": "0123456789abcdef0123"}"#,
            r#"{"key": "sk-ant-api03-Ab1Cd2Ef3Gh4Ij5Kl6Mn7"}"#,
            "name: bot\ntoken: 0123456789abcdef0123\n",
            "ANTHROPIC_API_KEY=0123456789abcdef0123",
            r#"{"APIToken": "0123456789abcdef0123"}"#,
            "x-api-key: 0123456789abcdef0123",
            r#"["ghp_0123456789abcdefghijklmnopqrstuvwxyz"]"#,
            "git clone https://ghp_0123456789abcdefghijklmnopqrstuvwxyz@github.com/a/b",
        ] {
            assert!(holds_credential(text), "{text}");
        }
        for text in [
            "token = crypto.randomUUID().slice(2,18);",
            "nextToken = readTokenNumber2(input);",
            "maxTokens: 12800000000000000000",
            "subtoken: 0123456789abcdef0123",
            ".sk-loading-spinner-animation-v2 { opacity: 1 }",
            "https://www.example.com/d/oferta/sk-r3-fan1-f4a-allen-bradley-rockwell-automation-CID99-ID12abcD",
            "https://www.example.com/d/oferta/falownik-sk-500e-370-340-a-hau-CID628-ID18QWER",
            "from huggingface_hub import hf_hub_download_to_folder_v2",
            "if (token == 0123456789012345678) go();",
        ] {
            assert!(!holds_credential(text), "{text}");
        }
        for text in [r#"{"token":"internationalization"}"#, r#"{"tokens": 128000, "secret_santa": "yes"}"#, "token = next();", r#"{"token":"Ä"}"#] {
            assert!(!holds_credential(text), "{text}");
        }
    }
}
