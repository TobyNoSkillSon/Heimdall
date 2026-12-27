//! Did the viewer's page actually paint? (bug notes 2026-12-15T00-36-27 and 00-44-34.)
//!
//! 15 Dec 00:35, Toby: "it's just black, I see nothing." The Jarvis progress report sat outside the report folders, so
//! the viewer ran it with page scripts off (`viewer::script_access`); its body was built by a script, so nothing drew.
//! The viewer's own load script still ran and posted, and Heimdall said "Showing: loaded". A page load proves nothing
//! about paint. After a page loads the viewer now looks twice: what the page has visible (`PROBE_SCRIPT`, run by the
//! app, which works with page scripts off) and what WebKit actually drew (a snapshot of the view, read as pixels and
//! never saved). A page with nothing to see is reported blank, with why, and the viewer says so on screen instead of
//! staying black. Nothing of the page's text or pixels leaves the helper: only counts and the verdict.

use serde_json::Value;

/// First look after the page's load finished (CSS fades settle), and the second look when the first saw no paint.
pub const FIRST_LOOK: f64 = 0.35;
pub const SECOND_LOOK: f64 = 1.0;
/// A check that never answers (a stuck web process) releases the held load report after this long, unchecked.
pub const GIVE_UP: f64 = 3.0;

/// The snapshot is read at this many pixels a side (stretched): enough to see text strokes, cheap to scan.
pub const SAMPLE: usize = 128;
/// A pixel differs from the first one when any channel differs by more than this (out of 255).
pub const TOLERANCE: u8 = 6;
/// At least this many differing pixels count as paint.
pub const MIN_PAINTED: usize = 2;
/// A view smaller than this (points) is not snapshotted: not laid out yet, so its pixels say nothing.
pub const MIN_VIEW: f64 = 40.0;

/// Run by the viewer (not the page) once the page loaded: visible text characters (capped), visible pictures and
/// controls, visible canvases (blank without scripts), and the page's script elements, as JSON text. An element counts
/// only when it and every parent are displayed, not hidden and not transparent, and it has a size. With page scripts
/// off the DOM holds no script elements, so the viewer adds the file's own count (`Probe::with_source_scripts`).
pub const PROBE_SCRIPT: &str = r#"(()=>{const d=document,b=d.body;let text=0,graphics=0,canvas=0,seen=0;
const shown=e=>{for(let n=e;n&&n.nodeType===1;n=n.parentElement){const c=getComputedStyle(n);if(c.display==='none'||c.visibility==='hidden'||parseFloat(c.opacity)<0.05)return false}return true};
const sized=e=>{const r=e.getBoundingClientRect();return r.width>=1&&r.height>=1};
if(b){const w=d.createTreeWalker(b,NodeFilter.SHOW_TEXT);let n;
while((n=w.nextNode())&&text<400&&seen<5000){seen++;const t=n.nodeValue.trim();if(!t)continue;const p=n.parentElement;
if(!p||/^(SCRIPT|STYLE|TEMPLATE)$/.test(p.tagName)||!sized(p)||!shown(p))continue;text+=t.length}
for(const e of b.querySelectorAll('img,svg,video,picture,iframe,object,embed,input,button,textarea,select,canvas')){
if(graphics+canvas>=40)break;const r=e.getBoundingClientRect();if(r.width<8||r.height<8||!shown(e))continue;
if(e.tagName==='CANVAS')canvas++;else if(e.tagName.toLowerCase()!=='svg'||e.childElementCount>0)graphics++}}
return JSON.stringify({text,graphics,canvas,scripts:d.scripts.length})})()"#;

/// What the probe found on the page.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Probe {
    pub text: u64,
    pub graphics: u64,
    pub canvas: u64,
    pub scripts: u64,
}

