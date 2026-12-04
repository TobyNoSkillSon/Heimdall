//! Bug note 2026-11-21T17-14-13: the copy button on a report island copies ONE self-contained file
//! that opens on someone else's machine with nothing failing to load. A fixture report with every kind of sidecar a
//! real report uses (a stylesheet with a font, an image and an `@import`; a classic script and a module with an
//! import; JSON fetched by `fetch`, CSV read by `XMLHttpRequest`, text fetched, file names inside the JSON and CSV;
//! images set from script, built from a folder name, written as `innerHTML`, lazy `data-src`; `srcset`, a poster, a
//! `../` sibling folder, an absolute `file://` path, a percent-encoded name with a query
//! and fragment; audio made by `new Audio`) is copied, and the copy is checked to make no local load it does not carry.
//!
//! `FI_SHARE_KEEP=<empty dir>` also leaves the copy there (and the bare page beside it in `bare/`) for a real
//! browser to open from an empty folder (`lab` check in the night-pass report).

use std::path::{Path, PathBuf};

use islands::model::share::{base64, left_local, shareable_in, vkey, Shared, MAX_ASSET};

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("share-sc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d.canonicalize().unwrap())
    }
    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let u = self.0.join(name);
        std::fs::create_dir_all(u.parent().unwrap()).unwrap();
        std::fs::write(&u, data).unwrap();
        u
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// MARK: Real files a browser can show

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// A solid-colour PNG (stored deflate: no compressor needed).
fn png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut raw = vec![];
    for _ in 0..h {
        raw.push(0);
        for _ in 0..w {
            raw.extend_from_slice(&rgb);
        }
    }
    let mut z = vec![0x78, 0x01];
    let n = raw.chunks(65535).count();
    for (i, c) in raw.chunks(65535).enumerate() {
        z.push((i + 1 == n) as u8);
        let l = c.len() as u16;
        z.extend(l.to_le_bytes());
        z.extend((!l).to_le_bytes());
        z.extend(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend(((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |t: &[u8], d: &[u8]| {
        out.extend((d.len() as u32).to_be_bytes());
        let mut td = t.to_vec();
        td.extend(d);
        out.extend(&td);
        out.extend(crc32(&td).to_be_bytes());
    };
    let mut ihdr = vec![];
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn svg(fill: &str, label: &str) -> Vec<u8> {
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\"><rect width=\"64\" height=\"64\" rx=\"10\" fill=\"{fill}\"/><text x=\"32\" y=\"40\" font-size=\"18\" text-anchor=\"middle\" fill=\"#fff\" font-family=\"sans-serif\">{label}</text></svg>").into_bytes()
}

/// Half a second of a 440 Hz tone, 8 kHz mono 16-bit WAV.
fn wav() -> Vec<u8> {
    let n = 4000u32;
    let mut d = vec![];
    d.extend(b"RIFF");
    d.extend((36 + n * 2).to_le_bytes());
    d.extend(b"WAVEfmt ");
    d.extend(16u32.to_le_bytes());
    d.extend(1u16.to_le_bytes());
    d.extend(1u16.to_le_bytes());
    d.extend(8000u32.to_le_bytes());
    d.extend(16000u32.to_le_bytes());
    d.extend(2u16.to_le_bytes());
    d.extend(16u16.to_le_bytes());
    d.extend(b"data");
    d.extend((n * 2).to_le_bytes());
    for i in 0..n {
        let v = ((i as f32 * 440.0 * std::f32::consts::TAU / 8000.0).sin() * 8000.0) as i16;
        d.extend(v.to_le_bytes());
    }
    d
}

const SECRET_KEY: &[u8] = b"PNG?no: SECRET-KEY-BYTES";
const GIT_OBJ: &[u8] = b"PNG?no: GIT-OBJECT-BYTES";
const ENV: &[u8] = b"TOKEN=very-secret";

const APP_JS: &str = r#"function say(k,v){var li=document.createElement('li');li.textContent=k+': '+v;li.className=String(v).indexOf('ok')===0?'ok':'bad';document.getElementById('st').appendChild(li)}
window.addEventListener('DOMContentLoaded',function(){
  var grid=document.querySelector('.grid');
  fetch('data/results.json').then(function(r){return r.json()}).then(function(d){say('fetch json','ok '+d.items.length+' items');
    d.items.forEach(function(i){var im=new Image();im.onload=function(){say('image named in json','ok')};im.onerror=function(){say('image named in json','FAIL '+i.thumb)};im.src=i.thumb;grid.appendChild(im)})})
    .catch(function(e){say('fetch json','FAIL '+e)});
  var x=new XMLHttpRequest();x.open('GET','data/table.csv');
  x.onload=function(){var rows=x.responseText.trim().split('\n');say('xhr csv','ok '+rows.length+' rows');var im=document.createElement('img');
    im.onload=function(){say('image named in csv','ok')};im.onerror=function(){say('image named in csv','FAIL')};im.src=rows[1].split(',')[1];grid.appendChild(im)};
  x.onerror=function(){say('xhr csv','FAIL')};x.send();
  fetch('data/notes.txt').then(function(r){return r.text()}).then(function(t){say('fetch text',t.indexOf('Notes')===0?'ok':'FAIL '+t.slice(0,20))}).catch(function(e){say('fetch text','FAIL '+e)});
  fetch('.env').catch(function(){});
  var n=7,t=document.createElement('img');t.onload=function(){say('name built from a folder','ok')};t.onerror=function(){say('name built from a folder','FAIL')};t.src='thumbs/'+n+'.svg';grid.appendChild(t);
  var h=document.createElement('span');h.innerHTML='<img src="img/t3.svg" alt="">';grid.appendChild(h);
  var hi=h.firstChild;hi.onload=function(){say('innerHTML image','ok')};hi.onerror=function(){say('innerHTML image','FAIL')};if(hi.complete&&hi.naturalWidth)say('innerHTML image','ok');
  var a=new Audio('media/beep.wav');a.preload='auto';a.addEventListener('loadedmetadata',function(){say('audio','ok '+a.duration.toFixed(2)+' s')});a.addEventListener('error',function(){say('audio','FAIL')});a.load();
  document.fonts.load('32px Display').then(function(f){say('font',f.length?'ok':'FAIL none')});
  ['hero','sib','abs','enc','dot','lazy'].forEach(function(id){var im=document.getElementById(id);var done=function(){say('img '+id,im.naturalWidth>0?'ok '+im.naturalWidth+' px':'FAIL')};
    if(im.complete&&im.naturalWidth)done();else{im.onload=done;im.onerror=done}});
});
"#;

/// The fixture: `lab/report/report.html` with its sidecars, a `../shared/` sibling, and files it must never carry.
fn fixture(d: &Dir) -> PathBuf {
    let font = std::fs::read("/System/Library/Fonts/Supplemental/Chalkduster.ttf").unwrap_or_else(|_| b"\0\x01\0\0not-a-font".to_vec());
    d.file("lab/shared/brand.svg", &svg("#bf5af2", "../"));
    d.file("lab/shared/abs.png", &png(64, 64, [255, 159, 10]));
    d.file("lab/.secret/key.png", SECRET_KEY);
    d.file("lab/report/.git/x.png", GIT_OBJ);
    d.file("lab/report/.env", ENV);
    d.file("lab/report/css/more.css", b".side{width:64px;height:64px;display:inline-block;border-radius:10px}");
    d.file(
        "lab/report/css/site.css",
        b"@import \"more.css\";\n@font-face{font-family:Display;src:url(\"../fonts/display.ttf\") format(\"truetype\")}\n\
          body{background:#111 url(../img/bg.png) repeat-x;color:#eee;font:14px -apple-system,Helvetica,sans-serif;margin:16px}\n\
          h1{font-family:Display,serif;font-size:30px;margin:0 0 8px}.grid img,.grid video{width:64px;height:64px;margin:4px;vertical-align:top}\n\
          #st{columns:2;font:13px ui-monospace,Menlo,monospace}.ok{color:#30d158}.bad{color:#ff453a}",
    );
    d.file("lab/report/fonts/display.ttf", &font);
    d.file("lab/report/img/bg.png", &png(8, 120, [30, 30, 60]));
    d.file("lab/report/img/hero.png", &png(64, 64, [10, 132, 255]));
    d.file("lab/report/img/hero@2x.png", &png(128, 128, [10, 132, 255]));
    d.file("lab/report/img/a b.png", &png(64, 64, [48, 209, 88]));
    d.file("lab/report/img/poster.png", &png(64, 64, [255, 214, 10]));
    d.file("lab/report/img/tile.svg", &svg("#64d2ff", "css"));
    for (n, c) in [("t1", "#ff375f"), ("t2", "#5e5ce6"), ("t3", "#ac8e68"), ("t4", "#ff9f0a")] {
        d.file(&format!("lab/report/img/{n}.svg"), &svg(c, n));
    }
    d.file("lab/report/thumbs/7.svg", &svg("#30b0c7", "7"));
    d.file("lab/report/thumbs/8.svg", &svg("#30b0c7", "8"));
    d.file("lab/report/assets/logo.svg", &svg("#8e8e93", ".a"));
    d.file("lab/report/data/results.json", br#"{"items":[{"thumb":"img/t1.svg","score":0.9}]}"#);
    d.file("lab/report/data/table.csv", b"name,shot\nA,img/t4.svg\n");
    d.file("lab/report/data/notes.txt", b"Notes: fetched as text.");
    d.file("lab/report/media/beep.wav", &wav());
    d.file("lab/report/js/app.js", APP_JS.as_bytes());
    d.file("lab/report/js/util.mjs", b"export function mark(){ say('module import', 'ok'); }\n");
    d.file("lab/report/js/mod.mjs", b"import { mark } from './util.mjs';\nmark();\n");
    d.file("lab/report/docs/other.html", b"<p>another page</p>");
    // Too big to carry: never read, so a sparse file is enough.
    let big = d.file("lab/report/media/big.mp4", b"");
    std::fs::OpenOptions::new().write(true).open(&big).unwrap().set_len(MAX_ASSET + 1).unwrap();
    let abs = d.0.join("lab/shared/abs.png");
    let page = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Fixture report</title>
<link rel="stylesheet" href="css/site.css?v=2">
<link rel="preload" href="data/results.json" as="fetch">
<link rel="icon" href="img/t1.svg">
<style>.side{{background:url('../shared/brand.svg') no-repeat}}</style>
<script src="js/app.js"></script>
<script type="module" src="js/mod.mjs"></script>
</head><body>
<h1>Fixture report</h1>
<div class="grid">
<img id="hero" src="img/hero.png" srcset="img/hero.png 1x, img/hero@2x.png 2x" alt="">
<img id="sib" src="../shared/brand.svg" alt="">
<img id="abs" src="file://{abs}" alt="">
<img id="enc" src="img/a%20b.png?v=3#x" alt="">
<img id="dot" src="assets/logo.svg" alt="">
<img id="lazy" data-src="img/t2.svg" alt="">
<span class="side" style="background-image:url(&quot;img/tile.svg&quot;)"></span>
<video poster="img/poster.png"><source src="media/big.mp4"></video>
<img id="secret" src="../.secret/key.png" alt=""><img id="git" src=".git/x.png" alt="">
</div>
<ul id="st"></ul>
<p><a download href="data/table.csv">table.csv</a> · <a href="docs/other.html">another page</a></p>
<script>var lazy=document.getElementById('lazy');lazy.src=lazy.dataset.src;</script>
</body></html>
"#,
        abs = abs.display()
    );
    d.file("lab/report/report.html", page.as_bytes())
}

fn data_uri(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64(bytes))
}

#[test]
fn a_report_with_every_kind_of_sidecar_copies_as_one_whole_file() {
    let d = Dir::new("fixture");
    let page = fixture(&d);
    let shares = d.0.join("shares");
    // The scope the viewer gives a Vault page: the folder above the fixture stands for the Vault, so the fixture's
    // `lab/` is the page's project (`Projects/<name>` in the app).
    let s = shareable_in(&page, &shares, d.0.parent()).unwrap();
    let Shared::Bundled { path, inlined, left_out } = s else { panic!("bundled: {s:?}") };
    let out = std::fs::read_to_string(&path).unwrap();

    // One file, named after the report, alone in its own folder.
    assert_eq!(path.file_name().unwrap(), "Fixture report.html");
    assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

    // Nothing local it does not carry, but what may never go and what is too big.
    let left = left_local(&out);
    assert_eq!(left, vec!["../.secret/key.png".to_owned(), ".git/x.png".to_owned(), "media/big.mp4".to_owned()], "left: {left:?}");
    assert_eq!(left_out, vec![d.0.join("lab/report/media/big.mp4")]);

    // Never carried: a hidden folder outside the page's folder, a secret folder inside it, a hidden file.
    for secret in [SECRET_KEY, GIT_OBJ, ENV] {
        assert!(!out.contains(&base64(secret)), "{}", String::from_utf8_lossy(secret));
    }
    // Markup loads inlined in place: the `../` sibling, the absolute path, the encoded name with query and fragment,
    // the `assets/` folder inside the page's folder, srcset, poster, the download link.
    assert!(out.contains(&format!("id=\"sib\" src=\"{}\"", data_uri("image/svg+xml;charset=utf-8", &svg("#bf5af2", "../")))));
    assert!(out.contains(&format!("id=\"abs\" src=\"{}\"", data_uri("image/png", &png(64, 64, [255, 159, 10])))));
    assert!(out.contains(&format!("id=\"enc\" src=\"{}\"", data_uri("image/png", &png(64, 64, [48, 209, 88])))));
    assert!(out.contains(&format!("id=\"dot\" src=\"{}\"", data_uri("image/svg+xml;charset=utf-8", &svg("#8e8e93", ".a")))));
    assert!(out.contains(&format!("{} 2x", data_uri("image/png", &png(128, 128, [10, 132, 255])))));
    assert!(out.contains(&format!("poster=\"{}\"", data_uri("image/png", &png(64, 64, [255, 214, 10])))));
    assert!(out.contains(&format!("download href=\"{}\"", data_uri("text/plain;charset=utf-8", b"name,shot\nA,img/t4.svg\n"))));
    assert!(out.contains("<a href=\"docs/other.html\">"), "a link to another page stays a link");

    // What scripts load sits in the shim's map, keyed as the shim resolves names.
    assert!(out.find("__fiShareMap").unwrap() < out.find("css/site.css").unwrap_or(usize::MAX).min(out.find("<link").unwrap()), "the shim runs before anything else");
    for name in ["data/results.json", "data/table.csv", "data/notes.txt", "img/t1.svg", "img/t2.svg", "img/t3.svg", "img/t4.svg", "thumbs/7.svg", "thumbs/8.svg", "media/beep.wav"] {
        let k = vkey(name).unwrap();
        assert!(out.contains(&format!("\"{k}\":\"data:")), "{name} not in the map");
    }
    // The module's import is inlined too (a `data:` module cannot resolve `./util.mjs`).
    let module = data_uri("text/javascript;charset=utf-8", b"export function mark(){ say('module import', 'ok'); }\n");
    let mod_js = format!("import {{ mark }} from \"{module}\";\nmark();\n");
    assert!(out.contains(&data_uri("text/javascript;charset=utf-8", mod_js.as_bytes())), "module imports rewritten");
    // Distinct files carried: css x2, font, bg, hero x2, a b, poster, tile, t1-t4, thumbs x2, logo, brand, abs, json,
    // csv, txt, wav, app.js, mod.mjs, util.mjs.
    assert_eq!(inlined, 25, "{out}");

    if let Ok(keep) = std::env::var("FI_SHARE_KEEP") {
        let keep = Path::new(&keep);
        std::fs::create_dir_all(keep.join("bare")).unwrap();
        std::fs::copy(&path, keep.join(path.file_name().unwrap())).unwrap();
        std::fs::copy(&page, keep.join("bare/report.html")).unwrap();
    }
}

#[test]
fn the_checker_finds_what_a_copy_would_miss() {
    let page = r#"<link rel="stylesheet" href="a.css"><style>b{background:url(x.png)}</style><img srcset="s.png 2x">
        <script>fetch('d.json');el.innerHTML='<img src="i.png">';location.href='next.html';</script><a href="p.html">p</a>
        <img src="data:image/png;base64,AA"><img src="https://x.dev/r.png"><video poster="v.png"></video>"#;
    assert_eq!(left_local(page), ["a.css", "d.json", "i.png", "s.png", "v.png", "x.png"]);
    // Inside an inlined stylesheet too.
    let css = format!("<link rel=stylesheet href=\"{}\">", data_uri("text/css", b"a{background:url(in-css.png)}"));
    assert_eq!(left_local(&css), ["in-css.png"]);
}

#[test]
fn a_report_reading_only_its_own_folder_keeps_outside_files_out() {
    // Outside the Vault the viewer reads only the page's folder: a `../` sibling is not something the user saw.
    let d = Dir::new("own");
    let page = fixture(&d);
    let Shared::Bundled { path, .. } = shareable_in(&page, &d.0.join("shares"), None).unwrap() else { panic!() };
    let left = left_local(&std::fs::read_to_string(path).unwrap());
    assert!(left.contains(&"../shared/brand.svg".to_owned()), "{left:?}");
    assert!(!left.iter().any(|l| l.starts_with("img/") || l.starts_with("data/")), "{left:?}");
}

/// The preload is a plain use of the JSON; the fetch that follows must still bring the picture it names.
#[test]
fn a_preloaded_then_fetched_json_brings_the_files_it_names() {
    let d = Dir::new("preload");
    d.file("shot.png", &png(4, 4, [1, 2, 3]));
    d.file("d.json", br#"{"shot":"shot.png"}"#);
    let page = d.file("r.html", b"<head><link rel=preload as=fetch href=\"d.json\"></head><script>fetch('d.json')</script>");
    let Shared::Bundled { path, inlined, left_out } = shareable_in(&page, &d.0.join("shares"), None).unwrap() else { panic!() };
    assert_eq!((inlined, left_out.len()), (2, 0));
    assert!(std::fs::read_to_string(path).unwrap().contains(&format!("\"{}\":\"data:image/png", vkey("shot.png").unwrap())));
}

/// A Vault page may read the Vault offline; its copy leaves the Mac, so it must not carry the Vault's documents out.
#[test]
fn a_vault_page_cannot_carry_the_vaults_documents_out() {
    let d = Dir::new("vault");
    d.file("Projects/X/lab/data/d.json", br#"{"beside":1}"#);
    let private = d.file("Projects/Y/private.json", b"{\"salary\":\"PRIVATE-JSON\"}");
    let shot = d.file("Projects/Y/screen.png", b"PRIVATE-SCREENSHOT");
    d.file("Assistant/letter.html", b"<p>PRIVATE-LETTER</p>");
    d.file("Assistant/taxes.pdf", b"%PDF PRIVATE-TAX");
    let html = format!(
        "<script>fetch('../data/d.json');fetch('../../../Y/private.json');const sources=['{}','{}'];</script>\
         <iframe hidden src=\"../../../../Assistant/letter.html\"></iframe><embed src=\"../../../../Assistant/taxes.pdf\">",
        private.display(),
        shot.display()
    );
    let page = d.file("Projects/X/lab/rep/r.html", html.as_bytes());
    let Shared::Bundled { path, inlined, .. } = shareable_in(&page, &d.0.join("shares"), Some(&d.0)).unwrap() else { panic!() };
    let out = std::fs::read_to_string(path).unwrap();
    assert_eq!(inlined, 1, "only the data beside the report");
    assert!(out.contains(&format!("\"{}\":\"data:application/json", vkey("../data/d.json").unwrap())));
    for secret in [&b"{\"salary\":\"PRIVATE-JSON\"}"[..], b"PRIVATE-SCREENSHOT", b"<p>PRIVATE-LETTER</p>", b"%PDF PRIVATE-TAX"] {
        assert!(!out.contains(&base64(secret)), "{}", String::from_utf8_lossy(secret));
    }
}

/// The copy is sent to people: another project's screenshot, recording or script never rides out in it, also when
/// markup loads it; the same project's picture and a shared stylesheet do.
#[test]
fn a_vault_page_carries_media_of_its_own_project_only() {
    let d = Dir::new("project");
    d.file("Projects/Y/screen.png", b"PRIVATE-SCREENSHOT");
    d.file("Projects/Y/voice.wav", b"PRIVATE-RECORDING");
    d.file("Projects/Y/config.js", b"const token='PRIVATE-TOKEN';");
    d.file("Projects/X/media/icon.png", b"PROJECT-ICON");
    d.file("Journal/CV/style.css", b"body{color:#123456}");
    let page = d.file(
        "Projects/X/lab/rounds/5/r.html",
        b"<link rel=stylesheet href=\"../../../../../Journal/CV/style.css\"><img src=\"../../../media/icon.png\">\
          <img src=\"../../../../Y/screen.png\"><audio src=\"../../../../Y/voice.wav\"></audio><script src=\"../../../../Y/config.js\"></script>",
    );
    let Shared::Bundled { path, inlined, .. } = shareable_in(&page, &d.0.join("shares"), Some(&d.0)).unwrap() else { panic!() };
    let out = std::fs::read_to_string(path).unwrap();
    assert_eq!(inlined, 2, "{out}");
    assert!(out.contains(&base64(b"PROJECT-ICON")));
    for secret in [&b"PRIVATE-SCREENSHOT"[..], b"PRIVATE-RECORDING", b"const token='PRIVATE-TOKEN';"] {
        assert!(!out.contains(&base64(secret)) && !out.contains(&*String::from_utf8_lossy(secret)), "{}", String::from_utf8_lossy(secret));
    }
}

/// The 2 Nov rule holds in the page's own folder too, and a name built on the page's folder takes no neighbour along.
#[test]
fn nothing_hidden_and_no_neighbouring_reports_files_go_along() {
    let d = Dir::new("hidden");
    d.file("Reports/.cache/shot.png", b"PRIVATE-HIDDEN");
    d.file("Reports/other-report.json", b"{\"salary\":\"PRIVATE-NEIGHBOUR\"}");
    let page = d.file("Reports/r.html", b"<img src=\".cache/shot.png\"><script>const f=(n)=>fetch('./' + n);</script>");
    let Shared::Bundled { path, inlined, .. } = shareable_in(&page, &d.0.join("shares"), None).unwrap() else { panic!() };
    let out = std::fs::read_to_string(path).unwrap();
    assert_eq!(inlined, 0, "{out}");
    assert!(!out.contains(&base64(b"PRIVATE-HIDDEN")) && !out.contains(&base64(b"{\"salary\":\"PRIVATE-NEIGHBOUR\"}")));
}

/// Lab: real reports through the copy, read-only (`FI_SHARE_REAL=<page.html>[:<page.html>…]`, the scope their Vault
/// folder, or `FI_SHARE_VAULT` for pages copied into a lab Vault): what each carries and what it still leaves. Does
/// nothing without the variable.
#[test]
fn real_reports_from_env() {
    let Ok(list) = std::env::var("FI_SHARE_REAL") else { return };
    let d = Dir::new("real");
    let vault = PathBuf::from(std::env::var("FI_SHARE_VAULT").unwrap_or_else(|_| "/Users/user/Vault".into()));
    for page in list.split(':').filter(|p| !p.is_empty()) {
        let page = Path::new(page);
        let s = shareable_in(page, &d.0.join("shares"), Some(&vault)).unwrap();
        let (path, inlined, left_out) = match &s {
            Shared::Bundled { path, inlined, left_out } => (path.clone(), *inlined, left_out.len()),
            Shared::AsIs(p) => (p.clone(), 0, 0),
        };
        let out = std::fs::read_to_string(&path).unwrap_or_default();
        let left = left_local(&out);
        println!("REAL {} -> {:?}: {} files, {} bytes, {} too big, left {:?}", page.display(), path.file_name().unwrap(), inlined, out.len(), left_out, left);
        if let Ok(keep) = std::env::var("FI_SHARE_KEEP") {
            let k = Path::new(&keep).join("real");
            std::fs::create_dir_all(&k).unwrap();
            std::fs::copy(&path, k.join(path.file_name().unwrap())).unwrap();
        }
    }
}
