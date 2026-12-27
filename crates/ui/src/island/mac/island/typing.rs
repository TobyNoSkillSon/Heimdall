//! Lab, notch typing (bug note 2026-12-15T00-00-49-2: "the caret jumps and the line shifts horizontally instead of
//! wrapping"): `heimdall-ui-demo --typing <dir>` types into the real composer as Toby does, one key a frame, through
//! every state the pull-down passes while he types (narrow and wide, busy and idle, a question docked, notes with
//! jobs arriving, a burst, caret edits, collapse and expand, a long persona name), and at each step measures the
//! native field: the caret inside what the field shows, no sideways scroll, every line visible, the caret where the
//! edit put it, the keyboard still in the field, the field inside its drawn fill. Each step is rendered at real size
//! (`typing-NN-step.png`, the display's scale) and the composer at 2x (`-zoom.png`).
//!
//! It uses only what the composer had before the fix (`Fields::composer`, the field editor), so the same file runs
//! on the baseline commit and on the candidate: `lab/notch-typing-1215/README.md`. Output: `typing-checks.txt` (one
//! line a check), `typing-probes.jsonl` (one line a probe) and the final `METRIC`/`RESULT` lines.

use std::fmt::Write as _;
use std::path::Path;

use objc2::rc::Retained;
use objc2_app_kit::{NSTextField, NSTextView};
use objc2_foundation::{MainThreadMarker, NSRange, NSRect};

use super::checks::{advance, composite, spin, Checks};
use super::host::with_host;
use crate::island::object::{Class, Event, Target, Token};

/// One frame at 60 Hz: a key a frame is fast typing.
const FRAME: f64 = 1.0 / 60.0;

/// What the native composer shows now.
#[derive(Clone, Debug, Default)]
struct Probe {
    placed: bool,
    editing: bool,
    first_responder: bool,
    len: usize,
    caret: usize,
    /// The field editor's visible rect, raw, in its own coordinates (flipped: y down). AppKit places it a few points
    /// left of and above the text container at rest (-2.8, -1.7 on the empty composer in the 15 Dec guest baseline):
    /// that is the field's inset, not a scroll, so it is kept here only as evidence.
    vis: (f64, f64, f64, f64),
    /// Where the text container starts in the editor (`textContainerOrigin`) and its line fragment padding.
    origin: (f64, f64),
    pad: f64,
    /// The text's used rect (`usedRectForTextContainer`, padding included), in the editor's coordinates.
    text: (f64, f64, f64, f64),
    /// How far the visible area starts right of (x) or below (y) the text container's start: the text scrolled out
    /// of view, the sideways scroll the bug note names. An inset (the visible area starting before the text) is 0.
    scroll_x: f64,
    scroll_y: f64,
    visible_h: f64,
    used_h: f64,
    lines: usize,
    /// Every line shows: the text's ink (its used rect less the padding at either end) lies inside the visible area
    /// on both axes, 0.75 pt of slack.
    fits: bool,
    /// Evidence only (not a check): the text's used rect lies inside the field's own bounds. AppKit does not clip a
    /// view's subviews to its bounds by default since macOS 14, so the editor's visible rect can reach past the field.
    in_field: bool,
    caret_visible: bool,
    /// The field's frame in island points (y down from the window's top), and the drawn fill's.
    field: (f64, f64, f64, f64),
    fill: Option<(f64, f64, f64, f64)>,
}

impl Probe {
    fn json(&self, step: &str) -> String {
        format!(
            "{{\"step\":{step:?},\"placed\":{},\"editing\":{},\"first_responder\":{},\"len\":{},\"caret\":{},\"scroll_x\":{:.2},\"scroll_y\":{:.2},\"visible_h\":{:.2},\"used_h\":{:.2},\"lines\":{},\"fits\":{},\"in_field\":{},\"caret_visible\":{},\"vis\":[{:.2},{:.2},{:.2},{:.2}],\"origin\":[{:.2},{:.2}],\"pad\":{:.2},\"text\":[{:.2},{:.2},{:.2},{:.2}],\"field\":[{:.2},{:.2},{:.2},{:.2}],\"fill\":{}}}",
            self.placed, self.editing, self.first_responder, self.len, self.caret, self.scroll_x, self.scroll_y, self.visible_h, self.used_h, self.lines, self.fits, self.in_field, self.caret_visible,
            self.vis.0, self.vis.1, self.vis.2, self.vis.3, self.origin.0, self.origin.1, self.pad,
            self.text.0, self.text.1, self.text.2, self.text.3,
            self.field.0, self.field.1, self.field.2, self.field.3,
            self.fill.map_or("null".to_string(), |f| format!("[{:.2},{:.2},{:.2},{:.2}]", f.0, f.1, f.2, f.3)),
        )
    }

    /// The field sits inside its fill (2 pt of slack for the text shift that lines the typed text up with the drawn
    /// placeholder, `field::TEXT_SHIFT`).
    fn inside_fill(&self) -> bool {
        let Some((fx, fy, fw, fh)) = self.fill else { return false };
        let (x, y, w, h) = self.field;
        x >= fx - 2.0 && y >= fy - 2.0 && x + w <= fx + fw + 2.0 && y + h <= fy + fh + 2.0
    }
}

fn composer() -> Option<Retained<NSTextField>> {
    with_host(|h| h.fields.composer()).flatten()
}

fn editor(field: &NSTextField) -> Option<Retained<NSTextView>> {
    field.currentEditor().and_then(|e| e.downcast::<NSTextView>().ok())
}

fn probe() -> Probe {
    let mut p = Probe::default();
    let Some(field) = composer() else { return p };
    p.placed = unsafe { field.superview() }.is_some();
    let text = field.stringValue().to_string();
    p.len = text.encode_utf16().count();
    let frame = field.frame();
    let (tw, th, fill) = with_host(|h| {
        let (tw, th) = h.island.target_size();
        let f = h.island.frame(h.clock.unwrap_or(0.0));
        let fill = f.slots.iter().find(|s| s.id.as_ref() == "reply.composer.fill").map(|s| (s.rect.x, s.rect.y, s.rect.w, s.rect.h));
        (tw, th, fill)
    })
    .unwrap_or((0.0, 0.0, None));
    // The click target's window: its origin at the top-centre, y up (`field::local`).
    p.field = (frame.origin.x - tw / 2.0, th - frame.origin.y - frame.size.height, frame.size.width, frame.size.height);
    p.fill = fill;
    let Some(tv) = editor(&field) else { return p };
    p.editing = true;
    p.first_responder = field.window().and_then(|w| w.firstResponder()).is_some_and(|r| std::ptr::eq(&*r as *const _ as *const u8, &*tv as *const _ as *const u8));
    let sel = tv.selectedRange();
    p.caret = sel.location;
    // The native visible area: the editor's visible rect (its clip view and every ancestor applied). Scroll is
    // measured from where the text container starts, so the field's own inset never reads as a scroll.
    let vis = tv.visibleRect();
    p.vis = (vis.origin.x, vis.origin.y, vis.size.width, vis.size.height);
    p.visible_h = vis.size.height;
    let origin = tv.textContainerOrigin();
    p.origin = (origin.x, origin.y);
    p.scroll_x = (vis.origin.x - origin.x).max(0.0);
    p.scroll_y = (vis.origin.y - origin.y).max(0.0);
    let (Some(lm), Some(tc)) = (unsafe { tv.layoutManager() }, unsafe { tv.textContainer() }) else { return p };
    p.pad = tc.lineFragmentPadding();
    let used = lm.usedRectForTextContainer(&tc);
    p.used_h = used.size.height;
    let text = NSRect::new(objc2_foundation::NSPoint::new(used.origin.x + origin.x, used.origin.y + origin.y), used.size);
    p.text = (text.origin.x, text.origin.y, text.size.width, text.size.height);
    let eps = 0.75;
    let ink_l = text.origin.x + p.pad.min(text.size.width / 2.0);
    let ink_r = text.origin.x + text.size.width - p.pad.min(text.size.width / 2.0);
    p.fits = ink_l >= vis.origin.x - eps
        && ink_r <= vis.origin.x + vis.size.width + eps
        && text.origin.y >= vis.origin.y - eps
        && text.origin.y + text.size.height <= vis.origin.y + vis.size.height + eps;
    let fb = field.bounds();
    let fv: &objc2_app_kit::NSView = &field;
    let tf = tv.convertRect_toView(text, Some(fv));
    p.in_field = tf.origin.x >= fb.origin.x - eps
        && tf.origin.y >= fb.origin.y - eps
        && tf.origin.x + tf.size.width <= fb.origin.x + fb.size.width + eps
        && tf.origin.y + tf.size.height <= fb.origin.y + fb.size.height + eps;
    let glyphs = lm.numberOfGlyphs();
    let mut i = 0;
    while i < glyphs {
        let mut range = NSRange::new(0, 0);
        unsafe { lm.lineFragmentRectForGlyphAtIndex_effectiveRange(i, &mut range) };
        p.lines += 1;
        i = (range.location + range.length).max(i + 1);
    }
    p.lines = p.lines.max(1);
    let caret = if p.len == 0 {
        NSRect::new(origin, objc2_foundation::NSSize::new(1.0, p.visible_h.min(18.0)))
    } else {
        let at = sel.location.min(p.len);
        let ch = NSRange::new(if at < p.len { at } else { p.len - 1 }, 1);
        let g = unsafe { lm.glyphRangeForCharacterRange_actualCharacterRange(ch, std::ptr::null_mut()) };
        let r = lm.boundingRectForGlyphRange_inTextContainer(g, &tc);
        let x = if at < p.len { r.origin.x } else { r.origin.x + r.size.width };
        NSRect::new(objc2_foundation::NSPoint::new(x + origin.x, r.origin.y + origin.y), objc2_foundation::NSSize::new(1.0, r.size.height))
    };
    p.caret_visible = caret.origin.x >= vis.origin.x - eps
        && caret.origin.x + caret.size.width <= vis.origin.x + vis.size.width + eps
        && caret.origin.y >= vis.origin.y - eps
        && caret.origin.y + caret.size.height <= vis.origin.y + vis.size.height + eps;
    p
}