impl Probe {
    /// The probe's answer (JSON text, or an object WebKit bridged); `None` when it is not one.
    pub fn parse(v: &Value) -> Option<Probe> {
        let v = match v {
            Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
            v => v.clone(),
        };
        let n = |k: &str| v.get(k).and_then(Value::as_u64);
        Some(Probe { text: n("text")?, graphics: n("graphics")?, canvas: n("canvas").unwrap_or(0), scripts: n("scripts").unwrap_or(0) })
    }

    /// Something a person could see: text, a picture or control, or a canvas a running script can draw.
    pub fn has_content(&self, scripts_on: bool) -> bool {
        self.text > 0 || self.graphics > 0 || (scripts_on && self.canvas > 0)
    }

    /// The probe with the script tags counted in the page's own file (`scripts_in_source`) when the DOM showed fewer.
    /// VM run 15 Dec: with page scripts off WebKit keeps no script elements in the DOM (`document.scripts` was 0 for a
    /// page with a script), so a script-built page read as empty. The file says what the DOM no longer does.
    pub fn with_source_scripts(self, in_source: u64) -> Probe {
        Probe { scripts: self.scripts.max(in_source), ..self }
    }
}

/// At most this much of a page's file is read for its script tags (a report is far smaller).
pub const MAX_SOURCE: u64 = 2 * 1024 * 1024;

/// How many `<script` tags (any case, ended by a space, `>` or `/`) a page's source holds. Only the count is kept. A
/// tag inside a comment counts too: the page is blank either way, and only the reason's wording depends on it.
pub fn scripts_in_source(src: &[u8]) -> u64 {
    const TAG: &[u8] = b"<script";
    let mut n = 0;
    let mut i = 0;
    while i + TAG.len() < src.len() {
        if src[i..i + TAG.len()].eq_ignore_ascii_case(TAG) && matches!(src[i + TAG.len()], b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
            n += 1;
            i += TAG.len();
        } else {
            i += 1;
        }
    }
    n
}

/// Whether a snapshot's pixels (RGBA rows, `stride` bytes apart) hold paint: at least `MIN_PAINTED` pixels that differ
/// from the first by more than `TOLERANCE` in any channel. A solid fill, black or any colour, is no paint.
pub fn painted(px: &[u8], w: usize, h: usize, stride: usize) -> bool {
    if w == 0 || h == 0 || stride < w * 4 || px.len() < stride * (h - 1) + w * 4 {
        return false;
    }
    let first = [px[0], px[1], px[2], px[3]];
    let mut differing = 0;
    for y in 0..h {
        let row = &px[y * stride..y * stride + w * 4];
        for p in row.chunks_exact(4) {
            if p.iter().zip(first.iter()).any(|(a, b)| a.abs_diff(*b) > TOLERANCE) {
                differing += 1;
                if differing >= MIN_PAINTED {
                    return true;
                }
            }
        }
    }
    false
}

/// What a snapshot says about paint, given whether the view was really on screen while it was taken (review 15 Dec: a
/// window off the current Space, minimised, covered or ordered out is not drawn by WebKit, so its snapshot can come back
/// a solid fill). Paint seen is proof anywhere; a solid fill counts only from a view on screen, otherwise it is unknown.
pub fn pixels_seen(painted: Option<bool>, on_screen: bool) -> Option<bool> {
    match painted {
        Some(false) if !on_screen => None,
        p => p,
    }
}

// ---- late paint (review 15 Dec): a page judged blank that paints later loses its note, with no idle polling ----

/// The isolated script world the watch runs in, and the message handler it alone can post to: the page's own scripts
/// can neither see the watch nor post to it, and the watch grants the page nothing.
pub const WATCH_WORLD: &str = "fi-viewer-paint";
pub const WATCH_HANDLER: &str = "heimdallPaint";
/// A change is posted this long after the first one (more changes in between are the same post), doubled for each
/// look that still found the page blank, up to `WATCH_SETTLE_MAX_MS`: a page that churns unseen costs ever fewer looks.
pub const WATCH_SETTLE_MS: u32 = 300;
pub const WATCH_SETTLE_MAX_MS: u32 = 15_000;

