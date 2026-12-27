//! Review 22 Nov, B4: a copied report carries no secret and no private file out, and an ordinary report with its
//! sidecar data, pictures and sound still copies as one whole file (bug note 2026-11-21T17-14-13). S11: a document's
//! lookups are bounded. Every folder here is made up; `home` and `vault` are passed in.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use islands::model::share::{base64, left_local, shareable_at, vkey, Places, Shared, MAX_LOOKUPS};

struct Lab {
    root: PathBuf,
    home: PathBuf,
    vault: PathBuf,
}
impl Lab {
    fn new() -> Lab {
        static N: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!("share-bounds-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/Workspace")).unwrap();
        let root = root.canonicalize().unwrap();
        Lab { home: root.join("home"), vault: root.join("home/Workspace"), root }
    }
    fn file(&self, rel: &str, data: &[u8]) -> PathBuf {
        let p = self.home.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        p
    }
    fn places(&self) -> Places {
        Places { home: Some(self.home.clone()), vault: Some(self.vault.clone()) }
    }
    /// The page shared as the app shares it: a Vault page with the Vault as its scope.
    fn share(&self, page: &Path) -> Shared {
        let scope = page.starts_with(&self.vault).then_some(self.vault.as_path());
        shareable_at(page, &self.root.join("shares"), scope, &self.places()).unwrap().0
    }
    fn copy(&self, page: &Path) -> (String, usize) {
        let Shared::Bundled { path, inlined, .. } = self.share(page) else { panic!("not bundled: {}", page.display()) };
        (std::fs::read_to_string(path).unwrap(), inlined)
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const PRIVATE: &[u8] = br#"{"who":"PRIVATE-FILE-BYTES"}"#;

fn carries(out: &str, data: &[u8]) -> bool {
    out.contains(&base64(data))
}

#[test]
fn a_folder_that_is_nobodys_report_bundles_nothing() {
    let l = Lab::new();
    for dir in [
        "", // the home folder
        "Downloads",
        "Vault",
        "Workspace/Assistant",
        "Workspace/Projects",
        "Library/Application Support/Heimdall T3",
        "Library/Application Support/Heimdall T3/pages/r",
        "Library/Caches/some/report",
        ".codex/report",
        "Workspace/Projects/X/.hidden/report",
        "Workspace/Projects/X/lab/run/data-dir/page",
    ] {
        let at = |name: &str| if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") };
        l.file("Workspace/Projects/X/lab/run/data-dir/emergency/connection.json", PRIVATE); // a lab data folder
        l.file(&at("sub/data.json"), PRIVATE);
        l.file(&at("shot.png"), b"PRIVATE-SHOT");
        let page = l.file(&at("page.html"), b"<img src=\"shot.png\"><script>fetch('sub/data.json')</script><a download href=\"sub/data.json\">d</a>");
        assert_eq!(l.share(&page), Shared::AsIs(page.clone()), "{dir:?}");
    }
}

/// The home folder by another spelling, as `/System/Volumes/Data/Users/<user>` is: compared by device and inode.
#[test]
fn the_home_folder_under_another_name_bundles_nothing() {
    let l = Lab::new();
    l.file("sub/data.json", PRIVATE);
    let page = l.file("page.html", b"<script>fetch('sub/data.json')</script>");
    let other = l.root.join("also-home");
    std::os::unix::fs::symlink(&l.home, &other).unwrap();
    let places = Places { home: Some(other), vault: None };
    let (s, _) = shareable_at(&page, &l.root.join("shares"), None, &places).unwrap();
    assert_eq!(s, Shared::AsIs(page));
}

/// The review's own example where it can be read for real: a firmlink is no symlink, and resolves to itself.
#[cfg(target_os = "macos")]
#[test]
fn a_firmlinked_spelling_of_a_home_folder_bundles_nothing() {
    let d = std::env::temp_dir().canonicalize().unwrap().join(format!("share-firmlink-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let data = Path::new("/System/Volumes/Data").join(d.strip_prefix("/").unwrap());
    if data.exists() {
        std::fs::write(d.join("page.html"), "<p>hi</p>").unwrap();
        let page = data.join("page.html");
        let places = Places { home: Some(d.clone()), vault: None };
        let got = shareable_at(&page, &d.join("shares"), None, &places).unwrap().0;
        assert_eq!(got, Shared::AsIs(page));
    }
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn secret_names_and_credentials_never_go_even_inside_a_report() {
    let l = Lab::new();
    let dir = "Workspace/Projects/X/lab/report";
    let hidden = [
        "secrets/a.json", "secrets/shot.png", "credentials.json", "token.json", "connection.json", "remote.json", "api_key.csv", "keys/b.png", "auth.js", "Keychain.txt",
        "profile/emergency/connection.json",
    ];
    for (i, name) in hidden.iter().enumerate() {
        l.file(&format!("{dir}/{name}"), format!("SECRET-{i}-BYTES").as_bytes());
    }
    let bearer = br#"{"port":1,"bearer":"0123456789abcdef0123456789"}"#;
    l.file(&format!("{dir}/plain.json"), bearer);
    // An app's data folder below the report.
    l.file(&format!("{dir}/profile/journal.json"), PRIVATE);
    let mut html = String::from("<a download href=\"plain.json\">x</a><script>fetch('plain.json');fetch('profile/journal.json');const d='secrets/'+n;");
    for name in hidden {
        html += &format!("fetch('{name}');");
    }
    html += "</script>";
    for name in hidden {
        html += &format!("<img src=\"{name}\"><a download href=\"{name}\">d</a><script src=\"{name}\"></script>");
    }
    let page = l.file(&format!("{dir}/report.html"), html.as_bytes());
    let (out, inlined) = l.copy(&page);
    assert_eq!(inlined, 0);
    assert!(!carries(&out, bearer) && !carries(&out, PRIVATE));
    for (i, name) in hidden.iter().enumerate() {
        assert!(!carries(&out, format!("SECRET-{i}-BYTES").as_bytes()), "{name}");
    }
}

/// Re-review R2: key-like field names in a report's `config.json`, and a page that lies inside a secret-named folder.
#[test]
fn a_report_carries_no_key_by_another_name_and_none_from_a_secret_folder() {
    let keys: [&[u8]; 5] = [
        br#"{"ANTHROPIC_API_KEY":"0123456789abcdef0123"}"#,
        br#"{"github_token":"0123456789abcdef0123"}"#,
        br#"{"botToken":"0123456789abcdef0123"}"#,
        br#"{"key":"sk-ant-api03-Ab1Cd2Ef3Gh4Ij5Kl6Mn7"}"#,
        b"token: 0123456789abcdef0123\n",
    ];
    for key in keys {
        let l = Lab::new();
        let dir = "Workspace/Projects/X/lab/report";
        l.file(&format!("{dir}/config.json"), key);
        let page = l.file(&format!("{dir}/report.html"), b"<script>fetch('config.json')</script>");
        assert!(!carries(&l.copy(&page).0, key), "{}", String::from_utf8_lossy(key));
    }
    for dir in ["Workspace/Projects/X/secrets/report", "Workspace/Projects/X/lab/credentials", "code/tool/keys/report"] {
        let l = Lab::new();
        l.file(&format!("{dir}/data.json"), PRIVATE);
        let page = l.file(&format!("{dir}/report.html"), b"<script>fetch('data.json')</script>");
        if let Shared::Bundled { path, .. } = l.share(&page) {
            assert!(!carries(&std::fs::read_to_string(path).unwrap(), PRIVATE), "{dir}");
        }
    }
}

/// A folder that holds many things gives a page only its own data, scripts and documents, however it asks.
#[test]
fn a_shared_folder_gives_a_page_only_its_own_data() {
    for dir in ["Workspace/Assistant/Research", "Workspace/Assistant/Temp", "Workspace/Projects/X", "Workspace/Projects/X/lab", "code/tool"] {
        let l = Lab::new();
        l.file("code/tool/.git/HEAD", b"ref: refs/heads/main\n");
        for name in ["salary.json", "notes.txt", "other/bank.csv", "taxes.pdf", "other/config.js", "clips/other.json"] {
            l.file(&format!("{dir}/{name}"), PRIVATE);
        }
        l.file(&format!("{dir}/audit-evidence.json"), br#"{"own":1}"#);
        l.file(&format!("{dir}/audit_files/rows.csv"), b"a,b\n");
        l.file(&format!("{dir}/assets/chart.js"), b"draw();");
        l.file(&format!("{dir}/audit-shot.png"), b"SHOT");
        l.file(&format!("{dir}/clips/a.m4a"), b"CLIP");
        let page = l.file(
            &format!("{dir}/audit.html"),
            b"<img src=\"audit-shot.png\"><a download href=\"salary.json\">s</a><embed src=\"taxes.pdf\"><script src=\"other/config.js\"></script>\
              <script src=\"assets/chart.js\"></script><script>fetch('audit-evidence.json');fetch('audit_files/rows.csv');\
              fetch('notes.txt');fetch('other/bank.csv');const c='clips/'+id;</script>",
        );
        let (out, inlined) = l.copy(&page);
        assert!(!carries(&out, PRIVATE), "{dir}");
        assert_eq!(inlined, 5, "{dir}: its picture, clip, script and two sidecars");
    }
}

/// Never a symlink out of the page's folder for scripts, data and downloads, also into the Vault the page may read.
#[test]
fn a_symlink_out_of_the_report_carries_nothing_readable() {
    let l = Lab::new();
    let dir = "Workspace/Projects/X/lab/report";
    let beside = l.file("Workspace/Projects/X/lab/data/private.json", PRIVATE);
    let code = l.file("Workspace/Projects/X/lab/data/private.js", b"PRIVATE-CODE");
    l.file(&format!("{dir}/x"), b"");
    std::os::unix::fs::symlink(&beside, l.home.join(dir).join("rows.json")).unwrap();
    std::os::unix::fs::symlink(&code, l.home.join(dir).join("app.js")).unwrap();
    std::os::unix::fs::symlink(beside.parent().unwrap(), l.home.join(dir).join("linked")).unwrap();
    let page = l.file(
        &format!("{dir}/r.html"),
        b"<script src=\"app.js\"></script><a download href=\"rows.json\">d</a><script>fetch('rows.json');fetch('linked/private.json');const p='linked/'+n;</script>",
    );
    let (out, inlined) = l.copy(&page);
    assert_eq!(inlined, 0, "{out}");
    // Named as the sidecar folder it is, the same data goes.
    let page = l.file(&format!("{dir}/r2.html"), b"<script>fetch('../data/private.json')</script>");
    assert_eq!(l.copy(&page).1, 1);
}

#[test]
fn a_link_that_only_wears_a_pages_name_is_refused() {
    let l = Lab::new();
    let secret = l.file("Library/Application Support/Heimdall T3/emergency/connection.json", PRIVATE);
    let dir = l.home.join("Workspace/Assistant/Research/r");
    std::fs::create_dir_all(&dir).unwrap();
    let page = dir.join("report.html");
    std::os::unix::fs::symlink(secret, &page).unwrap();
    let e = shareable_at(&page, &l.root.join("shares"), Some(&l.vault), &l.places()).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
}

/// The shapes of his real reports (22 Nov survey of the Vault's pages with sidecars): a listening page with its clips,
/// a gallery with a script, a contact sheet, a report with fetched data, a page in a frame, a flat report with
/// sidecars of its own name, a page in a worktree, one outside the Vault.
#[test]
fn an_ordinary_report_still_copies_as_one_whole_file() {
    let shapes: [(&str, &[&str], &str); 10] = [
        ("Workspace/Assistant/Research/listen-2026-11-20/listen.html", &["clips/a.m4a", "clips/b.wav", "clips/c.flac"],
         "<audio src=\"clips/a.m4a\"></audio><audio src=\"clips/b.wav\"></audio><audio src=\"clips/c.flac\"></audio>"),
        ("Workspace/Assistant/Research/map/index.html", &["map.js", "style.css"], "<link rel=stylesheet href=\"style.css\"><script src=\"map.js\"></script>"),
        ("Workspace/Assistant/Reports/review/index.html", &["results.json", "img/a.png"], "<img src=\"img/a.png\"><script>fetch('results.json')</script>"),
        ("Workspace/Assistant/Research/run/report.html", &["data/rows.csv", "key-visual.png", "css/tokens.css", "paper.pdf"],
         "<link rel=stylesheet href=\"css/tokens.css\"><img src=\"key-visual.png\"><embed src=\"paper.pdf\"><a download href=\"data/rows.csv\">rows</a>"),
        ("Workspace/Assistant/Research/clarity/compare.html", &["old.html", "old.png"], "<iframe src=\"old.html\"></iframe><img src=\"old.png\">"),
        ("Workspace/Assistant/Reports/2026-10-27-audit.html", &["2026-10-27-audit-evidence.json"], "<a download href=\"2026-10-27-audit-evidence.json\">evidence</a>"),
        ("Workspace/Assistant/Research/2026-10-24-questions.html", &["2026-10-24-questions-island.png"], "<img src=\"2026-10-24-questions-island.png\">"),
        ("Workspace/Projects/Heimdall/lab/voices/compare.html", &["wav/a.wav", "js/app.js"], "<script src=\"js/app.js\"></script><audio src=\"wav/a.wav\"></audio>"),
        ("Workspace/Projects/Heimdall/.claude/worktrees/w/lab/sheet/index.html", &["shots/1.png"], "<img src=\"shots/1.png\">"),
        ("Downloads/trip-report/report.html", &["photos/1.jpg", "data.json"], "<img src=\"photos/1.jpg\"><script>fetch('data.json')</script>"),
    ];
    for (page, files, body) in shapes {
        let l = Lab::new();
        let dir = Path::new(page).parent().unwrap().to_str().unwrap();
        for (i, f) in files.iter().enumerate() {
            l.file(&format!("{dir}/{f}"), format!("content {i} of {f}").as_bytes());
        }
        let p = l.file(page, format!("<!doctype html><title>Report</title>{body}").as_bytes());
        let (out, inlined) = l.copy(&p);
        assert_eq!(inlined, files.len(), "{page}");
        assert_eq!(left_local(&out), Vec::<String>::new(), "{page}");
    }
}

/// S11: numbers, versions and domains in a CSV are never looked up, and the names that are, are capped per document.
#[test]
fn a_big_csv_cannot_hang_the_copy() {
    let l = Lab::new();
    let dir = "Workspace/Projects/X/lab/big";
    let mut csv = String::new();
    for i in 0..100_000 {
        csv += &format!("3.{i},v0.1.{i},host{i}.example.com\n");
    }
    csv += "row,img/seen.png\n";
    for i in 0..MAX_LOOKUPS {
        csv += &format!("gone-{i}.png\n");
    }
    csv += "img/beyond-the-cap.png\n";
    l.file(&format!("{dir}/rows.csv"), csv.as_bytes());
    l.file(&format!("{dir}/img/seen.png"), b"SEEN");
    l.file(&format!("{dir}/img/beyond-the-cap.png"), b"BEYOND");
    let page = l.file(&format!("{dir}/report.html"), b"<script>fetch('rows.csv')</script>");
    let (out, inlined) = l.copy(&page);
    assert!(out.contains(&format!("\"{}\":", vkey("img/seen.png").unwrap())), "numbers spend none of the lookups");
    assert!(!out.contains(&format!("\"{}\":", vkey("img/beyond-the-cap.png").unwrap())));
    assert_eq!(inlined, 2);
}