/// Types `text` one character a frame through the field editor, as keys arrive; `each` sees every probe.
fn type_keys(text: &str, mut each: impl FnMut(&Probe)) {
    for ch in text.chars() {
        if let Some(tv) = composer().as_deref().and_then(editor) {
            let s = super::super::util::ns(&ch.to_string());
            unsafe { let _: () = objc2::msg_send![&*tv, insertText: &*s]; }
        }
        spin(0.0);
        advance(FRAME);
        each(&probe());
    }
}

/// Inserts `text` at once (a paste or a burst between two frames), then one frame.
fn burst(text: &str) {
    if let Some(tv) = composer().as_deref().and_then(editor) {
        let s = super::super::util::ns(text);
        unsafe { let _: () = objc2::msg_send![&*tv, insertText: &*s]; }
    }
    spin(0.0);
    advance(FRAME);
}

fn set_caret(at: usize) {
    if let Some(tv) = composer().as_deref().and_then(editor) {
        tv.setSelectedRange(NSRange::new(at, 0));
    }
    advance(FRAME);
}

fn delete_backward(n: usize) {
    for _ in 0..n {
        if let Some(tv) = composer().as_deref().and_then(editor) {
            unsafe { let _: () = objc2::msg_send![&*tv, deleteBackward: None::<&objc2::runtime::AnyObject>]; }
        }
        spin(0.0);
        advance(FRAME);
    }
}

fn clear() {
    super::checks::type_in(&composer(), "", true);
    advance(0.3);
}

struct Run<'a> {
    c: Checks,
    dir: &'a Path,
    probes: String,
    n: usize,
    /// Steps whose typing check failed: the metric (lower is better, 0 passes).
    bad: usize,
    keys: Keys,
}

/// Per-key probes of typed runs: those that saw the sideways scroll, the caret outside the view or a jump of the
/// caret, of all seen; every probe is kept (`typing-keys.jsonl`) so the count can be checked again.
#[derive(Default)]
struct Keys {
    bad: usize,
    seen: usize,
    log: String,
}

/// Every probe of a typed run: no sideways scroll, the caret in view, and the caret one further each key.
fn watch(keys: &mut Keys, from: usize) -> impl FnMut(&Probe) + '_ {
    let mut want = from;
    move |p: &Probe| {
        want += 1;
        keys.seen += 1;
        let bad = p.scroll_x >= 0.5 || !p.caret_visible || p.caret != want;
        if bad {
            keys.bad += 1;
        }
        let _ = writeln!(keys.log, "{}", p.json(&format!("key-{}-want-{want}{}", keys.seen, if bad { "-bad" } else { "" })));
    }
}

impl Run<'_> {
    /// Probes, judges and renders one step. `caret`: where the caret must be. `wrapped`: every line must show
    /// (the text is within the lines the field shows).
    fn step(&mut self, name: &str, caret: Option<usize>, wrapped: bool) -> Probe {
        self.n += 1;
        let p = probe();
        let tag = format!("{:02}-{name}", self.n);
        let _ = writeln!(self.probes, "{}", p.json(&tag));
        let mut ok = p.placed && p.editing && p.first_responder;
        self.c.check(ok, &format!("{tag}: the composer is placed and has the keyboard (placed {}, editing {}, first responder {})", p.placed, p.editing, p.first_responder));
        // Only the text scrolled out of view counts: the field's inset (the visible area starting a few points before
        // the text, raw x below 0) is no scroll.
        let still = p.scroll_x < 0.5;
        self.c.check(still, &format!("{tag}: no sideways scroll (scroll x {:.1} pt; visible area from x {:.1}, text from {:.1})", p.scroll_x, p.vis.0, p.origin.0));
        self.c.check(p.caret_visible, &format!("{tag}: the caret is inside what the field shows (caret {}, of {})", p.caret, p.len));
        ok &= still && p.caret_visible;
        if let Some(want) = caret {
            let at = p.caret == want;
            self.c.check(at, &format!("{tag}: the caret stays where the edit put it ({} = {want})", p.caret));
            ok &= at;
        }
        if wrapped {
            // Every line inside the visible area on both axes (a one-line field that scrolled holds text past its
            // right end), and nothing scrolled up; the inset above the text (raw y below 0) is no scroll.
            let all = p.fits && p.scroll_y < 0.5;
            self.c.check(all, &format!("{tag}: every line shows ({} lines, text {:.1} x {:.1} pt in a {:.1} x {:.1} pt visible area, scroll y {:.1})", p.lines, p.text.2, p.used_h, p.vis.2, p.visible_h, p.scroll_y));
            ok &= all;
        }
        let inside = p.inside_fill();
        self.c.check(inside, &format!("{tag}: the field sits inside its drawn fill (field {:?}, fill {:?})", p.field, p.fill));
        ok &= inside;
        if !ok {
            self.bad += 1;
        }
        self.c.check(composite(&self.dir.join(format!("typing-{tag}.png")), None), &format!("{tag}: rendered at real size"));
        self.c.check(composite(&self.dir.join(format!("typing-{tag}-zoom.png")), Some(4.0)), &format!("{tag}: the composer at 2x"));
        p
    }
}