/// The wait before the next post, after `looks` looks that still found the page blank.
pub fn watch_settle(looks: u32) -> u32 {
    WATCH_SETTLE_MS.saturating_mul(1u32 << looks.min(16)).min(WATCH_SETTLE_MAX_MS)
}

/// Armed by the viewer over a page judged blank, in `WATCH_WORLD`. It waits for something that can bring paint (the
/// DOM changing, a picture, video or font arriving, a CSS animation or transition, a resize), then posts its
/// generation once and stops. Nothing runs while nothing happens: no timer until a change, no polling. Arming again
/// stops the previous watch. It posts only `{"gen": n}`: nothing of the page.
pub fn watch_script(gen: u64, settle_ms: u32) -> String {
    format!(
        r#"(()=>{{const w=window,d=document,g={gen},ms={settle_ms},ev=['load','loadeddata','animationstart','animationend','transitionend'];
if(w.__fiPaintStop)w.__fiPaintStop();let t=0,done=false;
const stop=()=>{{done=true;clearTimeout(t);mo.disconnect();for(const e of ev)w.removeEventListener(e,poke,true);w.removeEventListener('resize',poke);
try{{d.fonts.removeEventListener('loadingdone',poke)}}catch(e){{}}w.__fiPaintStop=null}};
const post=()=>{{if(done)return;stop();try{{w.webkit.messageHandlers.{WATCH_HANDLER}.postMessage(JSON.stringify({{gen:g}}))}}catch(e){{}}}};
const poke=()=>{{if(!t&&!done)t=setTimeout(post,ms)}};
const mo=new MutationObserver(poke);
mo.observe(d,{{subtree:true,childList:true,attributes:true,characterData:true}});
for(const e of ev)w.addEventListener(e,poke,true);w.addEventListener('resize',poke);
try{{d.fonts.addEventListener('loadingdone',poke)}}catch(e){{}}
w.__fiPaintStop=stop;}})()"#
    )
}

/// The generation a watch posted (`{"gen": n}`, as JSON text or an object); `None` for anything else.
pub fn watch_gen(v: &Value) -> Option<u64> {
    let v = match v {
        Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
        v => v.clone(),
    };
    v.get("gen").and_then(Value::as_u64)
}

/// Whether a watch's post asks for a look: it carries the current generation (not one from an earlier page or load) and
/// the page's last report is blank (not one drawn since, and not a new page whose report is still held).
pub fn watch_post_counts(posted: Option<u64>, current: u64, reported_blank: bool) -> bool {
    posted == Some(current) && reported_blank
}

/// What a verdict does to the load report (`FileViewer::paint_settled`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Settle {
    /// Nothing: the give-up of a check already settled, or a look that saw nothing about a page not blank.
    Ignore,
    /// A look the watch asked for could see nothing: the blank report stands and the watch is armed again.
    Rewatch,
    /// Report this: blank (and why) or drawn, and whether that is ok.
    Report { blank: Option<&'static str>, ok: bool },
}

/// `verdict` `None` is the give-up; `held`: the report still waits for this verdict; `was_blank`: the last report was
/// blank; `nav_failed`: the page's navigation failed, so nothing makes it ok.
pub fn settle(verdict: Option<&Paint>, held: bool, was_blank: bool, nav_failed: bool) -> Settle {
    match verdict {
        None if !held => Settle::Ignore,
        Some(Paint::Unchecked) if !held => {
            if was_blank {
                Settle::Rewatch
            } else {
                Settle::Ignore
            }
        }
        v => {
            let blank = match v {
                Some(Paint::Blank(why)) => Some(*why),
                _ => None,
            };
            Settle::Report { blank, ok: !nav_failed && blank.is_none() }
        }
    }
}
// ---- end late paint ----

/// The viewer's verdict on a loaded page.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    /// Something visible is there (and, when a snapshot was read, WebKit drew it).
    Drawn,
    /// Nothing to see; the plain-words reason.
    Blank(&'static str),
    /// Neither look answered: no verdict either way.
    Unchecked,
}

pub const BLANK_SCRIPTED: &str = "it builds its content with scripts, and the viewer runs scripts only for pages in a report folder";
pub const BLANK_EMPTY: &str = "the page has nothing visible to show";
pub const BLANK_UNPAINTED: &str = "WebKit drew nothing where the page should be";
pub const BLANK_RULES: &str = "the viewer's offline rules did not load, so the page was not opened";

/// The verdict from the probe (`None`: it did not answer) and the snapshot (`None`: none was taken or read; `Some(false)`:
/// a solid fill). A page with nothing visible is blank whatever its pixels (a background alone is nothing to read); a
/// page with content that WebKit did not draw is blank too, but only after the second look (`last_look`), so a late
/// fade or picture gets its time. A page whose own scripts run and that is still empty also gets the second look (its
/// script may build it a moment after load); with scripts off nothing will come, so it is blank at once.
pub fn judge(probe: Option<Probe>, pixels: Option<bool>, scripts_on: bool, last_look: bool) -> Option<Paint> {
    match (probe, pixels) {
        (None, None) => Some(Paint::Unchecked),
        (Some(p), _) if !p.has_content(scripts_on) && scripts_on && !last_look => None,
        (Some(p), _) if !p.has_content(scripts_on) => Some(Paint::Blank(if !scripts_on && p.scripts > 0 { BLANK_SCRIPTED } else { BLANK_EMPTY })),
        (_, Some(true)) | (Some(_), None) => Some(Paint::Drawn),
        (_, Some(false)) if last_look => Some(Paint::Blank(BLANK_UNPAINTED)),
        (_, Some(false)) => None,
    }
}