/// `heimdall-ui-demo --typing <dir>`. Returns the failed checks.
pub(crate) fn render(dir: &Path) -> Vec<String> {
    // Lab only, opt-in: the TextKit 2 no-downgrade probe instead of this sweep (`render_textkit2`). Unset, empty or 0
    // runs the sweep below exactly as before.
    match std::env::var(TK2_ENV).as_deref() {
        Ok("1") => return render_textkit2(dir),
        Ok("0") | Ok("") | Err(std::env::VarError::NotPresent) => {}
        Ok(other) => {
            let msg = format!("{TK2_ENV}={other:?}: only 1 (the TextKit 2 probe) or 0 (the default typing sweep)");
            eprintln!("{msg}");
            return vec![msg];
        }
        Err(e) => {
            let msg = format!("{TK2_ENV}: {e}");
            eprintln!("{msg}");
            return vec![msg];
        }
    }
    let mtm = MainThreadMarker::new().expect("the typing sweep runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    std::fs::create_dir_all(dir).ok();
    super::set_sink(Box::new(|_| {}));
    super::install_offscreen(mtm);
    let mut r = Run { c: Checks::new(), dir, probes: String::new(), n: 0, bad: 0, keys: Keys::default() };
    let reduce = super::paint::reduce_motion();
    if super::paint::lab_reduce_motion_forced() {
        r.c.note("Reduce Motion is on: SYNTHETIC (HEIMDALL_LAB_REDUCE_MOTION=1, this process only; the system setting is not read)");
    } else {
        r.c.note(&format!("Reduce Motion is {} on this Mac (set it in the VM only: README)", if reduce { "on" } else { "off" }));
    }
    let class = || with_host(|h| h.island.class()).unwrap_or(Class::Rest);
    let chat = || crate::mac::shortcuts::run(crate::shortcuts::Shortcut::Chat, mtm);

    // 1. Narrow and idle: ⌃⌘H on an empty conversation, the narrowest composer.
    chat();
    advance(1.0);
    r.c.check(class() == Class::Reply, "⌃⌘H: the conversation is pulled down");
    r.step("narrow-empty-focused", Some(0), true);
    let first = "hi";
    type_keys(first, watch(&mut r.keys, 0));
    r.step("narrow-hi", Some(2), true);
    // 2. Near the right edge: keys until the text meets the field's end (it wraps, or on the baseline it scrolls),
    // then thirty more.
    let words = "can you check why the build on the second mac keeps failing after the update from this morning and tell me whether the old one is still kept as the rollback because I want to try it tonight";
    let mut typed = first.len();
    let mut edge = None;
    for ch in words.chars() {
        let before = typed;
        type_keys(&ch.to_string(), watch(&mut r.keys, before));
        typed += ch.len_utf16();
        let p = probe();
        if edge.is_none() && (p.lines > 1 || p.scroll_x > 0.5) {
            edge = Some(typed);
            break;
        }
    }
    r.c.note(&format!("the text met the field's right end at {edge:?} characters"));
    if let Some(e) = edge {
        set_caret(e - 1);
        set_caret(e);
    }
    r.step("edge-crossed", Some(typed), true);
    let rest: String = words.chars().skip(typed - first.len()).take(30).collect();
    type_keys(&rest, watch(&mut r.keys, typed));
    typed += rest.encode_utf16().count();
    r.step("edge-plus-30", Some(typed), true);
    // 3. A long message: two to three lines.
    let more: String = words.chars().skip(typed - first.len()).collect();
    type_keys(&more, watch(&mut r.keys, typed));
    typed += more.encode_utf16().count();
    r.step("long-wrapped", Some(typed), true);
    // 4. Caret edits: into the middle, insert, delete; then home and end.
    let mid = typed / 2;
    set_caret(mid);
    r.step("caret-middle", Some(mid), true);
    type_keys("XYZ", watch(&mut r.keys, mid));
    r.step("caret-middle-inserted", Some(mid + 3), true);
    delete_backward(2);
    typed += 1;
    r.step("caret-middle-deleted", Some(mid + 1), true);
    set_caret(0);
    r.step("caret-home", Some(0), true);
    set_caret(typed);
    r.step("caret-end", Some(typed), true);
    // 5. Busy: the turn works while he types (the dots row moves the composer down); then idle again.
    super::apply(Event::Sent);
    super::apply(Event::Activity(Some(crate::island::Activity::Thinking)));
    for _ in 0..30 {
        advance(FRAME);
    }
    r.step("busy-thinking", Some(typed), true);
    type_keys(" ok", watch(&mut r.keys, typed));
    typed += 3;
    r.step("busy-typed", Some(typed), true);
    super::apply(Event::Activity(None));
    advance(1.0);
    r.step("idle-again", Some(typed), true);
    // 6. Wide: a long spoken reply widens the pull-down while he types (the width animates under the caret).
    super::apply(Event::Speaking(true));
    super::apply(Event::SpokenText(Some("Kuba pushed the audio fix an hour ago, the second Mac failed on its signing step, and I kept the old build as the rollback until tomorrow night.".into())));
    let mut moved = 0;
    for k in 0..60 {
        if k % 4 == 0 {
            type_keys("a", watch(&mut r.keys, typed));
            typed += 1;
            moved += 1;
        } else {
            advance(FRAME);
        }
    }
    super::apply(Event::Speaking(false));
    advance(1.0);
    r.c.note(&format!("{moved} keys typed while the reply widened the pull-down"));
    r.step("widened-while-typing", Some(typed), true);
    // 7. Multiple jobs: the jobs table arrives as a note while he types.
    super::notice(crate::island::object::gallery::jobs_note());
    for _ in 0..40 {
        advance(FRAME);
    }
    r.step("jobs-note-arrived", Some(typed), true);
    // 8. A question docks above the composer while he types.
    let mut ask = crate::agent_notice::AgentNotice::line("typing-q", "Push the fix to main?", crate::agent_notice::NoticeKind::Info);
    // Its expiry is a wall time in ms: far ahead, so the card docks open (600_000, the gallery's clock, is long past
    // on the real clock: the card docked already expired, with Dismiss, and stayed after the pull-up).
    ask.action = Some(crate::agent_notice::NoticeAction::single("typing-q", "Push the fix to main?", &["Yes", "No"], u64::MAX / 4));
    super::apply(Event::Notice { notice: ask, body: None });
    for _ in 0..40 {
        advance(FRAME);
    }
    r.step("question-docked", Some(typed), true);
    // The agent clears it (as `checks::question_lip` closes its card): at rest after the pull-up the notch shows the
    // last reply again, so the tap in step 12 has its notch target.
    super::apply(Event::NoticeClear("typing-q".into()));
    advance(1.0);
    // 9. A burst: eighty characters between two frames, then a paste with line breaks.
    let b = " and also the second one that failed yesterday at night when the fans spun up";
    burst(b);
    typed += b.encode_utf16().count();
    r.step("burst", Some(typed), false);
    clear();
    let pasted = "first line of the paste\nsecond line\nthird line";
    burst(pasted);
    typed = pasted.encode_utf16().count();
    r.step("paste-multiline", Some(typed), true);
    // 10. Past the shown lines: the text scrolls inside the field and the caret stays in view.
    clear();
    let long = words.repeat(3);
    burst(&long);
    typed = long.encode_utf16().count();
    r.step("overflow", Some(typed), false);
    set_caret(0);
    r.step("overflow-home", Some(0), false);
    set_caret(typed);
    // 11. Collapse and expand: ⌃⌘H pulls it up with the text kept; ⌃⌘H again brings it back with the keyboard.
    chat();
    advance(1.0);
    r.c.check(class() != Class::Reply, "⌃⌘H while typing pulls the conversation up");
    r.c.check(composite(&dir.join(format!("typing-{:02}-collapsed.png", r.n + 1)), None), "collapsed, rendered");
    chat();
    advance(1.0);
    let back = probe();
    r.c.check(back.len == typed, &format!("expanded again: the text was kept ({} of {typed})", back.len));
    // The same draft comes back with the caret where it was pulled up (its end, nothing selected), not AppKit's
    // select-all of the whole draft.
    let sel = composer().as_deref().and_then(editor).map(|tv| tv.selectedRange());
    r.c.check(
        sel.is_some_and(|s| s.location == typed && s.length == 0),
        &format!("expanded again: the caret is back where it was, nothing selected ({:?} of {typed})", sel.map(|s| (s.location, s.length))),
    );
    r.step("expanded-again", None, false);
    // 12. Focus by a tap: pulled up, opened by a tap on the notch (no keyboard), the field shows its text.
    chat();
    advance(1.0);
    let control = with_host(|h| h.panels().1).expect("host");
    r.c.check(super::checks::tap(&control, &Target::Token(Token::Reply)), "the notch opens the conversation by a tap");
    advance(1.0);
    let tapped = probe();
    r.c.check(tapped.placed && !tapped.editing, &format!("opened by a tap: the field is placed without the keyboard (editing {})", tapped.editing));
    r.c.check(composite(&dir.join(format!("typing-{:02}-tap-unfocused.png", r.n + 1)), None), "opened by a tap, rendered");
    r.c.check(super::checks::tap(&control, &Target::ReplyBand), "its band pulls it up");
    advance(1.0);
    // 13. A long persona name: its placeholder in the narrowest composer, then typing under it.
    let lines = vec![];
    super::apply(Event::Persona(Some(crate::island::persona::PersonaView { name: "Alexandra Wójcik-Nowak".into(), accent: crate::island::persona::LOKI_ACCENT, thinking: false, lines })));
    advance(0.5);
    chat();
    advance(1.0);
    clear();
    let empty = r.step("persona-long-name-empty", Some(0), true);
    // Typing sweep 15 Dec (`typing-keys` 213–245): every key of this run is one line, and its fill is the empty
    // draft's one-line fill grown by the lines the text holds, never more. A line report taken before the clear (the
    // overflowing draft at the persona's narrower width) landed on the fourth key and held a five-line, 108 pt fill
    // from the fifth character to the twenty-first.
    let one = empty.fill.map_or(0.0, |f| f.3);
    let persona = "dzień dobry, czy możesz sprawdzić";
    let mut tall: Vec<String> = Vec::new();
    {
        let mut each = watch(&mut r.keys, 0);
        let mut key = 0;
        type_keys(persona, |p| {
            each(p);
            key += 1;
            let grown = (p.lines.clamp(1, usize::from(crate::island::object::COMPOSER_LINES)) - 1) as f64 * crate::island::object::COMPOSER_LINE_H;
            let fill = p.fill.map_or(f64::INFINITY, |f| f.3);
            if p.lines != 1 || fill > one + grown + 1.0 {
                tall.push(format!("key {key}: {} lines, fill {fill:.1} pt", p.lines));
            }
        });
    }
    let fine = one > 0.0 && tall.is_empty();
    r.c.check(fine, &format!("persona-typed: each of the {} keys keeps the one-line field ({:.1} pt fill){}", persona.chars().count(), one, if tall.is_empty() { String::new() } else { format!(": {}", tall.join(", ")) }));
    if !fine {
        r.bad += 1;
    }
    r.step("persona-typed", Some(persona.encode_utf16().count()), true);
    clear();
    chat();
    advance(1.0);
    super::apply(Event::Persona(None));
    advance(1.0);

    let _ = writeln!(r.c.report, "METRIC failing_steps {} lower", r.bad);
    let _ = writeln!(r.c.report, "METRIC failing_key_probes {} of {} lower", r.keys.bad, r.keys.seen);
    let _ = writeln!(r.c.report, "RESULT {}", if r.bad == 0 && r.keys.bad == 0 { "PASS" } else { "FAIL" });
    eprintln!("METRIC failing_steps {} lower\nMETRIC failing_key_probes {} of {} lower", r.bad, r.keys.bad, r.keys.seen);
    std::fs::write(dir.join("typing-checks.txt"), &r.c.report).ok();
    std::fs::write(dir.join("typing-probes.jsonl"), &r.probes).ok();
    std::fs::write(dir.join("typing-keys.jsonl"), &r.keys.log).ok();
    r.c.failed
}

// ---- lab only: TextKit 2 no-downgrade probe (HEIMDALL_LAB_TYPING_TEXTKIT2=1) ----
//
// Round two of `field.rs` (typing steps 17–21) reads and paints the composer's field editor through its TextKit 2 text
// layout manager and calls TextKit 1 only on an editor that has none. The sweep above cannot check that: its `probe`
// asks the editor for its `layoutManager` from step 1 on, which itself switches a TextKit 2 editor to TextKit 1, so
// every step after it measures TextKit 1. This probe never asks for a layout manager or a text container's layout
// manager: it reads the editor's `textLayoutManager` (none means TextKit 1, and then nothing more is read), its
// layout fragments, rendering attributes and text segments. It records whether the editor is on TextKit 2 at every
// step, before and after each render, and every `NSTextViewWillSwitchToNSLayoutManagerNotification` and
// `...DidSwitch...` AppKit posts in the process, with the step it came in. When the composer is not on TextKit 2 as it
// takes the keyboard, the run stops and says it covers nothing (RESULT UNAVAILABLE), never PASS.
//
// Output, next to the sweep's but under its own names: `tk2-checks.txt` (ends with METRIC and RESULT lines),
// `tk2-probes.jsonl` (one line a step), `tk2-keys.jsonl` (one line a typed key), `tk2-progress.log` (one line before
// each action, written at once: after a crash its last line is where it happened), `tk2-NN-step.png` (real size) and
// `tk2-NN-step-zoom.png` (the composer at 2x).

/// The opt-in switch: 1 runs the TextKit 2 probe instead of the typing sweep.
const TK2_ENV: &str = "HEIMDALL_LAB_TYPING_TEXTKIT2";

/// How far (points) a line may reach past the visible area and still count as whole (`field::CUT_SLACK`).
const TK2_SLACK: f64 = 1.0;

thread_local! {
    /// The action under way, for the switch notifications.
    static TK2_STEP: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Every switch-to-TextKit-1 notification seen: what, during which action, which text view.
    static TK2_SWITCHES: std::cell::RefCell<Vec<(String, String, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// One laid-out line of a TextKit 2 editor, in the editor's coordinates; its characters (UTF-16, document offsets).
#[derive(Clone, Debug, Default)]
struct Tk2Line {
    top: f64,
    bottom: f64,
    at: usize,
    len: usize,
    /// The line's own characters (its attributed string at its character range) equal the editor's at `at`.
    same_text: bool,
}

/// What the composer's field editor shows now, read through TextKit 2 only.
#[derive(Clone, Debug, Default)]
struct Tk2Probe {
    editing: bool,
    first_responder: bool,
    /// The editor has a text layout manager: it is on TextKit 2.
    tk2: bool,
    editor_id: usize,
    len: usize,
    caret: usize,
    sel_len: usize,
    vis: (f64, f64, f64, f64),
    origin: (f64, f64),
    scroll_x: f64,
    lines: Vec<Tk2Line>,
    /// The lines' characters cover the text in order with no gap, no line starts inside a surrogate pair and each
    /// line's own characters match the text: the mapping `field::lines_tk2` hides by. Empty when it holds.
    map_issue: String,
    /// The caret's rect: from the text layout manager's selection segment, else from its line fragment.
    caret_rect: Option<(f64, f64, f64, f64)>,
    caret_from: &'static str,
    caret_visible: bool,
    /// Character ranges painted with a clear foreground (the cut lines `field.rs` hides).
    hidden: Vec<(usize, usize)>,
    /// The text is taller than the visible area (by more than the slack).
    overflow: bool,
    /// Lines the visible area cuts (indices), and of those the ones not hidden.
    cut: Vec<usize>,
    cut_shown: Vec<usize>,
    /// Lines wholly inside the visible area that a hidden range touches: visible text drawn clear.
    whole_hidden: Vec<usize>,
    /// The shortest and tallest line.
    pitch: (f64, f64),
}

impl Tk2Probe {
    fn json(&self, step: &str, tk2_after_render: Option<bool>) -> String {
        let lines: Vec<String> = self.lines.iter().map(|l| format!("[{:.2},{:.2},{},{},{}]", l.top, l.bottom, l.at, l.len, l.same_text)).collect();
        let hidden: Vec<String> = self.hidden.iter().map(|(a, b)| format!("[{a},{b}]")).collect();
        format!(
            "{{\"step\":{step:?},\"editing\":{},\"first_responder\":{},\"textkit2\":{},\"textkit2_after_render\":{},\"editor\":\"{:#x}\",\"len\":{},\"caret\":{},\"sel_len\":{},\"vis\":[{:.2},{:.2},{:.2},{:.2}],\"origin\":[{:.2},{:.2}],\"scroll_x\":{:.2},\"caret_rect\":{},\"caret_from\":{:?},\"caret_visible\":{},\"overflow\":{},\"cut\":{:?},\"cut_shown\":{:?},\"whole_hidden\":{:?},\"hidden\":[{}],\"pitch\":[{:.2},{:.2}],\"map_issue\":{:?},\"lines\":[{}]}}",
            self.editing, self.first_responder, self.tk2,
            tk2_after_render.map_or("null".to_string(), |b| b.to_string()),
            self.editor_id, self.len, self.caret, self.sel_len,
            self.vis.0, self.vis.1, self.vis.2, self.vis.3, self.origin.0, self.origin.1, self.scroll_x,
            self.caret_rect.map_or("null".to_string(), |r| format!("[{:.2},{:.2},{:.2},{:.2}]", r.0, r.1, r.2, r.3)),
            self.caret_from, self.caret_visible, self.overflow, self.cut, self.cut_shown, self.whole_hidden,
            hidden.join(","), self.pitch.0, self.pitch.1, self.map_issue, lines.join(","),
        )
    }
}

/// The editor's lines from its layout fragments (laid out if they were not yet), as `field::lines_tk2` reads them, and
/// the caret's x on its line (`caret`, UTF-16) from that line fragment.
fn tk2_lines(tlm: &objc2_app_kit::NSTextLayoutManager, origin: objc2_foundation::NSPoint, units: &[u16], caret: usize) -> (Vec<Tk2Line>, Option<(f64, f64, f64, f64)>) {
    use objc2_app_kit::NSTextElementProvider as _;
    let Some(tcm) = tlm.textContentManager() else { return (Vec::new(), None) };
    let start = tcm.documentRange().location();
    let out = std::cell::RefCell::new(Vec::new());
    let at_caret: std::cell::Cell<Option<(f64, f64, f64, f64)>> = std::cell::Cell::new(None);
    let total = units.len();
    let block = block2::RcBlock::new(|frag: std::ptr::NonNull<objc2_app_kit::NSTextLayoutFragment>| -> objc2::runtime::Bool {
        let frag = unsafe { frag.as_ref() };
        let f = frag.layoutFragmentFrame();
        let at = tcm.offsetFromLocation_toLocation(&start, &frag.rangeInElement().location());
        if at < 0 {
            return objc2::runtime::Bool::YES;
        }
        for line in frag.textLineFragments().iter() {
            let b = line.typographicBounds();
            let r = line.characterRange();
            let doc = at as usize + r.location;
            let own: Vec<u16> = line.attributedString().string().to_string().encode_utf16().collect();
            let same_text = own.get(r.location..r.location + r.length).is_some_and(|o| units.get(doc..doc + r.length) == Some(o));
            let top = f.origin.y + b.origin.y + origin.y;
            let bottom = top + b.size.height;
            if at_caret.get().is_none() && ((caret >= doc && caret < doc + r.length) || (caret == total && doc + r.length == total)) {
                let p = line.locationForCharacterAtIndex((r.location + (caret - doc)) as isize);
                at_caret.set(Some((f.origin.x + b.origin.x + p.x + origin.x, top, 1.0, b.size.height)));
            }
            out.borrow_mut().push(Tk2Line { top, bottom, at: doc, len: r.length, same_text });
        }
        objc2::runtime::Bool::YES
    });
    let _ = tlm.enumerateTextLayoutFragmentsFromLocation_options_usingBlock(
        Some(&*start),
        objc2_app_kit::NSTextLayoutFragmentEnumerationOptions::EnsuresLayout,
        &block,
    );
    drop(block);
    (out.into_inner(), at_caret.get())
}

/// The caret's rect at `at` (UTF-16) from the text layout manager's selection segment for the empty range there.
fn tk2_caret_segment(tlm: &objc2_app_kit::NSTextLayoutManager, at: usize, origin: objc2_foundation::NSPoint) -> Option<(f64, f64, f64, f64)> {
    use objc2::AllocAnyThread as _;
    use objc2_app_kit::NSTextElementProvider as _;
    let tcm = tlm.textContentManager()?;
    let start = tcm.documentRange().location();
    let loc = tcm.locationFromLocation_withOffset(&start, at as isize)?;
    let range = objc2_app_kit::NSTextRange::initWithLocation(objc2_app_kit::NSTextRange::alloc(), &loc);
    let out: std::cell::Cell<Option<(f64, f64, f64, f64)>> = std::cell::Cell::new(None);
    let block = block2::RcBlock::new(
        |_: *mut objc2_app_kit::NSTextRange, r: NSRect, _: f64, _: std::ptr::NonNull<objc2_app_kit::NSTextContainer>| -> objc2::runtime::Bool {
            if out.get().is_none() {
                out.set(Some((r.origin.x + origin.x, r.origin.y + origin.y, r.size.width, r.size.height)));
            }
            objc2::runtime::Bool::NO
        },
    );
    tlm.enumerateTextSegmentsInRange_type_options_usingBlock(
        &range,
        objc2_app_kit::NSTextLayoutManagerSegmentType::Selection,
        objc2_app_kit::NSTextLayoutManagerSegmentOptions::RangeNotRequired,
        &block,
    );
    drop(block);
    out.get().filter(|r| r.3 > 0.0 && r.0.is_finite() && r.1.is_finite())
}

/// The character ranges the text layout manager draws with a clear foreground (rendering attributes only).
fn tk2_hidden(tlm: &objc2_app_kit::NSTextLayoutManager) -> Vec<(usize, usize)> {
    use objc2_app_kit::NSTextElementProvider as _;
    let Some(tcm) = tlm.textContentManager() else { return Vec::new() };
    let start = tcm.documentRange().location();
    let key = unsafe { objc2_app_kit::NSForegroundColorAttributeName };
    let out = std::cell::RefCell::new(Vec::new());
    let block = block2::RcBlock::new(
        |_: std::ptr::NonNull<objc2_app_kit::NSTextLayoutManager>,
         attrs: std::ptr::NonNull<objc2_foundation::NSDictionary<objc2_foundation::NSAttributedStringKey, objc2::runtime::AnyObject>>,
         range: std::ptr::NonNull<objc2_app_kit::NSTextRange>|
         -> objc2::runtime::Bool {
            let value = unsafe { attrs.as_ref() }.objectForKey(key);
            let clear = value.and_then(|v| v.downcast::<objc2_app_kit::NSColor>().ok()).is_some_and(|c| c.alphaComponent() < 0.01);
            if clear {
                let r = unsafe { range.as_ref() };
                let a = tcm.offsetFromLocation_toLocation(&start, &r.location());
                let b = tcm.offsetFromLocation_toLocation(&start, &r.endLocation());
                if a >= 0 && b >= a {
                    out.borrow_mut().push((a as usize, b as usize));
                }
            }
            objc2::runtime::Bool::YES
        },
    );
    tlm.enumerateRenderingAttributesFromLocation_reverse_usingBlock(&start, false, &block);
    drop(block);
    out.into_inner()
}

fn tk2_probe() -> Tk2Probe {
    let mut p = Tk2Probe { caret_from: "none", ..Tk2Probe::default() };
    let Some(field) = composer() else { return p };
    let Some(tv) = editor(&field) else { return p };
    p.editing = true;
    p.editor_id = &*tv as *const NSTextView as usize;
    p.first_responder = field.window().and_then(|w| w.firstResponder()).is_some_and(|r| std::ptr::eq(&*r as *const _ as *const u8, &*tv as *const _ as *const u8));
    let sel = tv.selectedRange();
    p.caret = sel.location;
    p.sel_len = sel.length;
    let units: Vec<u16> = tv.string().to_string().encode_utf16().collect();
    p.len = units.len();
    let vis = tv.visibleRect();
    p.vis = (vis.origin.x, vis.origin.y, vis.size.width, vis.size.height);
    let origin = tv.textContainerOrigin();
    p.origin = (origin.x, origin.y);
    p.scroll_x = (vis.origin.x - origin.x).max(0.0);
    // TextKit 1: nothing more is read (its layout manager is never asked for here).
    let Some(tlm) = tv.textLayoutManager() else { return p };
    p.tk2 = true;
    let (lines, line_caret) = tk2_lines(&tlm, origin, &units, p.caret.min(p.len));
    p.lines = lines;
    // The mapping: in order, no gap, whole surrogate pairs, the same characters.
    if p.len > 0 {
        let mut next = 0;
        for (i, l) in p.lines.iter().enumerate() {
            if l.at != next {
                p.map_issue = format!("line {i} starts at {} where {next} was expected", l.at);
                break;
            }
            if l.at > 0 && l.at < p.len && (0xDC00..=0xDFFF).contains(&units[l.at]) {
                p.map_issue = format!("line {i} starts inside a surrogate pair at {}", l.at);
                break;
            }
            if !l.same_text {
                p.map_issue = format!("line {i} ({}, {}) holds other characters than the text there", l.at, l.len);
                break;
            }
            next = l.at + l.len;
        }
        if p.map_issue.is_empty() && next != p.len {
            p.map_issue = format!("the lines end at {next} of {}", p.len);
        }
    }
    let heights: Vec<f64> = p.lines.iter().map(|l| l.bottom - l.top).collect();
    if !heights.is_empty() {
        p.pitch = (heights.iter().copied().fold(f64::INFINITY, f64::min), heights.iter().copied().fold(0.0, f64::max));
    }
    let eps = 0.75;
    p.caret_rect = tk2_caret_segment(&tlm, p.caret.min(p.len), origin);
    p.caret_from = "segment";
    if p.caret_rect.is_none() {
        p.caret_rect = line_caret;
        p.caret_from = if line_caret.is_some() { "line" } else { "none" };
    }
    if p.len == 0 && p.caret_rect.is_none() {
        p.caret_rect = Some((origin.x, origin.y, 1.0, vis.size.height.min(18.0)));
        p.caret_from = "empty";
    }
    p.caret_visible = p.caret_rect.is_some_and(|(x, y, w, h)| {
        x >= vis.origin.x - eps && x + w.max(1.0) <= vis.origin.x + vis.size.width + eps && y >= vis.origin.y - eps && y + h <= vis.origin.y + vis.size.height + eps
    });
    p.hidden = tk2_hidden(&tlm);
    let (top, bottom) = (vis.origin.y, vis.origin.y + vis.size.height);
    if let (Some(first), Some(last)) = (p.lines.first(), p.lines.last()) {
        p.overflow = last.bottom - first.top > vis.size.height + TK2_SLACK;
    }
    for (i, l) in p.lines.iter().enumerate() {
        let touched = |a: usize, b: usize| p.hidden.iter().any(|&(ha, hb)| ha < b && hb > a);
        let covered = p.hidden.iter().any(|&(ha, hb)| ha <= l.at && hb >= l.at + l.len);
        let whole = l.top >= top - TK2_SLACK && l.bottom <= bottom + TK2_SLACK;
        if whole && l.len > 0 && touched(l.at, l.at + l.len) {
            p.whole_hidden.push(i);
        }
        let cut = p.overflow && l.bottom > top && l.top < bottom && (l.top < top - TK2_SLACK || l.bottom > bottom + TK2_SLACK);
        if cut {
            p.cut.push(i);
            if l.len > 0 && !covered {
                p.cut_shown.push(i);
            }
        }
    }
    p
}

/// Notes the action under way, in `tk2-progress.log` at once and for the switch notifications.
fn tk2_mark(dir: &Path, what: &str) {
    TK2_STEP.with(|s| *s.borrow_mut() = what.to_string());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("tk2-progress.log")) {
        use std::io::Write as _;
        let _ = writeln!(f, "{what}");
    }
}

/// Listens to AppKit's switch of any text view in the process to TextKit 1. Kept for the process (it ends with the run).
fn tk2_watch_switches() {
    let center = objc2_foundation::NSNotificationCenter::defaultCenter();
    let names: [(&'static objc2_foundation::NSString, &'static str); 2] = unsafe {
        [
            (objc2_app_kit::NSTextViewWillSwitchToNSLayoutManagerNotification, "will switch to TextKit 1"),
            (objc2_app_kit::NSTextViewDidSwitchToNSLayoutManagerNotification, "switched to TextKit 1"),
        ]
    };
    for (name, what) in names {
        let block = block2::RcBlock::new(move |note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            let note = unsafe { note.as_ref() };
            let view = note.object().map_or(0, |o| &*o as *const objc2::runtime::AnyObject as usize);
            let step = TK2_STEP.with(|s| s.borrow().clone());
            eprintln!("      TextKit: a text view {view:#x} {what} during {step:?}");
            TK2_SWITCHES.with(|s| s.borrow_mut().push((what.to_string(), step, view)));
        });
        let token = unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) };
        std::mem::forget(token);
    }
}

struct Tk2Run<'a> {
    c: Checks,
    dir: &'a Path,
    probes: String,
    keys: String,
    n: usize,
    /// Steps with a failed check, and typed keys with one.
    bad: usize,
    keys_bad: usize,
    keys_seen: usize,
}

impl Tk2Run<'_> {
    /// Probes, judges and renders one step. `caret`: where the caret must be; `shows`: the caret must be in view.
    fn step(&mut self, name: &str, caret: Option<usize>, shows: bool) -> Tk2Probe {
        self.n += 1;
        let tag = format!("{:02}-{name}", self.n);
        tk2_mark(self.dir, &format!("{tag}: probe"));
        let p = tk2_probe();
        let mut ok = p.editing && p.first_responder;
        self.c.check(ok, &format!("{tag}: the composer has the keyboard (editing {}, first responder {})", p.editing, p.first_responder));
        self.c.check(p.tk2, &format!("{tag}: the field editor is still on TextKit 2 (text layout manager {})", if p.tk2 { "present" } else { "gone: TextKit 1" }));
        ok &= p.tk2;
        if p.tk2 {
            let mapped = p.map_issue.is_empty();
            self.c.check(mapped, &format!("{tag}: the {} lines cover the {} UTF-16 units in order, whole pairs, same characters{}", p.lines.len(), p.len, if mapped { String::new() } else { format!(": {}", p.map_issue) }));
            let still = p.scroll_x < 0.5;
            self.c.check(still, &format!("{tag}: no sideways scroll ({:.1} pt)", p.scroll_x));
            if shows {
                self.c.check(p.caret_visible, &format!("{tag}: the caret is in view (caret {} of {}, rect {:?} from {}, visible {:?})", p.caret, p.len, p.caret_rect, p.caret_from, p.vis));
                ok &= p.caret_visible;
            }
            self.c.check(p.whole_hidden.is_empty(), &format!("{tag}: no whole visible line is drawn clear (lines {:?}; hidden {:?})", p.whole_hidden, p.hidden));
            if p.overflow {
                self.c.check(p.cut_shown.is_empty(), &format!("{tag}: every line the field cuts is hidden (cut {:?}, not hidden {:?})", p.cut, p.cut_shown));
                ok &= p.cut_shown.is_empty();
            } else {
                self.c.check(p.hidden.is_empty(), &format!("{tag}: the text fits and nothing is hidden (hidden {:?})", p.hidden));
                ok &= p.hidden.is_empty();
            }
            ok &= mapped && still && p.whole_hidden.is_empty();
        }
        if let Some(want) = caret {
            let at = p.caret == want && p.sel_len == 0;
            self.c.check(at, &format!("{tag}: the caret is where the edit put it ({} = {want}, {} selected)", p.caret, p.sel_len));
            ok &= at;
        }
        tk2_mark(self.dir, &format!("{tag}: render"));
        self.c.check(composite(&self.dir.join(format!("tk2-{tag}.png")), None), &format!("{tag}: rendered at real size"));
        self.c.check(composite(&self.dir.join(format!("tk2-{tag}-zoom.png")), Some(4.0)), &format!("{tag}: the composer at 2x"));
        let after = composer().as_deref().and_then(editor).map(|tv| tv.textLayoutManager().is_some());
        if p.tk2 {
            self.c.check(after == Some(true), &format!("{tag}: still TextKit 2 after the renders ({after:?})"));
            ok &= after == Some(true);
        }
        if !ok {
            self.bad += 1;
        }
        let _ = writeln!(self.probes, "{}", p.json(&tag, after));
        p
    }

    /// Types `text` one character a frame through the field editor; each key: still TextKit 2, the caret one character
    /// (its UTF-16 length) further and in view.
    fn type_keys(&mut self, text: &str, from: usize) -> usize {
        let mut want = from;
        for ch in text.chars() {
            tk2_mark(self.dir, &format!("key U+{:04X}", ch as u32));
            if let Some(tv) = composer().as_deref().and_then(editor) {
                let s = super::super::util::ns(&ch.to_string());
                unsafe { let _: () = objc2::msg_send![&*tv, insertText: &*s]; }
            }
            spin(0.0);
            advance(FRAME);
            want += ch.len_utf16();
            self.keys_seen += 1;
            let p = tk2_probe();
            let bad = !p.tk2 || p.caret != want || !p.caret_visible || p.scroll_x >= 0.5 || !p.whole_hidden.is_empty();
            if bad {
                self.keys_bad += 1;
            }
            // The key by its code point: `{:?}` escapes a ZWJ or a combining mark as `\u{..}`, which is no JSON.
            let _ = writeln!(self.keys, "{}", p.json(&format!("key-{}-U+{:04X}-want-{want}{}", self.keys_seen, ch as u32, if bad { "-bad" } else { "" }), None));
        }
        want
    }
}