/// The two lines the viewer shows over a blank page (title, detail).
pub fn recovery_text(why: &str) -> (&'static str, String) {
    let mut d = why.to_owned();
    if let Some(c) = d.get_mut(0..1) {
        c.make_ascii_uppercase();
    }
    ("Nothing to show", d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn solid(w: usize, h: usize, c: [u8; 4]) -> Vec<u8> {
        c.iter().copied().cycle().take(w * h * 4).collect()
    }

    /// 00:35, the Jarvis progress report: a script-built body with page scripts off is blank, named as scripts.
    #[test]
    fn a_script_built_page_with_scripts_off_is_blank_and_says_why() {
        let p = Probe { text: 0, graphics: 0, canvas: 1, scripts: 3 };
        assert_eq!(judge(Some(p), Some(false), false, false), Some(Paint::Blank(BLANK_SCRIPTED)));
        // Its gradient background alone is no content: still blank, even with pixels.
        assert_eq!(judge(Some(p), Some(true), false, false), Some(Paint::Blank(BLANK_SCRIPTED)));
        // The same page in a report folder (scripts on) has its canvas to draw on.
        assert_eq!(judge(Some(p), Some(true), true, false), Some(Paint::Drawn));
        let empty = Probe::default();
        assert_eq!(judge(Some(empty), None, false, false), Some(Paint::Blank(BLANK_EMPTY)));
        // With scripts on, an empty page may still be built: look again, and blank only after the second look.
        let built_late = Probe { scripts: 2, ..Probe::default() };
        assert_eq!(judge(Some(built_late), Some(false), true, false), None);
        assert_eq!(judge(Some(built_late), Some(false), true, true), Some(Paint::Blank(BLANK_EMPTY)));
    }

    /// VM run 15 Dec: the script-built page outside the report folders came back `scripts: 0` (WebKit drops script
    /// elements with page scripts off) and was named empty. Its file's script tags name the real reason.
    #[test]
    fn a_script_only_page_is_named_by_its_source_when_the_dom_dropped_its_scripts() {
        let src = br#"<!doctype html><html><body><main id="app"></main><script>document.getElementById('app').innerHTML='<h1>x</h1>'</script></body></html>"#;
        assert_eq!(scripts_in_source(src), 1);
        let dom = Probe { text: 0, graphics: 0, canvas: 0, scripts: 0 };
        assert_eq!(judge(Some(dom), None, false, false), Some(Paint::Blank(BLANK_EMPTY)), "the DOM alone misnames it");
        let p = dom.with_source_scripts(scripts_in_source(src));
        assert_eq!(judge(Some(p), None, false, false), Some(Paint::Blank(BLANK_SCRIPTED)));
        assert_eq!(judge(Some(p), Some(false), false, true), Some(Paint::Blank(BLANK_SCRIPTED)));
        // A page with no script stays empty; the DOM's own count is never lowered.
        assert_eq!(scripts_in_source(b"<!doctype html><html><body></body></html>"), 0);
        let empty = Probe::default().with_source_scripts(0);
        assert_eq!(judge(Some(empty), None, false, false), Some(Paint::Blank(BLANK_EMPTY)));
        assert_eq!(Probe { scripts: 3, ..Probe::default() }.with_source_scripts(1).scripts, 3);
        // Content still wins: a static page with a script is drawn.
        let shown = Probe { text: 12, ..Probe::default() }.with_source_scripts(2);
        assert_eq!(judge(Some(shown), None, false, false), Some(Paint::Drawn));
    }

    #[test]
    fn script_tags_are_counted_in_any_case_and_nothing_else_is() {
        assert_eq!(scripts_in_source(b"<script>a</script><SCRIPT src=x.js></SCRIPT><Script\ntype=module>b</Script><script/>"), 4);
        for none in [&b"<noscript>no</noscript>"[..], b"<scripts>", b"</script>", b"<scriptx>", b"script", b"", b"<script"] {
            assert_eq!(scripts_in_source(none), 0, "{}", String::from_utf8_lossy(none));
        }
        assert_eq!(scripts_in_source(b"<!-- <script> -->"), 1, "a commented tag counts: only the wording changes");
    }

    #[test]
    fn a_static_page_that_drew_is_drawn() {
        let p = Probe { text: 120, graphics: 2, canvas: 0, scripts: 0 };
        assert_eq!(judge(Some(p), Some(true), false, false), Some(Paint::Drawn));
        // No snapshot (the view not laid out, a failed snapshot): the probe alone decides.
        assert_eq!(judge(Some(p), None, false, true), Some(Paint::Drawn));
        assert_eq!(judge(None, Some(true), false, false), Some(Paint::Drawn));
        assert_eq!(judge(None, None, false, true), Some(Paint::Unchecked));
    }

    /// Text WebKit never drew (a fade that never ends, text the colour of the page) waits for the second look.
    #[test]
    fn content_that_never_paints_is_blank_only_after_the_second_look() {
        let p = Probe { text: 40, graphics: 0, canvas: 0, scripts: 0 };
        assert_eq!(judge(Some(p), Some(false), true, false), None, "look again");
        assert_eq!(judge(Some(p), Some(false), true, true), Some(Paint::Blank(BLANK_UNPAINTED)));
        assert_eq!(judge(None, Some(false), true, true), Some(Paint::Blank(BLANK_UNPAINTED)));
    }

    #[test]
    fn solid_fills_are_no_paint_and_text_strokes_are() {
        let (w, h) = (SAMPLE, SAMPLE);
        assert!(!painted(&solid(w, h, [0, 0, 0, 255]), w, h, w * 4), "solid black");
        assert!(!painted(&solid(w, h, [0, 0, 0, 0]), w, h, w * 4), "transparent");
        assert!(!painted(&solid(w, h, [20, 24, 30, 255]), w, h, w * 4), "any solid colour");
        let mut noise = solid(w, h, [10, 10, 10, 255]);
        noise[4 * 50] = 10 + TOLERANCE; // within tolerance: compression or dithering
        assert!(!painted(&noise, w, h, w * 4));
        let mut text = solid(w, h, [0, 0, 0, 255]);
        for x in [75usize, 76] {
            text[(40 * w + x) * 4..(40 * w + x) * 4 + 3].copy_from_slice(&[230, 230, 230]);
        }
        assert!(painted(&text, w, h, w * 4), "two light pixels on black");
        // Rows with padding: only each row's pixels count.
        let stride = w * 4 + 16;
        let mut padded = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                padded[y * stride + x * 4 + 3] = 255;
            }
            padded[y * stride + w * 4..(y + 1) * stride].fill(200);
        }
        assert!(!painted(&padded, w, h, stride), "row padding is not paint");
        assert!(!painted(&[], 0, 0, 0) && !painted(&[0; 8], 2, 2, 8), "too short");
    }

    #[test]
    fn the_probe_answer_parses_as_text_or_object() {
        assert_eq!(Probe::parse(&json!(r#"{"text":5,"graphics":1,"canvas":0,"scripts":2}"#)), Some(Probe { text: 5, graphics: 1, canvas: 0, scripts: 2 }));
        assert_eq!(Probe::parse(&json!({"text": 0, "graphics": 0})), Some(Probe::default()));
        assert_eq!(Probe::parse(&json!("not json")), None);
        assert_eq!(Probe::parse(&json!({"graphics": 1})), None);
    }

    /// The probe reads counts only (privacy: no page text or pixels leave the helper) and skips hidden elements.
    #[test]
    fn the_probe_counts_and_never_returns_page_text() {
        assert!(PROBE_SCRIPT.contains("JSON.stringify({text,graphics,canvas,scripts:d.scripts.length})"));
        assert!(!PROBE_SCRIPT.contains("innerText") && !PROBE_SCRIPT.contains("textContent"));
        for hidden in ["display==='none'", "visibility==='hidden'", "opacity)<0.05"] {
            assert!(PROBE_SCRIPT.contains(hidden), "{hidden}");
        }
        assert!(!PROBE_SCRIPT.contains("postMessage"), "the app reads it; the page is never told");
    }

    /// Review 15 Dec: a window off the current Space (or hidden, covered, minimised) snapshots as a solid fill. That is
    /// no evidence of a blank page: the probe decides alone, and a page with content is drawn, never "WebKit drew nothing".
    #[test]
    fn a_solid_snapshot_of_a_view_off_screen_is_no_evidence() {
        assert_eq!(pixels_seen(Some(false), false), None);
        assert_eq!(pixels_seen(Some(false), true), Some(false));
        assert_eq!(pixels_seen(Some(true), false), Some(true), "paint seen is proof anywhere");
        assert_eq!(pixels_seen(None, true), None);
        let p = Probe { text: 40, graphics: 0, canvas: 0, scripts: 0 };
        assert_eq!(judge(Some(p), pixels_seen(Some(false), false), true, true), Some(Paint::Drawn));
        assert_eq!(judge(Some(p), pixels_seen(Some(false), true), true, true), Some(Paint::Blank(BLANK_UNPAINTED)));
        assert_eq!(judge(None, pixels_seen(Some(false), false), true, true), Some(Paint::Unchecked));
    }

    /// Review 15 Dec: a page that paints after the second look (a fade, a late script, a slow picture) must lose the
    /// blank note. The watch reacts to what can bring paint, posts once, carries only its generation, and backs off.
    #[test]
    fn the_late_paint_watch_reacts_to_changes_posts_once_and_never_polls() {
        let s = watch_script(7, 300);
        for wanted in ["MutationObserver", "'load'", "'loadeddata'", "'animationend'", "'transitionend'", "loadingdone", "'resize'", "messageHandlers.heimdallPaint.postMessage(JSON.stringify({gen:g}))", "const w=window,d=document,g=7,ms=300"] {
            assert!(s.contains(wanted), "{wanted}");
        }
        // One post, then it stops; arming again stops the previous watch.
        assert!(s.contains("const post=()=>{if(done)return;stop();") && s.contains("if(w.__fiPaintStop)w.__fiPaintStop()"));
        // No polling: no interval, no animation-frame loop; the only timer starts on a change.
        assert!(!s.contains("setInterval") && !s.contains("requestAnimationFrame"));
        assert_eq!(s.matches("setTimeout(").count(), 1);
        assert!(s.contains("const poke=()=>{if(!t&&!done)t=setTimeout(post,ms)}"));
        // Nothing of the page leaves: no text, no markup.
        assert!(!s.contains("innerText") && !s.contains("textContent") && !s.contains("innerHTML"));
        assert_eq!(watch_gen(&json!(r#"{"gen":7}"#)), Some(7));
        assert_eq!(watch_gen(&json!({"gen": 3})), Some(3));
        assert_eq!(watch_gen(&json!({"failed": []})), None);
        assert_eq!(watch_gen(&json!("x")), None);
        assert_eq!((watch_settle(0), watch_settle(1), watch_settle(2)), (300, 600, 1200));
        assert_eq!((watch_settle(6), watch_settle(40)), (WATCH_SETTLE_MAX_MS, WATCH_SETTLE_MAX_MS));
    }

    /// Review 15 Dec: the order of events around a load. A give-up after the verdict changes nothing; a page judged blank
    /// that paints later is reported drawn and ok; a recheck that sees nothing keeps the blank report and watches on; a
    /// failed navigation is never ok; a post from an earlier load or about a page no longer blank asks for nothing.
    #[test]
    fn verdicts_late_paint_and_stale_posts_settle_in_order() {
        let blank = Paint::Blank(BLANK_EMPTY);
        // First verdict on a held report.
        assert_eq!(settle(Some(&blank), true, false, false), Settle::Report { blank: Some(BLANK_EMPTY), ok: false });
        assert_eq!(settle(Some(&Paint::Drawn), true, false, false), Settle::Report { blank: None, ok: true });
        // The give-up releases only a report still held, unchecked.
        assert_eq!(settle(None, true, false, false), Settle::Report { blank: None, ok: true });
        assert_eq!(settle(None, false, true, false), Settle::Ignore, "a late give-up never clears a blank verdict");
        // Late paint: the watch's look finds it drawn.
        assert_eq!(settle(Some(&Paint::Drawn), false, true, false), Settle::Report { blank: None, ok: true });
        // The watch's look could see nothing: keep the blank report, watch again.
        assert_eq!(settle(Some(&Paint::Unchecked), false, true, false), Settle::Rewatch);
        assert_eq!(settle(Some(&Paint::Unchecked), false, false, false), Settle::Ignore);
        // A failed navigation stays not ok even when drawn.
        assert_eq!(settle(Some(&Paint::Drawn), true, false, true), Settle::Report { blank: None, ok: false });
        assert_eq!(settle(None, true, false, true), Settle::Report { blank: None, ok: false });
        // Watch posts.
        assert!(watch_post_counts(Some(4), 4, true));
        assert!(!watch_post_counts(Some(3), 4, true), "from an earlier load or page");
        assert!(!watch_post_counts(Some(4), 4, false), "drawn since, or a new page still held");
        assert!(!watch_post_counts(None, 4, true));
    }

    #[test]
    fn the_recovery_says_what_happened_in_plain_words() {
        let (t, d) = recovery_text(BLANK_SCRIPTED);
        assert_eq!(t, "Nothing to show");
        assert!(d.starts_with("It builds its content with scripts"));
        assert_eq!(recovery_text("").1, "");
    }
}