/// Sends an editing command (`moveToBeginningOfDocument:` and the like) to the composer's field editor as a key
/// binding does (`doCommandBySelector:`, through its delegate first), then a frame.
fn tk2_command(sel: objc2::runtime::Sel) {
    if let Some(tv) = composer().as_deref().and_then(editor) {
        unsafe { let _: () = objc2::msg_send![&*tv, doCommandBySelector: sel]; }
    }
    spin(0.0);
    advance(FRAME);
}

/// Every switch to TextKit 1 AppKit posted so far.
fn tk2_switches() -> Vec<(String, String, usize)> {
    TK2_SWITCHES.with(|s| s.borrow().clone())
}

/// Writes the run's report, probes and keys, ending with its METRIC and RESULT lines.
fn tk2_finish(r: &mut Tk2Run<'_>, result: &str) {
    let seen = tk2_switches();
    if seen.is_empty() {
        r.c.note("AppKit posted no switch to TextKit 1 for any text view in this process");
    }
    for (what, step, view) in &seen {
        r.c.note(&format!("AppKit: text view {view:#x} {what} during {step:?}"));
    }
    let _ = writeln!(r.c.report, "METRIC failing_steps {} lower", r.bad);
    let _ = writeln!(r.c.report, "METRIC failing_key_probes {} of {} lower", r.keys_bad, r.keys_seen);
    let _ = writeln!(r.c.report, "METRIC textkit1_switches {} lower", seen.len());
    let _ = writeln!(r.c.report, "RESULT {result}");
    eprintln!("METRIC failing_steps {} lower\nMETRIC failing_key_probes {} of {} lower\nMETRIC textkit1_switches {} lower\nRESULT {result}", r.bad, r.keys_bad, r.keys_seen, seen.len());
    std::fs::write(r.dir.join("tk2-checks.txt"), &r.c.report).ok();
    std::fs::write(r.dir.join("tk2-probes.jsonl"), &r.probes).ok();
    std::fs::write(r.dir.join("tk2-keys.jsonl"), &r.keys).ok();
    tk2_mark(r.dir, &format!("done: RESULT {result}"));
}

/// `HEIMDALL_LAB_TYPING_TEXTKIT2=1 heimdall-ui-demo --typing <dir>`. Returns the failed checks; a run that never saw
/// TextKit 2 fails with RESULT UNAVAILABLE.
fn render_textkit2(dir: &Path) -> Vec<String> {
    let mtm = MainThreadMarker::new().expect("the TextKit 2 probe runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    std::fs::create_dir_all(dir).ok();
    std::fs::write(dir.join("tk2-progress.log"), "").ok();
    // Listening before anything is built: a switch while the composer is readied at install is seen too.
    tk2_mark(dir, "install");
    tk2_watch_switches();
    super::set_sink(Box::new(|_| {}));
    super::install_offscreen(mtm);
    let mut r = Tk2Run { c: Checks::new(), dir, probes: String::new(), keys: String::new(), n: 0, bad: 0, keys_bad: 0, keys_seen: 0 };
    r.c.note(&format!("TextKit 2 probe ({TK2_ENV}=1): the field editor's layout manager is never asked for"));
    if super::paint::lab_reduce_motion_forced() {
        r.c.note("Reduce Motion is on: SYNTHETIC (HEIMDALL_LAB_REDUCE_MOTION=1, this process only)");
    }
    let chat = || crate::mac::shortcuts::run(crate::shortcuts::Shortcut::Chat, mtm);
    let switches = tk2_switches;
    let finish = tk2_finish;

    // 1. ⌃⌘H: the composer takes the keyboard. Its editor must be on TextKit 2 now, or this run covers nothing.
    tk2_mark(dir, "focus");
    chat();
    advance(1.0);
    let at_focus = tk2_probe();
    let first = at_focus.editor_id;
    r.c.note(&format!("before: as the composer took the keyboard its field editor {:#x} was on TextKit {}", first, if at_focus.tk2 { 2 } else { 1 }));
    if !at_focus.editing || !at_focus.tk2 {
        let why = if at_focus.editing {
            format!("TextKit 2 unavailable: the composer's field editor was on TextKit 1 as it took the keyboard (switches before: {:?}); this run covers no TextKit 2 path", switches())
        } else {
            "the composer did not take the keyboard: no field editor to probe; this run covers nothing".to_string()
        };
        r.c.check(false, &why);
        let _ = writeln!(r.probes, "{}", at_focus.json("00-focus", None));
        finish(&mut r, "UNAVAILABLE");
        return r.c.failed;
    }
    r.step("focused-empty", Some(0), true);

    // 2. Plain ASCII: one line, then two or three wrapped lines. The field editor's own line pitch is 19.00 pt on
    // TextKit 2 as on TextKit 1: the untouched build and the fixed one both measured 19.00 pt on every one of three
    // wrapped lines, with no switch to TextKit 1 (bugnotes15/notch/climb-tk2base, climb-tk2). So the check holds the
    // native 19 pt line itself, not the island's composer slot step (`COMPOSER_LINE_H`), which is a layout figure
    // of the model and not what the text view lays out. Each wrapped line matches the single line too.
    const NATIVE_LINE_H: f64 = 19.0;
    const PITCH_TOL: f64 = 0.05;
    let mut typed = r.type_keys("hi", 0);
    let one = r.step("ascii-hi", Some(typed), true);
    let words = "can you check why the build on the second mac keeps failing after the update from this morning and tell me";
    typed = r.type_keys(&format!(" {words}"), typed);
    let p = r.step("ascii-wrapped", Some(typed), true);
    let single = one.lines.first().map(|l| l.bottom - l.top);
    let single_ok = one.lines.len() == 1 && single.is_some_and(|h| (h - NATIVE_LINE_H).abs() <= PITCH_TOL);
    let stacked = p.lines.windows(2).all(|w| (w[1].top - w[0].top - NATIVE_LINE_H).abs() <= PITCH_TOL);
    let even = single_ok
        && p.lines.len() >= 2
        && stacked
        && p.lines.iter().all(|l| (l.bottom - l.top - NATIVE_LINE_H).abs() <= PITCH_TOL && single.is_some_and(|h| (l.bottom - l.top - h).abs() <= PITCH_TOL));
    r.c.check(even, &format!(
        "ascii-wrapped: every one of its {} lines is the native {NATIVE_LINE_H} pt line, stacked {NATIVE_LINE_H} pt apart, as the single line is (single {:?}, shortest {:.2}, tallest {:.2}, tops {:?})",
        p.lines.len(), single, p.pitch.0, p.pitch.1, p.lines.iter().map(|l| l.top).collect::<Vec<_>>()
    ));
    if !even {
        r.bad += 1;
    }

    // 3. Mixed UTF-16, a key a frame: Polish letters, an emoji (a surrogate pair), a ZWJ family, a decomposed accent,
    // CJK, a symbol. Then Delete over the last emoji takes its whole pair.
    clear();
    typed = r.type_keys("zażółć gęślą 😀 👩‍👩‍👧 cafe\u{301} 漢字かな ✓ 😀", 0);
    r.step("mixed-utf16", Some(typed), true);
    tk2_mark(dir, "delete the last emoji");
    delete_backward(1);
    typed -= 2;
    let after = r.step("mixed-utf16-deleted-emoji", Some(typed), true);
    let whole = !after.lines.is_empty() && composer().is_some_and(|f| f.stringValue().to_string().ends_with("✓ "));
    r.c.check(whole, "mixed-utf16: Delete took the whole emoji (the text ends with \"✓ \")");
    if !whole {
        r.bad += 1;
    }

    // 4. Several paragraphs at once (a paste), an empty one among them.
    clear();
    let paste = "first paragraph with ąę and 😀\nsecond one, a little longer so that it wraps onto a second line here\n\nfourth after an empty one 漢字";
    tk2_mark(dir, "paste paragraphs");
    burst(paste);
    let paras = paste.encode_utf16().count();
    r.step("paragraphs", Some(paras), true);

    // 5. Past the shown lines: mixed text in paragraphs, ten lines and more. At the end the cut top line is hidden.
    clear();
    let long = format!("{words} zażółć 😀 👩‍👩‍👧 漢字\n{words} {words}\ncafe\u{301} ✓ {words} {words} 😀");
    tk2_mark(dir, "overflow");
    burst(&long);
    let len = long.encode_utf16().count();
    r.step("overflow-end", Some(len), true);

    // 6. ⌘↑ / ⌘↓ (moveToBeginningOfDocument: / moveToEndOfDocument:), and ⌘← / ⌘→ on a line in the middle.
    tk2_mark(dir, "moveToBeginningOfDocument:");
    tk2_command(objc2::sel!(moveToBeginningOfDocument:));
    let top = r.step("document-home", Some(0), true);
    tk2_mark(dir, "moveToEndOfDocument:");
    tk2_command(objc2::sel!(moveToEndOfDocument:));
    r.step("document-end", Some(len), true);
    tk2_mark(dir, "moveToBeginningOfDocument: again");
    tk2_command(objc2::sel!(moveToBeginningOfDocument:));
    if let Some(line) = top.lines.get(1).cloned().filter(|l| l.len > 2) {
        let mut mid = line.at + line.len / 2;
        let units: Vec<u16> = composer().map(|f| f.stringValue().to_string().encode_utf16().collect()).unwrap_or_default();
        if units.get(mid).is_some_and(|u| (0xDC00..=0xDFFF).contains(u)) {
            mid -= 1;
        }
        set_caret(mid);
        tk2_mark(dir, "moveToBeginningOfLine:");
        tk2_command(objc2::sel!(moveToBeginningOfLine:));
        r.step("line-home", Some(line.at), true);
        tk2_mark(dir, "moveToEndOfLine:");
        tk2_command(objc2::sel!(moveToEndOfLine:));
        let p = r.step("line-end", None, true);
        let inside = p.caret > line.at && p.caret <= line.at + line.len;
        r.c.check(inside, &format!("line-end: the caret is at its line's end ({} in {}..={})", p.caret, line.at, line.at + line.len));
        if !inside {
            r.bad += 1;
        }
    } else {
        r.c.check(false, &format!("document-home: no second line to move along ({} lines): line home and end not covered", top.lines.len()));
    }

    // 7. The Home and End keys (scrollToBeginningOfDocument: / scrollToEndOfDocument:): the view scrolls, the caret
    // stays where it was (not in view at Home); the lines cut at the new place are hidden.
    tk2_mark(dir, "moveToEndOfDocument: before the Home key");
    tk2_command(objc2::sel!(moveToEndOfDocument:));
    tk2_mark(dir, "scrollToBeginningOfDocument:");
    tk2_command(objc2::sel!(scrollToBeginningOfDocument:));
    r.step("home-key-scroll", Some(len), false);
    tk2_mark(dir, "scrollToEndOfDocument:");
    tk2_command(objc2::sel!(scrollToEndOfDocument:));
    r.step("end-key-scroll", Some(len), true);

    // 8. Keys at the end of the overflowing draft, an emoji among them.
    let more = r.type_keys(" ok 😀", len);
    r.step("overflow-typed", Some(more), true);

    // 9. Collapse and expand with ⌃⌘H: the editor gives its hidden lines back as editing ends, the same draft returns
    // with its caret, and the editor is still on TextKit 2.
    let before = composer().as_deref().and_then(editor);
    tk2_mark(dir, "collapse");
    chat();
    advance(1.0);
    if let Some(tv) = &before {
        let tk2 = tv.textLayoutManager();
        r.c.check(tk2.is_some(), &format!("collapsed: the editor that edited the composer is still on TextKit 2 ({})", if tk2.is_some() { "yes" } else { "no" }));
        if let Some(tlm) = tk2 {
            let left = tk2_hidden(&tlm);
            r.c.note(&format!("collapsed: that editor now holds {} UTF-16 units and {} hidden ranges {:?}", tv.string().length(), left.len(), left));
            r.c.check(left.is_empty(), "collapsed: no clear run is left in the shared field editor");
        }
    }
    r.c.check(composite(&dir.join(format!("tk2-{:02}-collapsed.png", r.n + 1)), None), "collapsed, rendered");
    tk2_mark(dir, "expand");
    chat();
    advance(1.0);
    let back = r.step("expanded-again", Some(more), true);
    r.c.check(back.len == more, &format!("expanded again: the draft was kept ({} of {more})", back.len));
    r.c.note(&format!("expanded again: field editor {:#x} (at focus {first:#x})", back.editor_id));

    // 10. Cleared: it fits again and nothing stays hidden.
    tk2_mark(dir, "clear");
    clear();
    let last = r.step("cleared", Some(0), true);
    r.c.note(&format!("after: at the end the composer's field editor {:#x} was on TextKit {}", last.editor_id, if last.tk2 { 2 } else { 1 }));
    tk2_mark(dir, "pull up");
    chat();
    advance(1.0);

    let result = if r.c.failed.is_empty() && r.keys_bad == 0 && switches().is_empty() { "PASS" } else { "FAIL" };
    if !switches().is_empty() {
        r.c.check(false, &format!("AppKit switched {} text view(s) to TextKit 1 during the run", switches().len()));
    }
    if r.keys_bad > 0 {
        r.c.check(false, &format!("{} of {} typed keys failed (tk2-keys.jsonl, \"-bad\")", r.keys_bad, r.keys_seen));
    }
    finish(&mut r, result);
    r.c.failed
}

// ---- end lab only: TextKit 2 no-downgrade probe ----
