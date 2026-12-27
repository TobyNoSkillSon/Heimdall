//! Setup's pages, one builder and one `sync` each, laid out as the prototype's CSS (`lab/setup-wizard/src/index.src.html`):
//! a centred title, then tiles, cards and model cards at most 760 pt wide, 48 pt in from the window's edges. Every
//! number on a page comes from the app's state; the pages only draw it.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing as _, NSAutoresizingMaskOptions as Mask, NSColor, NSControlTextEditingDelegate, NSImage, NSImageView, NSProgressIndicator,
    NSScrollView, NSSegmentSwitchTracking, NSSegmentedControl, NSTextAlignment, NSTextField, NSTextFieldDelegate, NSView,
};
use objc2_foundation::{MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint};

use super::kit::*;
use super::super::util::{ns, rect, FlippedView};
use super::{size_text, tilde, ProviderStatus, CARD, PAGE_H, SIDE, W};
use crate::identity::{Icon, Identity};
use crate::model::*;
use crate::speech_voice::SpeechVoiceState;

/// Where content starts under a 28-pt title (`h1`: 4 pt page padding, 8 pt above, 22 pt below).
pub(super) const CONTENT_Y: f64 = 68.0;
/// Under the 24-pt two-line question (`h1.q`).
const Q_CONTENT_Y: f64 = 84.0;
pub(super) const H1_Y: f64 = 12.0;
pub(super) const TILE: (f64, f64) = (132.0, 96.0);
/// `.row`: card rows; `.row.role` are taller.
const ROW: f64 = 48.0;
const ACT_ROW: f64 = 44.0;
const PERM_ROW: f64 = 64.0;

pub(super) fn left() -> NSTextAlignment { NSTextAlignment::Left }
pub(super) fn right() -> NSTextAlignment { NSTextAlignment::Right }

fn view<T: objc2::Message>(v: &Retained<T>) -> &NSView
where
    T: AsRef<NSView>,
{
    (**v).as_ref()
}

// ---- page frames ----

/// A page: `view` goes in the window; content is laid on `doc` (flipped, the window's width). Scrolling pages scroll
/// when the window is shorter than their content.
pub(super) struct Frame {
    pub view: Retained<NSView>,
    pub doc: Retained<FlippedView>,
    scroll: Option<Retained<NSScrollView>>,
}

impl Frame {
    pub(super) fn scrolling(mtm: MainThreadMarker) -> Self {
        let frame = rect(0.0, 0.0, W, PAGE_H);
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        scroll.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        scroll.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Overlay);
        scroll.contentView().setDrawsBackground(false);
        let doc = FlippedView::new(frame, mtm);
        doc.setAutoresizingMask(Mask::ViewWidthSizable);
        scroll.setDocumentView(Some(&doc));
        scroll.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewHeightSizable);
        let view = Retained::into_super(scroll.clone());
        Self { view, doc, scroll: Some(scroll) }
    }

    pub(super) fn plain(mtm: MainThreadMarker) -> Self {
        let doc = FlippedView::new(rect(0.0, 0.0, W, PAGE_H), mtm);
        doc.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewHeightSizable);
        Self { view: Retained::into_super(doc.clone()), doc, scroll: None }
    }

    /// The part of `doc` on screen now (flipped: y from the top).
    pub(super) fn visible(&self) -> objc2_foundation::NSRect {
        match &self.scroll {
            Some(scroll) => scroll.documentVisibleRect(),
            None => self.doc.bounds(),
        }
    }

    /// Scrolls (no animation) just enough that `doc` down to `bottom` and its padding is on screen.
    pub(super) fn reveal(&self, bottom: f64) {
        let Some(scroll) = &self.scroll else { return };
        let seen = scroll.documentVisibleRect();
        let end = (bottom + 16.0).min(self.doc.frame().size.height);
        if end <= seen.origin.y + seen.size.height + 0.5 { return; }
        let clip = scroll.contentView();
        clip.scrollToPoint(NSPoint::new(seen.origin.x, (end - seen.size.height).max(0.0)));
        scroll.reflectScrolledClipView(&clip);
    }

    /// The scrolled content's height: its last element's bottom and the page's bottom padding.
    pub(super) fn set_height(&self, bottom: f64) {
        if self.scroll.is_none() {
            return;
        }
        let f = self.doc.frame();
        self.doc.setFrame(rect(0.0, 0.0, f.size.width, bottom + 16.0));
    }
}

pub(super) fn centred(child: &NSView, parent: &NSView, y: f64) {
    let w = parent.frame().size.width;
    let f = child.frame();
    child.setFrameOrigin(NSPoint::new(((w - f.size.width) / 2.0).round(), y));
    child.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
    parent.addSubview(child);
}

/// A card's row label (`.row .lbl`).
fn row_label(parent: &NSView, s: &str, y: f64, h: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let font = regular(14.0);
    text(parent, s, &font, &t2(), 16.0, y + ((h - line_height(&font)) / 2.0).round(), 104.0, left(), mtm)
}

pub(super) fn check_image(mtm: MainThreadMarker) -> Retained<NSImageView> {
    image_view(rect(0.0, 0.0, 16.0, 16.0), symbol("checkmark.circle.fill", 14.0, 0.0), Some(&hex(GREEN, 1.0)), mtm)
}

/// A provider's mark as a template image: its bundled logo, else the SF Symbol.
pub(super) fn mark_image(mark: &str, size: f64) -> Option<Retained<NSImage>> {
    super::super::menu::provider_image(mark).or_else(|| symbol(mark, size, 0.0))
}

/// Official T3 Code app icon: prefers the installed app on disk, else the bundled 64px @2x icon so T3 Code
/// always renders its real mark in every state (found, missing, installing, demo).
pub(super) fn t3_app_icon(found: Option<&T3App>) -> Option<Retained<NSImage>> {
    if let Some(app) = found {
        if app.path.exists() {
            return Some(app_icon(&app.path));
        }
    }
    for p in ["/Applications/T3 Code (Beta).app", "/Applications/T3 Code.app"] {
        let path = std::path::Path::new(p);
        if path.exists() {
            return Some(app_icon(path));
        }
    }
    let bytes: &[u8] = include_bytes!("../../../assets/providers/t3code@2x.png");
    let data = objc2_foundation::NSData::with_bytes(bytes);
    let image = NSImage::initWithData(NSImage::alloc(), &data)?;
    image.setSize(objc2_foundation::NSSize::new(26.0, 26.0));
    Some(image)
}

/// Real product source asset for each Agent Setup Prompt row on Welcome (zero colored squircle boxes).
fn prompt_section_image(sec: super::prompt::PromptSection) -> Option<Retained<NSImage>> {
    match sec {
        super::prompt::PromptSection::CoreAndT3 => {
            for p in ["/Applications/T3 Code (Beta).app", "/Applications/T3 Code.app"] {
                let path = std::path::Path::new(p);
                if path.exists() {
                    return Some(app_icon(path));
                }
            }
            None
        }
        super::prompt::PromptSection::LocalGlimmerSplash => mark_image("muse", 22.0),
        _ => None,
    }
}

/// Human-readable language name for Level 1 of the Language -> Speaker Voice picker.
pub(crate) fn voice_lang_name(code: &str) -> &'static str {
    match code {
        "EN" => "English",
        "FR" => "French",
        "DE" => "German",
        "ES" => "Spanish",
        "IT" => "Italian",
        "PT" => "Portuguese",
        "RU" => "Russian",
        "AR" => "Arabic",
        "ZH" => "Chinese",
        "JA" => "Japanese",
        "KO" => "Korean",
        "HI" => "Hindi",
        "CS" => "Czech",
        "UK" => "Ukrainian",
        "FA" => "Persian",
        "TR" => "Turkish",
        "ID" => "Indonesian",
        "PL" => "Polish",
        "NL" => "Dutch",
        "VI" => "Vietnamese",
        "YUE" => "Cantonese",
        "SV" => "Swedish",
        "UR" => "Urdu",
        "TH" => "Thai",
        "BN" => "Bengali",
        _ => "Other",
    }
}

/// Crisp native country/language flag for a language code.
pub(crate) fn voice_lang_flag(code: &str) -> &'static str {
    match code {
        "EN" => "\u{1F1FA}\u{1F1F8}",
        "FR" => "\u{1F1EB}\u{1F1F7}",
        "DE" => "\u{1F1E9}\u{1F1EA}",
        "ES" => "\u{1F1EA}\u{1F1F8}",
        "IT" => "\u{1F1EE}\u{1F1F9}",
        "PT" => "\u{1F1E7}\u{1F1F7}",
        "RU" => "\u{1F1F7}\u{1F1FA}",
        "AR" => "\u{1F1F8}\u{1F1E6}",
        "ZH" => "\u{1F1E8}\u{1F1F3}",
        "JA" => "\u{1F1EF}\u{1F1F5}",
        "KO" => "\u{1F1F0}\u{1F1F7}",
        "HI" => "\u{1F1EE}\u{1F1F3}",
        "CS" => "\u{1F1E8}\u{1F1FF}",
        "UK" => "\u{1F1FA}\u{1F1E6}",
        "FA" => "\u{1F1EE}\u{1F1F7}",
        "TR" => "\u{1F1F9}\u{1F1F7}",
        "ID" => "\u{1F1EE}\u{1F1E9}",
        "PL" => "\u{1F1F5}\u{1F1F1}",
        "NL" => "\u{1F1F3}\u{1F1F1}",
        "VI" => "\u{1F1FB}\u{1F1F3}",
        "YUE" => "\u{1F1ED}\u{1F1F0}",
        "SV" => "\u{1F1F8}\u{1F1EA}",
        "UR" => "\u{1F1F5}\u{1F1F0}",
        "TH" => "\u{1F1F9}\u{1F1ED}",
        "BN" => "\u{1F1E7}\u{1F1E9}",
        _ => "\u{1F310}",
    }
}

/// Extracts a concise timbre/accent subtitle for Level 2 speaker tiles (e.g. "warm female", "UK · crisp male").
fn voice_timbre(preset: &crate::speech_voice::VoicePreset) -> Option<String> {
    let d = preset.desc.trim();
    if d.is_empty() || d == preset.name {
        return None;
    }
    if let Some((_, right)) = d.split_once('\u{b7}') {
        let s = right.trim();
        if !s.is_empty() {
            return Some(s.to_string());
        }
    }
    if let Some((_, right)) = d.split_once('\u{2014}') {
        let s = right.split('\u{b7}').next().unwrap_or(right).trim();
        if !s.is_empty() {
            return Some(s.to_string());
        }
    }
    let phrase = d.split_once(',').map_or(d, |(first, _)| first.trim());
    if phrase.chars().count() <= 24 {
        return Some(phrase.to_string());
    }
    let head: String = phrase.chars().take(23).collect();
    let words = head.rsplit_once(char::is_whitespace).map_or(head.as_str(), |(words, _)| words);
    Some(format!("{}…", words.trim_end()))
}

/// Languages exclusive to Pokka Full (10 languages beyond Pokka Mini's 15).
pub(crate) fn is_full_only_lang(code: Option<&str>) -> bool {
    matches!(code, Some("TR" | "ID" | "PL" | "NL" | "VI" | "YUE" | "SV" | "UR" | "TH" | "BN"))
}

/// Crisp native country/language flag for a voice preset (replaces rainbow initial circles).
fn voice_flag(preset: &crate::speech_voice::VoicePreset, lang: Option<&str>) -> &'static str {
    let desc = preset.desc.to_ascii_lowercase();
    match lang.unwrap_or("EN") {
        "EN" if preset.group.starts_with("UK ") || desc.contains("uk") || desc.contains("british") => "\u{1F1EC}\u{1F1E7}",
        "EN" => "\u{1F1FA}\u{1F1F8}",
        "FR" => "\u{1F1EB}\u{1F1F7}",
        "DE" => "\u{1F1E9}\u{1F1EA}",
        "ES" => "\u{1F1EA}\u{1F1F8}",
        "IT" => "\u{1F1EE}\u{1F1F9}",
        "PT" => "\u{1F1E7}\u{1F1F7}",
        "RU" => "\u{1F1F7}\u{1F1FA}",
        "AR" => "\u{1F1F8}\u{1F1E6}",
        "ZH" => "\u{1F1E8}\u{1F1F3}",
        "JA" => "\u{1F1EF}\u{1F1F5}",
        "KO" => "\u{1F1F0}\u{1F1F7}",
        "HI" => "\u{1F1EE}\u{1F1F3}",
        "CS" => "\u{1F1E8}\u{1F1FF}",
        "UK" => "\u{1F1FA}\u{1F1E6}",
        "FA" => "\u{1F1EE}\u{1F1F7}",
        "TR" => "\u{1F1F9}\u{1F1F7}",
        "ID" => "\u{1F1EE}\u{1F1E9}",
        "PL" => "\u{1F1F5}\u{1F1F1}",
        "NL" => "\u{1F1F3}\u{1F1F1}",
        "VI" => "\u{1F1FB}\u{1F1F3}",
        "YUE" => "\u{1F1ED}\u{1F1F0}",
        "SV" => "\u{1F1F8}\u{1F1EA}",
        "UR" => "\u{1F1F5}\u{1F1F0}",
        "TH" => "\u{1F1F9}\u{1F1ED}",
        "BN" => "\u{1F1E7}\u{1F1E9}",
        _ => "\u{1F310}",
    }
}

/// Right-aligned run along a row: each visible view placed from `right` leftwards, `gap` apart, centred on the row.
/// Returns the left edge of the run.
pub(super) fn lay_right(views: &[&NSView], right: f64, h: f64, gap: f64) -> f64 {
    let mut x = right;
    for v in views {
        if v.isHidden() {
            continue;
        }
        let f = v.frame();
        x -= f.size.width;
        v.setFrameOrigin(NSPoint::new(x.round(), ((h - f.size.height) / 2.0).round()));
        v.setAutoresizingMask(Mask::ViewMinXMargin);
        x -= gap;
    }
    x + gap
}

// ---- Welcome ----

pub(super) struct WelcomePage {
    pub frame: Frame,
    pub tile: Retained<AppTile>,
    pub title: Retained<NSTextField>,
    pub prompt_card: Retained<Plate>,
    pub prompt_count: Retained<NSTextField>,
    pub copy_btn: Retained<Pad>,
    pub copy_note: Retained<NSTextField>,
    pub manual_btn: Retained<Pad>,
    pub prompt_rows: Vec<Retained<Pad>>,
}

impl WelcomePage {
    pub(super) fn build(identity: &Identity, target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        // Clean arrival: 76 pt Heimdall mark + calm title + 1 concise line (Toby, 24 Dec 01:51).
        let side = 76.0;
        let top_y = 14.0;

        let tile = AppTile::new(0.0, 0.0, side, (side * 0.23).round(), false, mtm);
        tile.set_accent(Some(BLUE));
        tile.set_icon(&identity.icon);
        let m = tile.margin();
        centred(&tile, doc, top_y - m);

        let title_font = bold(28.0);
        let title_y = top_y + side + 10.0;
        let title = text(doc, "", &title_font, &t1(), 0.0, title_y, W, NSTextAlignment::Center, mtm);
        title.setAutoresizingMask(Mask::ViewWidthSizable);

        let tag_y = title_y + line_height(&title_font) + 4.0;
        let tagline = text(
            doc,
            "Your voice assistant for Mac.",
            &regular(14.5),
            &t2(),
            48.0,
            tag_y,
            W - 96.0,
            NSTextAlignment::Center,
            mtm,
        );
        tagline.setAutoresizingMask(Mask::ViewWidthSizable);

        // BIG HERO RECOMMENDED PATH: "Set up with an AI Agent" (prominent primary card at center).
        let hero_w = 560.0;
        let hero_h = 204.0;
        let hero_y = tag_y + 28.0;
        let hero_card = Plate::new(rect(0.0, 0.0, hero_w, hero_h), 16.0, mtm);
        hero_card.set_selected(true);

        let (rec_pill, _) = pill_view(&hero_card, "Recommended", BLUE, 0.22, &hex(BLUE, 1.0), mtm);
        let pill_w = rec_pill.frame().size.width;
        rec_pill.setFrameOrigin(NSPoint::new(((hero_w - pill_w) / 2.0).round(), 16.0));
        rec_pill.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);

        let hero_title = text(
            &hero_card,
            "Set up with an AI Agent",
            &bold(19.0),
            &t1(),
            24.0,
            44.0,
            hero_w - 48.0,
            NSTextAlignment::Center,
            mtm,
        );
        hero_title.setAutoresizingMask(Mask::ViewWidthSizable);

        let hero_sub = NSTextField::wrappingLabelWithString(
            &ns("Paste one prompt into any coding agent you already use — it checks your Mac, asks a few questions first, and sets up Heimdall."),
            mtm,
        );
        hero_sub.setFont(Some(&regular(13.0)));
        hero_sub.setTextColor(Some(&t2()));
        hero_sub.setAlignment(NSTextAlignment::Center);
        hero_sub.setFrame(rect(34.0, 72.0, hero_w - 68.0, 34.0));
        hero_sub.setAutoresizingMask(Mask::ViewWidthSizable);
        hero_card.addSubview(&hero_sub);

        // Compatible harness marks strip (all 6 real official icons).
        let marks = ["anthropic", "codex", "antigravity", "grok", "opencode", "muse"];
        let mark_step = 32.0;
        let strip_w = marks.len() as f64 * 16.0 + (marks.len() - 1) as f64 * (mark_step - 16.0);
        let strip_x = ((hero_w - strip_w) / 2.0).round();
        for (i, key) in marks.iter().enumerate() {
            let iv = image_view(
                rect(strip_x + i as f64 * mark_step, 112.0, 16.0, 16.0),
                mark_image(key, 16.0),
                Some(&white(0.76)),
                mtm,
            );
            iv.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
            hero_card.addSubview(&iv);
        }

        let copy_btn = Pad::button("Copy Agent Setup Prompt", true, false, 224.0, target, sel!(setupCopyPrompt:), mtm);
        let cw = copy_btn.frame().size.width;
        copy_btn.setFrameOrigin(NSPoint::new(((hero_w - cw) / 2.0).round(), 138.0));
        copy_btn.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
        hero_card.addSubview(&copy_btn);

        let copy_note = text(
            &hero_card,
            "Works with Claude Code, Codex, Antigravity, Grok, OpenCode, or Muse Code",
            &regular(11.5),
            &t3(),
            20.0,
            178.0,
            hero_w - 40.0,
            NSTextAlignment::Center,
            mtm,
        );
        copy_note.setAutoresizingMask(Mask::ViewWidthSizable);

        Band::wrap(doc, &hero_card, hero_y, hero_w, SIDE, mtm);

        // SMALLER, QUIET SECONDARY PATH AT THE BOTTOM: "Set up manually"
        let manual_y = hero_y + hero_h + 22.0;
        let manual_btn = Pad::button("Set up manually", false, true, 148.0, target, sel!(setupNext:), mtm);
        centred(&manual_btn, doc, manual_y);

        // Hidden prompt builder state kept wired for programmatic/agent prompt customization & tests.
        let prompt_card = Plate::card(rect(0.0, 0.0, ACTS, 40.0), mtm);
        prompt_card.setHidden(true);
        let prompt_count = text(&prompt_card, "4 of 4 sections", &medium(12.0), &t2(), 16.0, 10.0, 130.0, left(), mtm);
        let mut prompt_rows = vec![];
        for (i, sec) in super::prompt::PromptSection::ALL.iter().enumerate() {
            let (sym, _) = sec.symbol_and_tint();
            let row = Pad::new(
                rect(4.0, 4.0, ACTS - 8.0, 44.0),
                Look::CheckRow {
                    image: prompt_section_image(*sec),
                    symbol: sym.into(),
                    title: sec.title().into(),
                    summary: sec.summary().into(),
                    checked: true,
                },
                target,
                sel!(setupPromptToggle:),
                i as isize,
                mtm,
            );
            prompt_card.addSubview(&row);
            prompt_rows.push(row);
        }

        let mut bottom = manual_y + 38.0;
        if !cfg!(feature = "public") {
            let pair = unsafe { objc2_app_kit::NSButton::buttonWithTitle_target_action(&ns("Pair iPhone…"), Some(target), Some(sel!(openPhonePairing:)), mtm) };
            pair.setFrame(rect((W - 156.0) / 2.0, bottom + 6.0, 156.0, 30.0));
            pair.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
            doc.addSubview(&pair);
            bottom += 40.0;
        }
        frame.set_height(bottom);
        let page = Self { frame, tile, title, prompt_card, prompt_count, copy_btn, copy_note, manual_btn, prompt_rows };
        page.sync(identity);
        page
    }

    pub(super) fn sync(&self, identity: &Identity) {
        self.tile.set_icon(&identity.icon);
        self.title.setStringValue(&ns(&SetupStep::Welcome.title(&identity.name)));
    }

    pub(super) fn sync_prompt(&self, builder: &super::prompt::PromptBuilder) {
        let count = builder.selected_count();
        self.prompt_count.setStringValue(&ns(&format!("{count} of {} sections", super::prompt::PromptSection::ALL.len())));
        let title = if builder.copied { "Copied \u{2713}" } else { "Copy Agent Setup Prompt" };
        self.copy_btn.retitle(title, 224.0);
        if let Some(parent) = unsafe { self.copy_btn.superview() } {
            let pw = parent.frame().size.width;
            let f = self.copy_btn.frame();
            self.copy_btn.setFrameOrigin(NSPoint::new(((pw - f.size.width) / 2.0).round(), f.origin.y));
        }
        if builder.copied {
            self.copy_note.setStringValue(&ns("Copied \u{2014} paste into Claude Code, Codex, Antigravity, Grok, OpenCode, or Muse Code"));
            self.copy_note.setTextColor(Some(&hex(GREEN, 1.0)));
        } else {
            self.copy_note.setStringValue(&ns("Works with Claude Code, Codex, Antigravity, Grok, OpenCode, or Muse Code"));
            self.copy_note.setTextColor(Some(&t3()));
        }
        for (sec, row) in super::prompt::PromptSection::ALL.iter().zip(&self.prompt_rows) {
            let (sym, _) = sec.symbol_and_tint();
            row.set_look(Look::CheckRow {
                image: prompt_section_image(*sec),
                symbol: sym.into(),
                title: sec.title().into(),
                summary: sec.summary().into(),
                checked: builder.is_checked(*sec),
            });
        }
    }
}

// ---- What should I call you? ----

pub(super) struct NamePage {
    pub frame: Frame,
    pub well: Retained<Plate>,
    pub field: Retained<NSTextField>,
    pub error: Retained<NSTextField>,
}

/// What the name field starts with: the user's name, or nothing while it is the public edition's placeholder "User".
pub(crate) fn user_name_shown(identity: &Identity) -> String {
    if identity.user_name == crate::identity::PUBLIC_USER { String::new() } else { identity.user_name.clone() }
}

impl NamePage {
    pub(super) fn build(identity: &Identity, mtm: MainThreadMarker) -> Self {
        let frame = Frame::plain(mtm);
        // `.page.center`: the title and the field centred, 60 pt of padding under them.
        let group_h = 35.0 + 22.0 + 4.0 + 44.0 + 24.0;
        let group = FlippedView::new(rect(0.0, ((PAGE_H - 60.0 - group_h) / 2.0).round(), W, group_h), mtm);
        group.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewMinYMargin | Mask::ViewMaxYMargin);
        heading(&group, &SetupStep::Name.title(""), 28.0, 0.0, mtm);
        let (well, field) = big_field(&group, rect(((W - 340.0) / 2.0).round(), 61.0, 340.0, 44.0), 20.0, 0.0, "Your name", mtm);
        well.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
        field.setStringValue(&ns(&user_name_shown(identity)));
        let error = text(&group, "", &regular(12.5), &hex(ORANGE, 1.0), 0.0, 61.0 + 44.0 + 8.0, W, NSTextAlignment::Center, mtm);
        error.setAutoresizingMask(Mask::ViewWidthSizable);
        error.setHidden(true);
        frame.doc.addSubview(&group);
        Self { frame, well, field, error }
    }

    pub(super) fn show_error(&self, reason: Option<&str>) {
        self.error.setStringValue(&ns(reason.unwrap_or("")));
        self.error.setHidden(reason.is_none());
    }
}

// ---- Do you have a subscription, or do you want a local model? ----

/// The tiles, in the prototype's order: the subscriptions, then this Mac.
pub(crate) const BRAIN_ORDER: [ProviderChoice; 5] = [ProviderChoice::ChatGpt, ProviderChoice::ClaudeViaT3, ProviderChoice::OpenCodeGo, ProviderChoice::SplashEngine, ProviderChoice::Custom];
/// The provider tiles: a little narrower than the others so five fit the window.
const BRAIN_TILE: (f64, f64) = (124.0, 96.0);

/// This Mac's model and its download: Muse Glimmer 1.5 (sole recommended local model, Toby 22 Dec 10:37).
pub(crate) const THIS_MAC_MODEL: &str = "Muse Glimmer 1.5 (INT4) \u{b7} 256K ctx \u{b7} Splash recommended";

/// A provider tile's name: what the user knows it as.
pub(crate) fn tile_title(choice: ProviderChoice) -> &'static str {
    match choice {
        ProviderChoice::ChatGpt => "Codex",
        ProviderChoice::ClaudeViaT3 => "Claude Code",
        ProviderChoice::OpenCodeGo => "OpenCode Go",
        ProviderChoice::SplashEngine => "This Mac",
        ProviderChoice::Custom => "Custom",
    }
}

/// The card under the chosen tile: (row label, what it shows, the button when there is something to do).
pub(crate) fn brain_rows(choice: ProviderChoice, status: &ProviderStatus) -> Vec<(&'static str, String, Option<&'static str>)> {
    let mut rows = vec![];
    match choice {
        ProviderChoice::ChatGpt | ProviderChoice::OpenCodeGo => {
            let (value, button) = if let Some(problem) = &status.problem {
                (problem.clone(), Some("Sign In Again…"))
            } else if status.ready {
                ("Signed in".to_string(), None)
            } else if status.checking {
                ("Checking…".to_string(), None)
            } else {
                ("Not signed in".to_string(), Some("Sign In…"))
            };
            rows.push(("Account", value, button));
        }
        ProviderChoice::ClaudeViaT3 => {
            // Add installs T3 Code when it is missing and connects it (the click is the consent), then the relay is
            // the agent.
            rows.push(("Plan", "Your Claude Code plan, through T3 Code".into(), (!status.ready).then_some("Add")));
        }
        ProviderChoice::SplashEngine => {
            rows.push(("Engine", "Splash, on this Mac".into(), (!status.ready).then_some("Use This Mac")));
            rows.push(("Model", status.model.clone().unwrap_or_else(|| THIS_MAC_MODEL.into()), None));
        }
        ProviderChoice::Custom => {
            let (value, button) = if let Some(problem) = &status.problem { (problem.clone(), Some("Connect…")) }
                else if status.ready { ("Connected".to_string(), None) } else { ("A server of your own".to_string(), Some("Connect…")) };
            rows.push(("Server", value, button));
        }
    }
    rows
}

pub(super) struct CardRow {
    pub label: Retained<NSTextField>,
    check: Retained<NSImageView>,
    value: Retained<NSTextField>,
    pub button: Retained<Pad>,
}

pub(super) struct BrainPage {
    pub frame: Frame,
    pub tiles: Vec<(ProviderChoice, Retained<Pad>)>,
    pub band: Retained<Band>,
    pub card: Retained<Plate>,
    pub rows: Vec<CardRow>,
    pub local_guide_band: Retained<Band>,
    pub local_copy_btn: Retained<Pad>,
    pub local_copied_note: Retained<NSTextField>,
}

impl BrainPage {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, &SetupStep::Providers.title(""), 24.0, 4.0, mtm);
        // `.tiles`: the Subscription group, 22 pt, the Local group; each captioned under its tiles.
        let (tw, th) = BRAIN_TILE;
        let groups: [(&str, &[ProviderChoice]); 2] = [("Subscription", &BRAIN_ORDER[..3]), ("Your own", &BRAIN_ORDER[3..])];
        let widths: Vec<f64> = groups.iter().map(|(_, g)| g.len() as f64 * tw + (g.len() - 1) as f64 * 10.0).collect();
        let row_w = widths.iter().sum::<f64>() + 22.0;
        let strip = FlippedView::new(rect(0.0, 0.0, row_w, th + 8.0 + 17.0), mtm);
        let mut tiles = vec![];
        let mut x = 0.0;
        for ((caption, group), gw) in groups.iter().zip(&widths) {
            for (i, choice) in group.iter().enumerate() {
                let image = mark_image(choice.mark(), 22.0);
                let tag = ProviderChoice::ALL.iter().position(|c| c == choice).unwrap_or(0) as isize;
                let look = Look::Tile { image, image_side: 26.0, title: tile_title(*choice).into(), caption: None };
                let tile = Pad::new(rect(x + i as f64 * (tw + 10.0), 0.0, tw, th), look, target, sel!(setupProvider:), tag, mtm);
                strip.addSubview(&tile);
                tiles.push((*choice, tile));
            }
            let cap = text(&strip, caption, &regular(12.5), &t3(), x, th + 8.0, *gw, NSTextAlignment::Center, mtm);
            let _ = cap;
            x += gw + 22.0;
        }
        centred(&strip, doc, Q_CONTENT_Y);
        // `.card`, 18 pt under the captions: the chosen provider's rows.
        let card_y = Q_CONTENT_Y + th + 8.0 + 17.0 + 18.0;
        let card = Plate::card(rect(0.0, 0.0, CARD, 8.0 + 2.0 * ROW), mtm);
        let mut rows = vec![];
        for i in 0..2 {
            let y = 4.0 + i as f64 * ROW;
            let label = row_label(&card, "", y, ROW, mtm);
            let check = check_image(mtm);
            check.setFrameOrigin(NSPoint::new(132.0, y + (ROW - 16.0) / 2.0));
            card.addSubview(&check);
            let font = regular(14.0);
            let value = text(&card, "", &font, &t1(), 132.0, y + ((ROW - line_height(&font)) / 2.0).round(), CARD - 132.0 - 150.0, left(), mtm);
            value.setAutoresizingMask(Mask::ViewWidthSizable);
            let button = Pad::button("Sign In…", false, true, 0.0, target, sel!(setupProviderAction:), mtm);
            button.setFrameOrigin(NSPoint::new(CARD - 16.0 - button.frame().size.width, y + (ROW - 28.0) / 2.0));
            button.setAutoresizingMask(Mask::ViewMinXMargin);
            card.addSubview(&button);
            rows.push(CardRow { label, check, value, button });
        }
        let band = Band::wrap(doc, &card, card_y, CARD, SIDE, mtm);
        band.setHidden(true);

        // Helpful Local Model guidance card (Toby, 24 Dec 01:55): recommends Splash / Ollama / LM Studio by Mac RAM
        // + one-click "Copy agent prompt for local model" (2-phase inspect -> confirm -> install).
        let guide_h = 112.0;
        let guide_card = Plate::card(rect(0.0, 0.0, CARD, guide_h), mtm);
        badge_icon(&guide_card, "cpu.fill", BLUE, 14.0, 14.0, 32.0, mtm);
        text(
            &guide_card,
            "Recommended for local models on Mac",
            &semibold(14.0),
            &t1(),
            56.0,
            12.0,
            CARD - 76.0,
            left(),
            mtm,
        );
        let rec_body = NSTextField::wrappingLabelWithString(
            &ns("Inco Splash (32 GB+ RAM), Ollama, or LM Studio \u{2014} let your coding agent inspect your chip & memory first and ask before downloading."),
            mtm,
        );
        rec_body.setFont(Some(&regular(12.5)));
        rec_body.setTextColor(Some(&t2()));
        rec_body.setFrame(rect(56.0, 32.0, CARD - 76.0, 32.0));
        rec_body.setAutoresizingMask(Mask::ViewWidthSizable);
        guide_card.addSubview(&rec_body);

        let local_copy_btn = Pad::button("Copy agent prompt for local model", true, true, 0.0, target, sel!(setupCopyLocalPrompt:), mtm);
        local_copy_btn.setFrameOrigin(NSPoint::new(56.0, 72.0));
        guide_card.addSubview(&local_copy_btn);

        let local_copied_note = text(
            &guide_card,
            "",
            &regular(12.0),
            &hex(GREEN, 1.0),
            56.0 + local_copy_btn.frame().size.width + 12.0,
            78.0,
            CARD - 90.0 - local_copy_btn.frame().size.width,
            left(),
            mtm,
        );
        local_copied_note.setAutoresizingMask(Mask::ViewWidthSizable);
        local_copied_note.setHidden(true);

        let local_guide_band = Band::wrap(doc, &guide_card, card_y + 8.0 + 2.0 * ROW + 12.0, CARD, SIDE, mtm);
        local_guide_band.setHidden(true);

        frame.set_height(card_y + 8.0 + 2.0 * ROW + 12.0 + guide_h + 12.0);
        Self { frame, tiles, band, card, rows, local_guide_band, local_copy_btn, local_copied_note }
    }

    pub(super) fn set_local_copied(&self, copied: bool) {
        if copied {
            self.local_copy_btn.retitle("Copied \u{2713}", 0.0);
            self.local_copy_btn.setFrameOrigin(NSPoint::new(56.0, 72.0));
            self.local_copied_note.setStringValue(&ns("Paste into your agent \u{2014} it checks your Mac before downloading."));
            let x = 56.0 + self.local_copy_btn.frame().size.width + 12.0;
            let f = self.local_copied_note.frame();
            self.local_copied_note.setFrame(rect(x, f.origin.y, (CARD - x - 16.0).max(120.0), f.size.height));
            self.local_copied_note.setHidden(false);
        } else {
            self.local_copy_btn.retitle("Copy agent prompt for local model", 0.0);
            self.local_copy_btn.setFrameOrigin(NSPoint::new(56.0, 72.0));
            self.local_copied_note.setHidden(true);
        }
    }

    pub(super) fn sync(&self, chosen: Option<ProviderChoice>, statuses: &[(ProviderChoice, ProviderStatus)]) {
        let status = |c: ProviderChoice| statuses.iter().find(|(s, _)| *s == c).map(|(_, s)| s.clone()).unwrap_or_default();
        for (choice, tile) in &self.tiles {
            tile.set_selected(Some(*choice) == chosen);
            let s = status(*choice);
            let caption = s.ready.then(|| (match choice { ProviderChoice::SplashEngine => "In use", ProviderChoice::ClaudeViaT3 => "Added", ProviderChoice::Custom => "Connected", _ => "Signed in" }.to_string(), hex(GREEN, 1.0)));
            tile.set_look(Look::Tile { image: mark_image(choice.mark(), 22.0), image_side: 26.0, title: tile_title(*choice).into(), caption });
        }
        let Some(choice) = chosen else {
            self.band.setHidden(true);
            self.local_guide_band.setHidden(true);
            return;
        };
        self.band.setHidden(false);
        let s = status(choice);
        let rows = brain_rows(choice, &s);
        let width = self.band.child_width();
        for (i, row) in self.rows.iter().enumerate() {
            let entry = rows.get(i);
            for v in [view(&row.label), view(&row.value), view(&row.check), view(&row.button)] {
                v.setHidden(entry.is_none());
            }
            let Some((label, value, button)) = entry else { continue };
            row.label.setStringValue(&ns(label));
            row.value.setStringValue(&ns(value));
            // The green check before a value that says it is done.
            let done = s.ready && i == 0;
            row.check.setHidden(!done);
            let vf = row.value.frame();
            let vx = if done { 156.0 } else { 132.0 };
            row.value.setFrame(rect(vx, vf.origin.y, width - vx - 160.0, vf.size.height));
            row.value.setTextColor(Some(&*if s.problem.is_some() && i == 0 { hex(ORANGE, 1.0) } else if s.ready || i > 0 { t1() } else { t2() }));
            match button {
                Some(title) => {
                    row.button.setHidden(false);
                    row.button.retitle(title, 0.0);
                    row.button.setTag(ProviderChoice::ALL.iter().position(|c| *c == choice).unwrap_or(0) as isize);
                    let f = row.button.frame();
                    row.button.setFrameOrigin(NSPoint::new(width - 16.0 - f.size.width, f.origin.y));
                }
                None => row.button.setHidden(true),
            }
        }
        let n = rows.len().max(1) as f64;
        self.card.set_lines((1..rows.len()).map(|i| 4.0 + i as f64 * ROW).collect(), 16.0);
        let band_h = 8.0 + n * ROW;
        self.band.set_height(band_h);
        let show_local_guide = matches!(choice, ProviderChoice::SplashEngine);
        self.local_guide_band.setHidden(!show_local_guide);
        if show_local_guide {
            let gy = self.band.frame().origin.y + band_h + 12.0;
            self.local_guide_band.setFrameOrigin(NSPoint::new(0.0, gy));
        }
    }
}

// ---- How should I listen? ----

/// Parakeet on-disk size in bytes (~603 MB) for unified Listening & Wake package total.
const PARAKEET_BYTES: u64 = 603_000_000;

pub(super) struct ListenPage {
    pub frame: Frame,
    pub total: Retained<NSTextField>,
    pub seg: Retained<NSSegmentedControl>,
    pub ram: Retained<NSTextField>,
    pub disk: Retained<NSTextField>,
}

/// The decider's precisions as the segmented control shows them: smallest first (the app lists them largest first).
pub(crate) fn decider_segments(decider: &DeciderStatus) -> Vec<&DeciderOption> {
    let mut options: Vec<&DeciderOption> = decider.options.iter().collect();
    options.sort_by_key(|o| o.disk_bytes);
    options
}

impl ListenPage {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, "Listening & Wake", 28.0, H1_Y, mtm);
        let sub = text(
            doc,
            "Heimdall listens privately on this Mac \u{2014} audio never leaves your device.",
            &regular(14.0),
            &t2(),
            48.0,
            H1_Y + 38.0,
            W - 96.0,
            NSTextAlignment::Center,
            mtm,
        );
        sub.setAutoresizingMask(Mask::ViewWidthSizable);

        // ONE clean unified package card (Toby, 24 Dec 01:51: replaces awkward Parakeet vs Decider split; Decider V13 ready).
        let card_y = H1_Y + 78.0;
        let card_h = 258.0;
        let card = Plate::new(rect(0.0, 0.0, CARD, card_h), 16.0, mtm);
        card.set_selected(true);

        badge_icon(&card, "waveform", BLUE, 18.0, 18.0, 42.0, mtm);
        text(&card, "On-device Listening & Wake", &bold(16.5), &t1(), 72.0, 18.0, 360.0, left(), mtm);
        text(
            &card,
            "Downloaded together as one automatic package for this Mac.",
            &regular(13.0),
            &t2(),
            72.0,
            40.0,
            430.0,
            left(),
            mtm,
        );
        let total = text(
            &card,
            "2.0 GB",
            &tabular(18.0, unsafe { objc2_app_kit::NSFontWeightSemibold }),
            &NSColor::whiteColor(),
            CARD - 140.0,
            24.0,
            122.0,
            right(),
            mtm,
        );
        total.setAutoresizingMask(Mask::ViewMinXMargin);

        // Two clean included capabilities inside the same unified card (zero competing boxes).
        let r1_y = 84.0;
        badge_icon(&card, "ear.badge.waveform", BLUE, 22.0, r1_y + 8.0, 28.0, mtm);
        text(&card, "Speech recognition", &semibold(14.0), &t1(), 62.0, r1_y + 6.0, 360.0, left(), mtm);
        text(
            &card,
            "Fast, accurate transcription on Apple Silicon (shared with Vella).",
            &regular(12.5),
            &t2(),
            62.0,
            r1_y + 26.0,
            CARD - 84.0,
            left(),
            mtm,
        );

        let r2_y = 142.0;
        badge_icon(&card, "target", GREEN, 22.0, r2_y + 8.0, 28.0, mtm);
        text(&card, "Smart wake detection", &semibold(14.0), &t1(), 62.0, r2_y + 6.0, 360.0, left(), mtm);
        text(
            &card,
            "Knows when you speak to Heimdall vs. background conversation.",
            &regular(12.5),
            &t2(),
            62.0,
            r2_y + 26.0,
            CARD - 84.0,
            left(),
            mtm,
        );

        // Subtle, unobtrusive precision footer inside the unified card (automatic by default; keeps full test/settings compatibility).
        let foot_y = 204.0;
        let foot_h = card_h - foot_y;
        text(
            &card,
            "Wake model precision",
            &regular(12.5),
            &t3(),
            22.0,
            foot_y + ((foot_h - 16.0) / 2.0).round(),
            170.0,
            left(),
            mtm,
        );
        let labels = ["4-bit", "8-bit", "16-bit"].map(ns);
        let refs: Vec<&objc2_foundation::NSString> = labels.iter().map(|s| &**s).collect();
        let seg = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &objc2_foundation::NSArray::from_slice(&refs),
                NSSegmentSwitchTracking::SelectOne,
                Some(target),
                Some(sel!(setupDecider:)),
                mtm,
            )
        };
        seg.setControlSize(objc2_app_kit::NSControlSize::Small);
        seg.sizeToFit();
        card.addSubview(&seg);
        let disk = text(&card, "1.4 GB", &tabular(12.5, unsafe { objc2_app_kit::NSFontWeightMedium }), &t2(), 0.0, 0.0, 0.0, right(), mtm);
        let ram = text(&card, "2.4 GB RAM", &tabular(12.5, 0.0), &t3(), 0.0, 0.0, 0.0, right(), mtm);

        card.set_lines(vec![78.0, 200.0], 20.0);
        Band::wrap(doc, &card, card_y, CARD, SIDE, mtm);
        frame.set_height(card_y + card_h + 16.0);
        let page = Self { frame, total, seg, ram, disk };
        page.lay();
        page
    }

    fn lay(&self) {
        let Some(card) = (unsafe { self.seg.superview() }) else { return };
        let w = card.frame().size.width;
        let foot_y = 204.0;
        let foot_h = card.frame().size.height - foot_y;
        let mut x = w - 18.0;
        for v in [view(&self.disk), view(&self.ram), view(&self.seg)] {
            if v.isHidden() {
                continue;
            }
            let f = v.frame();
            x -= f.size.width;
            v.setFrameOrigin(NSPoint::new(x.round(), (foot_y + (foot_h - f.size.height) / 2.0).round()));
            v.setAutoresizingMask(Mask::ViewMinXMargin);
            x -= 10.0;
        }
    }

    pub(super) fn sync(&self, decider: &DeciderStatus, checked: &str) {
        let options = decider_segments(decider);
        self.seg.setSegmentCount(options.len().max(1) as isize);
        for (i, o) in options.iter().enumerate() {
            let i = i as isize;
            self.seg.setLabel_forSegment(&ns(&o.label), i);
            self.seg.setEnabled_forSegment(o.present || decider.downloadable, i);
            let tip = if o.present && o.memory_bytes == 0 {
                o.label.clone()
            } else if o.present || decider.downloadable {
                format!("{} RAM while deciding \u{b7} {} on disk", size_text(o.memory_bytes), size_text(o.disk_bytes))
            } else {
                format!("{} is not on this Mac", o.label)
            };
            self.seg.setToolTip_forSegment(Some(&ns(&tip)), i);
        }
        self.seg.setHidden(options.is_empty());
        self.seg.sizeToFit();
        let on = options.iter().position(|o| o.key == checked);
        self.seg.setSelectedSegment(on.map_or(-1, |i| i as isize));
        let pick = on.map(|i| options[i]);
        retext(&self.disk, &pick.filter(|o| o.disk_bytes != 0).map_or(String::new(), |o| size_text(o.disk_bytes)), true);
        retext(&self.ram, &pick.filter(|o| o.memory_bytes != 0).map_or(String::new(), |o| format!("{} RAM", size_text(o.memory_bytes))), true);
        let combined = PARAKEET_BYTES + pick.map_or(0, |o| o.disk_bytes);
        self.total.setStringValue(&ns(&size_text(combined)));
        self.lay();
    }
}

// ---- How should I sound? ----

const VOICE_COLUMNS: usize = 4;
const VOICE: (f64, f64) = (0.0, 48.0);
const PACK_CARD_H: f64 = 88.0;
const PACK_GAP: f64 = 12.0;
const LANG_PILL_H: f64 = 25.0;
const LANG_PILL_GAP: f64 = 5.0;
/// Reserved 4-row language zone so Level 2 speakers & Preview stay stationary between Mini (15) and Full (25).
const LANG_ZONE_H: f64 = 4.0 * LANG_PILL_H + 3.0 * LANG_PILL_GAP;

/// Extracts a short uppercase language badge code (`EN`, `PL`, `DE`, `FR`, `ES`, `JA`, etc.) from a voice preset.
pub(crate) fn voice_lang_badge(preset: &crate::speech_voice::VoicePreset) -> Option<String> {
    let g = preset.group.trim();
    // Phonon groups use regions, while Pokka uses ISO language codes (UK = Ukrainian).
    if matches!(g, "UK men" | "UK women" | "US men" | "US women") { return Some("EN".into()); }
    if !g.is_empty() {
        let first = g.split([' ', '·', '-', '_']).next().unwrap_or(g);
        if first.len() <= 5 && first.chars().all(|c| c.is_ascii_alphabetic()) {
            return Some(first.to_ascii_uppercase());
        }
        let lower = g.to_ascii_lowercase();
        if lower.contains("polish") { return Some("PL".into()); }
        if lower.contains("english") { return Some("EN".into()); }
        if lower.contains("german") { return Some("DE".into()); }
        if lower.contains("french") { return Some("FR".into()); }
        if lower.contains("spanish") { return Some("ES".into()); }
        if lower.contains("japanese") { return Some("JA".into()); }
        if lower.contains("italian") { return Some("IT".into()); }
        if lower.contains("portuguese") { return Some("PT".into()); }
        if lower.contains("korean") { return Some("KO".into()); }
        if lower.contains("chinese") { return Some("ZH".into()); }
    }
    let n = preset.name.to_ascii_lowercase();
    if n.starts_with("pl") { return Some("PL".into()); }
    if n.starts_with("en") { return Some("EN".into()); }
    if n.starts_with("de") { return Some("DE".into()); }
    if n.starts_with("fr") { return Some("FR".into()); }
    if n.starts_with("es") { return Some("ES".into()); }
    if n.starts_with("ja") { return Some("JA".into()); }
    Some("EN".into())
}

pub(super) struct VoicePage {
    pub frame: Frame,
    pub lang_header: Retained<NSTextField>,
    pub lang_grid: Retained<FlippedView>,
    pub lang_band: Retained<Band>,
    pub lang_pills: Vec<(String, Retained<Pad>)>,
    pub selected_lang: String,
    pub line_band: Retained<Band>,
    pub line: Retained<NSTextField>,
    pub mini_card: Retained<Pad>,
    pub full_card: Retained<Pad>,
    pub grid: Retained<FlippedView>,
    pub grid_band: Retained<Band>,
    pub preview_band: Retained<Band>,
    pub preview_title: Retained<NSTextField>,
    pub preview_quote: Retained<NSTextField>,
    pub preview_btn: Retained<Pad>,
    pub wave: Retained<WaveView>,
    pub custom_band: Retained<Band>,
    pub custom_btn: Retained<Pad>,
    pub tiles: Vec<(String, Retained<Pad>)>,
    pub(super) packs: VoiceControls,
    target: Retained<AnyObject>,
}

pub(super) struct VoiceControls {
    card: Retained<Plate>,
    pub(super) key: String,
    pub(super) state: EnginePackagesState,
}

impl VoiceControls {
    fn new(card: Retained<Plate>) -> Self {
        Self { card, state: Default::default(), key: "legacy".into() }
    }

    pub(super) fn row(&self) -> Option<&EngineCapabilityRow> {
        self.state.capabilities.iter().find(|r| r.capability == "speech")
    }

    pub(super) fn active(&self) -> bool {
        self.row().map_or(self.key == "legacy", |r| r.current == self.key && r.state == "ready")
    }

    pub(super) fn pack(&self) -> Option<&crate::voice_packs::Pack> {
        self.state.voices.iter().find(|p| p.option == self.key)
    }

    pub(super) fn browse(&mut self, index: usize) {
        if let Some((key, _)) = crate::voice_packs::choices(&self.state.voices).get(index) {
            self.key.clone_from(key);
        }
    }

    fn sync(&mut self, phonon: bool) {
        let options = crate::voice_packs::choices(&self.state.voices);
        let index = options.iter().position(|(k, _)| *k == self.key).unwrap_or(0);
        self.key.clone_from(&options[index].0);
        let row = self.row();
        self.card.set_selected(phonon && row.is_none_or(|r| r.current == "legacy"));
    }
}

/// Installed voice inventory for Setup's grid: Pokka studio voices when Pokka is selected/installed
/// in public builds, else Phonon S presets (falling back to menu presets for an older app).
/// Note: Pokka Mini excludes Polish (`pl`), so Polish presets only appear when Pokka Full is selected.
fn bundled_english(voice: &SpeechVoiceState) -> bool {
    cfg!(feature = "public") && !voice.pokka_mini_installed && !voice.pokka_full_installed
        && matches!(voice.local, crate::speech_voice::LocalVoice::Phonon | crate::speech_voice::LocalVoice::None)
        && !voice.everyday.is_empty()
}

pub(crate) fn voice_list(voice: &SpeechVoiceState) -> &[crate::speech_voice::VoicePreset] {
    if bundled_english(voice) { return &voice.everyday; }
    static FALLBACK_POKKA: std::sync::OnceLock<Vec<crate::speech_voice::VoicePreset>> = std::sync::OnceLock::new();
    if voice.local.is_pokka() || voice.local == crate::speech_voice::LocalVoice::None {
        if !voice.pokka_voices.is_empty() {
            return &voice.pokka_voices;
        }
        return FALLBACK_POKKA.get_or_init(crate::speech_voice::default_pokka_catalog);
    }
    if voice.everyday.is_empty() { &voice.presets } else { &voice.everyday }
}

/// The preset the grid shows chosen: Pokka's studio voice when Pokka speaks, or Phonon S's when Phonon speaks.
pub(crate) fn voice_chosen(voice: &SpeechVoiceState) -> Option<&str> {
    if voice.api || voice.own {
        return None;
    }
    match voice.local {
        crate::speech_voice::LocalVoice::PokkaMini | crate::speech_voice::LocalVoice::PokkaFull => {
            (!voice.pokka_voice.is_empty()).then_some(voice.pokka_voice.as_str())
        }
        crate::speech_voice::LocalVoice::Phonon => Some(voice.preset.as_str()),
        _ => None,
    }
}

fn voice_lang_y() -> f64 {
    CONTENT_Y + PACK_CARD_H + 30.0
}

fn voice_grid_y() -> f64 {
    voice_lang_y() + LANG_PILL_H + 34.0
}

pub(super) fn pipeline_rows(_doc: &NSView, _mtm: MainThreadMarker) -> Option<Retained<NSTextField>> {
    // Removed 10-row raw developer ML/license table from Voice onboarding (R0 Beauty Judge + Toby 23 Dec).
    None
}

pub(super) fn sync_pipeline(_summary: Option<&Retained<NSTextField>>, _key: &str) {}

impl VoicePage {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, &SetupStep::Voice.title(""), 28.0, H1_Y, mtm);

        // Two side-by-side selectable Pokka voice pack cards with real visual language flags (globally neutral).
        let pack_strip = FlippedView::new(rect(0.0, 0.0, CARD, PACK_CARD_H), mtm);
        let half = ((CARD - PACK_GAP) / 2.0).floor();
        let mini_card = Pad::new(
            rect(0.0, 0.0, half, PACK_CARD_H),
            Look::PackCard {
                symbol: "waveform".into(),
                title: "Pokka Mini".into(),
                subtitle: "15 languages \u{b7} 30 voices".into(),
                size: "162 MB".into(),
                flags: "\u{1F1FA}\u{1F1F8}\u{2009}\u{1F1EB}\u{1F1F7}\u{2009}\u{1F1E9}\u{1F1EA}\u{2009}\u{1F1EA}\u{1F1F8}\u{2009}\u{1F1EE}\u{1F1F9}\u{2009}\u{1F1E7}\u{1F1F7}\u{2009}\u{1F1F7}\u{1F1FA}\u{2009}\u{1F1F8}\u{1F1E6}\u{2009}\u{1F1E8}\u{1F1F3}\u{2009}\u{1F1EF}\u{1F1F5}\u{2009}\u{1F1F0}\u{1F1F7}\u{2009}\u{1F1EE}\u{1F1F3}\u{2009}\u{1F1E8}\u{1F1FF}\u{2009}\u{1F1FA}\u{1F1E6}\u{2009}\u{1F1EE}\u{1F1F7}".into(),
                suggested: true,
            },
            target,
            sel!(setupPokkaPack:),
            0,
            mtm,
        );
        mini_card.set_selected(true);
        mini_card.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewMaxXMargin);
        pack_strip.addSubview(&mini_card);

        let full_card = Pad::new(
            rect(half + PACK_GAP, 0.0, half, PACK_CARD_H),
            Look::PackCard {
                symbol: "globe".into(),
                title: "Pokka Full".into(),
                subtitle: "25 languages \u{b7} 40 voices".into(),
                size: "497 MB".into(),
                flags: "All 15 + \u{1F1F9}\u{1F1F7}\u{2009}\u{1F1EE}\u{1F1E9}\u{2009}\u{1F1F5}\u{1F1F1}\u{2009}\u{1F1F3}\u{1F1F1}\u{2009}\u{1F1FB}\u{1F1F3}\u{2009}\u{1F1ED}\u{1F1F0}\u{2009}\u{1F1F8}\u{1F1EA}\u{2009}\u{1F1F5}\u{1F1F0}\u{2009}\u{1F1F9}\u{1F1ED}\u{2009}\u{1F1E7}\u{1F1E9}".into(),
                suggested: false,
            },
            target,
            sel!(setupPokkaPack:),
            1,
            mtm,
        );
        full_card.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewMinXMargin);
        pack_strip.addSubview(&full_card);
        Band::wrap(doc, &pack_strip, CONTENT_Y, CARD, SIDE, mtm);

        // Level 1: Language selector (pick language first, then speaker — Toby, 24 Dec 00:44).
        let lang_hdr_wrap = FlippedView::new(rect(0.0, 0.0, CARD, 18.0), mtm);
        let lang_header = text(&lang_hdr_wrap, "1. Choose a language", &semibold(12.0), &t2(), 2.0, 1.0, CARD - 4.0, left(), mtm);
        lang_header.setAutoresizingMask(Mask::ViewWidthSizable);
        Band::wrap(doc, &lang_hdr_wrap, CONTENT_Y + PACK_CARD_H + 10.0, CARD, SIDE, mtm);

        let lang_grid = FlippedView::new(rect(0.0, 0.0, CARD, LANG_PILL_H), mtm);
        let lang_band = Band::wrap(doc, &lang_grid, voice_lang_y(), CARD, SIDE, mtm);

        // Level 2: Speaker selector for the chosen language.
        let line_wrap = FlippedView::new(rect(0.0, 0.0, CARD, 18.0), mtm);
        let line = text(&line_wrap, "2. Choose a speaker", &semibold(12.0), &t2(), 2.0, 1.0, CARD - 4.0, left(), mtm);
        line.setAutoresizingMask(Mask::ViewWidthSizable);
        let line_band = Band::wrap(doc, &line_wrap, voice_lang_y() + LANG_PILL_H + 12.0, CARD, SIDE, mtm);

        let dummy_card = Plate::new(rect(0.0, 0.0, 10.0, 10.0), 10.0, mtm);
        let grid = FlippedView::new(rect(0.0, 0.0, CARD, VOICE.1), mtm);
        let grid_band = Band::wrap(doc, &grid, voice_grid_y(), CARD, SIDE, mtm);

        // Live Voice Preview Card below the grid (voice-seeded waveform + localized sample + Play Sample).
        let pv_h = 68.0;
        let preview_card = Plate::card(rect(0.0, 0.0, CARD, pv_h), mtm);
        badge_icon(&preview_card, "waveform", BLUE, 14.0, (pv_h - 36.0) / 2.0, 36.0, mtm);
        let preview_title = text(&preview_card, "Nova \u{b7} English (US)", &semibold(14.0), &t1(), 62.0, 13.0, 300.0, left(), mtm);
        let preview_quote = text(&preview_card, "\u{201c}Hi. I\u{2019}m Heimdall. Ready whenever you are.\u{201d}", &regular(12.5), &t2(), 62.0, 35.0, 330.0, left(), mtm);
        let wave = WaveView::new(rect(CARD - 266.0, (pv_h - 34.0) / 2.0, 128.0, 34.0), mtm);
        wave.setAutoresizingMask(Mask::ViewMinXMargin);
        preview_card.addSubview(&wave);
        let preview_btn = Pad::button("Play Sample", false, true, 0.0, target, sel!(setupVoicePreview:), mtm);
        let pbw = preview_btn.frame().size.width;
        preview_btn.setFrameOrigin(NSPoint::new(CARD - 14.0 - pbw, (pv_h - 28.0) / 2.0));
        preview_btn.setAutoresizingMask(Mask::ViewMinXMargin);
        preview_card.addSubview(&preview_btn);
        let preview_band = Band::wrap(doc, &preview_card, voice_grid_y() + VOICE.1 + 14.0, CARD, SIDE, mtm);

        // Clean secondary option below Preview: Custom cloud/local TTS or configure later (Toby, 24 Dec 01:51).
        let custom_wrap = FlippedView::new(rect(0.0, 0.0, CARD, 30.0), mtm);
        let custom_hint = text(&custom_wrap, "Prefer a custom cloud or local TTS?", &regular(12.5), &t3(), 4.0, 7.0, 390.0, left(), mtm);
        custom_hint.setAutoresizingMask(Mask::ViewWidthSizable);
        let custom_btn = Pad::button("Custom voice / Set up later\u{2026}", false, true, 0.0, target, sel!(setupCustomVoice:), mtm);
        let cbw = custom_btn.frame().size.width;
        custom_btn.setFrameOrigin(NSPoint::new(CARD - cbw, 1.0));
        custom_btn.setAutoresizingMask(Mask::ViewMinXMargin);
        custom_wrap.addSubview(&custom_btn);
        let custom_band = Band::wrap(doc, &custom_wrap, voice_grid_y() + VOICE.1 + 14.0 + pv_h + 10.0, CARD, SIDE, mtm);

        frame.set_height(voice_grid_y() + VOICE.1 + 14.0 + pv_h + 50.0);
        let target = unsafe { Retained::retain(target as *const AnyObject as *mut AnyObject) }.expect("target");
        let packs = VoiceControls::new(dummy_card);
        Self {
            frame,
            lang_header,
            lang_grid,
            lang_band,
            lang_pills: vec![],
            selected_lang: "EN".into(),
            line_band,
            line,
            mini_card,
            full_card,
            grid,
            grid_band,
            preview_band,
            preview_title,
            preview_quote,
            preview_btn,
            wave,
            custom_band,
            custom_btn,
            tiles: vec![],
            target,
            packs,
        }
    }

    pub(super) fn sync(&mut self, voice: &SpeechVoiceState, mtm: MainThreadMarker) {
        self.packs.sync(voice_chosen(voice).is_some());
        let is_custom = voice.own || (voice.api && voice.elevenlabs.connected);
        let is_none = !is_custom && voice.local == crate::speech_voice::LocalVoice::None;
        let is_full = !is_custom && voice.local == crate::speech_voice::LocalVoice::PokkaFull;
        let english = bundled_english(voice) && self.packs.key == "legacy";
        self.mini_card.setHidden(english);
        self.full_card.setHidden(english);
        self.lang_header.setHidden(english);
        self.lang_band.setHidden(english);
        self.mini_card.set_selected(!is_custom && !is_none && !is_full);
        self.full_card.set_selected(!is_custom && !is_none && is_full);

        let external: Vec<_> = self.packs.pack().into_iter().flat_map(|p| &p.speakers)
            .map(|name| crate::speech_voice::VoicePreset { name: name.clone(), desc: name.clone(), group: String::new() }).collect();
        let raw_list = if self.packs.key == "legacy" { voice_list(voice) } else { &external };
        // Pokka Mini covers 15 languages; filter Full-only presets when Mini or None (silent) is selected.
        let pack_voices: Vec<crate::speech_voice::VoicePreset> = raw_list
            .iter()
            .filter(|p| is_full || !(voice.local.is_pokka() || is_none) || !is_full_only_lang(voice_lang_badge(p).as_deref()))
            .cloned()
            .collect();

        // Collect unique languages in first-appearance order for Level 1 pills.
        let mut langs: Vec<String> = vec![];
        for p in &pack_voices {
            let code = voice_lang_badge(p).unwrap_or_else(|| "EN".into());
            if !langs.contains(&code) {
                langs.push(code);
            }
        }
        if langs.is_empty() {
            langs.push("EN".into());
        }
        // Keep selected_lang synced with chosen speaker's language when present, else first available.
        let chosen = if self.packs.key == "legacy" { voice_chosen(voice) } else { self.packs.pack().and_then(|p| p.selected.as_deref()) };
        if let Some(c) = chosen {
            if let Some(cp) = pack_voices.iter().find(|p| p.name == c) {
                if let Some(code) = voice_lang_badge(cp) {
                    if langs.contains(&code) {
                        self.selected_lang = code;
                    }
                }
            }
        }
        if !langs.contains(&self.selected_lang) {
            self.selected_lang = langs[0].clone();
        }

        // Rebuild Level 1 language pills if the language list changed.
        if langs != self.lang_pills.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>() {
            for (_, p) in self.lang_pills.drain(..) {
                p.removeFromSuperview();
            }
            for (i, code) in langs.iter().enumerate() {
                let pill = Pad::new(
                    rect(0.0, 0.0, 96.0, LANG_PILL_H),
                    Look::LangPill {
                        flag: voice_lang_flag(code).into(),
                        name: voice_lang_name(code).into(),
                    },
                    &self.target,
                    sel!(setupVoiceLang:),
                    i as isize,
                    mtm,
                );
                self.lang_grid.addSubview(&pill);
                self.lang_pills.push((code.clone(), pill));
            }
        }
        for (code, pill) in &self.lang_pills {
            pill.set_selected(!is_none && *code == self.selected_lang);
        }

        // Level 2: filter speakers to ONLY the chosen language.
        let filtered: Vec<crate::speech_voice::VoicePreset> = pack_voices
            .iter()
            .filter(|p| voice_lang_badge(p).as_deref().unwrap_or("EN") == self.selected_lang)
            .cloned()
            .collect();
        let list: &[crate::speech_voice::VoicePreset] = if filtered.is_empty() { &pack_voices } else { &filtered };

        let names: Vec<String> = list.iter().map(|p| p.name.clone()).collect();
        if names != self.tiles.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>() {
            for (_, t) in self.tiles.drain(..) {
                t.removeFromSuperview();
            }
            for (i, p) in list.iter().enumerate() {
                let lang = voice_lang_badge(p);
                let flag = voice_flag(p, lang.as_deref());
                let detail = voice_timbre(p);
                let tile = Pad::new(
                    rect(0.0, 0.0, 10.0, VOICE.1),
                    Look::Voice { name: p.name.clone(), flag: flag.into(), lang: detail },
                    &self.target,
                    sel!(setupVoice:),
                    i as isize,
                    mtm,
                );
                tile.setToolTip(Some(&ns(&p.desc)));
                tile.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
                self.grid.addSubview(&tile);
                self.tiles.push((p.name.clone(), tile));
            }
        }
        self.lay();
        let enabled = !is_none && self.packs.active();
        for ((name, tile), preset) in self.tiles.iter().zip(list) {
            tile.setToolTip(Some(&ns(&preset.desc)));
            tile.setEnabled(enabled || is_none);
            tile.set_selected(!is_none && enabled && Some(name.as_str()) == chosen);
        }

        let lang_title = voice_lang_name(&self.selected_lang);
        self.lang_header.setStringValue(&ns(&format!("1. Language  \u{b7}  {}", if is_full { "25 languages" } else { "15 languages" })));
        let label = if english { "English · On this Mac".to_string() } else { format!("2. {lang_title} speakers") };
        self.line.setStringValue(&ns(&label));

        if is_custom {
            let label = if voice.own { "Custom voice active \u{b7} Own Voice Engine" } else { "Custom voice active \u{b7} ElevenLabs" };
            self.preview_title.setStringValue(&ns(label));
            self.preview_quote.setStringValue(&ns("Your custom TTS provider is connected. You can switch voices anytime in Personalisation."));
            self.wave.setHidden(true);
            self.preview_btn.setHidden(true);
        } else if is_none {
            self.preview_title.setStringValue(&ns("No voice selected \u{b7} Silent mode"));
            self.preview_quote.setStringValue(&ns("Heimdall will reply visually on screen. Pick any voice above or later in Personalisation."));
            self.wave.setHidden(true);
            self.preview_btn.setHidden(true);
        } else {
            self.preview_btn.setHidden(false);
            let chosen_preset = chosen.and_then(|c| list.iter().find(|p| p.name == c)).or_else(|| list.first());
            if let Some(cp) = chosen_preset {
                self.wave.set_voice_seed(&cp.name);
                let lang = voice_lang_badge(cp).unwrap_or_else(|| self.selected_lang.clone());
                let title = if english { format!("{} · English", cp.name) } else if cp.desc.is_empty() || cp.desc == cp.name {
                    format!("{} \u{b7} {}", cp.name, voice_lang_name(&lang))
                } else {
                    format!("{} \u{b7} {}", cp.name, cp.desc)
                };
                self.preview_title.setStringValue(&ns(&title));
                let quote = match lang.as_str() {
                    "DE" => "\u{201c}Hallo. Ich bin Heimdall. Bereit, wenn du es bist.\u{201d}",
                    "FR" => "\u{201c}Bonjour. Je suis Heimdall. Pr\u{ea}t quand vous l\u{2019}\u{ea}tes.\u{201d}",
                    "ES" => "\u{201c}Hola. Soy Heimdall. Listo cuando t\u{fa} quieras.\u{201d}",
                    "IT" => "\u{201c}Ciao. Sono Heimdall. Pronto quando vuoi.\u{201d}",
                    "JA" => "\u{201c}\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}\u{3002}\u{30d8}\u{30a4}\u{30e0}\u{30c0}\u{30eb}\u{3067}\u{3059}\u{3002}\u{3044}\u{3064}\u{3067}\u{3082}\u{3069}\u{3046}\u{305e}\u{3002}\u{201d}",
                    "PL" => "\u{201c}Cze\u{15b}\u{107}. Jestem Heimdall. Gotowy, kiedy tylko chcesz.\u{201d}",
                    "TR" => "\u{201c}Merhaba. Ben Heimdall. Haz\u{131}r oldu\u{11f}unda ba\u{15f}layal\u{131}m.\u{201d}",
                    "NL" => "\u{201c}Hoi. Ik ben Heimdall. Klaar wanneer jij dat bent.\u{201d}",
                    "SV" => "\u{201c}Hej. Jag \u{e4}r Heimdall. Redo n\u{e4}r du \u{e4}r.\u{201d}",
                    _ => "\u{201c}Hi. I\u{2019}m Heimdall. Ready whenever you are.\u{201d}",
                };
                self.preview_quote.setStringValue(&ns(quote));
            }
        }
    }

    /// Lays out Level 1 uniform language grid (all 15 Mini or all 25 Full languages inline inside a stationary zone),
    /// Level 2 4-column speaker grid, and anchored Live Voice Preview card.
    pub(super) fn lay(&self) {
        let w = self.lang_grid.frame().size.width.max(self.grid.frame().size.width);
        let lf = self.lang_header.frame();
        self.lang_header.setFrame(rect(2.0, lf.origin.y, (w - 4.0).max(160.0), lf.size.height));
        let sf = self.line.frame();
        self.line.setFrame(rect(2.0, sf.origin.y, (w - 4.0).max(160.0), sf.size.height));
        // Level 1: balanced equal-width columns (5 cols for <=15 languages, 7 cols for 16..=28 languages).
        let cols = if self.lang_pills.len() > 15 { 7 } else { 5 };
        let col_w = ((w - (cols - 1) as f64 * LANG_PILL_GAP) / cols as f64).floor();
        for (i, (_, pill)) in self.lang_pills.iter().enumerate() {
            let (r, c) = (i / cols, i % cols);
            pill.setFrame(rect(c as f64 * (col_w + LANG_PILL_GAP), r as f64 * (LANG_PILL_H + LANG_PILL_GAP), col_w, LANG_PILL_H));
        }
        let used_rows = self.lang_pills.len().div_ceil(cols).max(1);
        let lang_h = (used_rows as f64 * LANG_PILL_H + (used_rows - 1) as f64 * LANG_PILL_GAP).max(LANG_ZONE_H);
        self.lang_band.set_height(lang_h);

        let speaker_hdr_y = if self.lang_band.isHidden() { CONTENT_Y } else { voice_lang_y() + lang_h + 10.0 };
        self.line_band.setFrameOrigin(NSPoint::new(0.0, speaker_hdr_y));
        let grid_y = speaker_hdr_y + 20.0;
        self.grid_band.setFrameOrigin(NSPoint::new(0.0, grid_y));

        // Level 2: 4-column speaker tiles.
        let gw = self.grid.frame().size.width;
        let cw = if self.lang_band.isHidden() && self.tiles.len() == 1 { gw } else { (gw - (VOICE_COLUMNS - 1) as f64 * 8.0) / VOICE_COLUMNS as f64 };
        for (i, (_, tile)) in self.tiles.iter().enumerate() {
            let (r, c) = (i / VOICE_COLUMNS, i % VOICE_COLUMNS);
            tile.setFrame(rect((c as f64 * (cw + 8.0)).round(), r as f64 * (VOICE.1 + 8.0), cw.floor(), VOICE.1));
        }
        let rows = self.tiles.len().div_ceil(VOICE_COLUMNS).max(1);
        let gh = rows as f64 * VOICE.1 + (rows - 1) as f64 * 8.0;
        self.grid_band.set_height(gh);

        let pv_y = grid_y + gh + 10.0;
        self.preview_band.setFrameOrigin(NSPoint::new(0.0, pv_y));
        let custom_y = pv_y + self.preview_band.frame().size.height + 10.0;
        self.custom_band.setFrameOrigin(NSPoint::new(0.0, custom_y));
        self.frame.set_height(custom_y + self.custom_band.frame().size.height + 10.0);

        // Keep preview text clean and non-overlapping at minimum window width (640x520).
        let narrow = gw < 610.0;
        if !self.preview_btn.isHidden() {
            self.wave.setHidden(narrow);
        }
        let text_w = if narrow { (gw - 62.0 - 126.0).max(120.0) } else { (gw - 62.0 - 274.0).max(160.0) };
        let tf = self.preview_title.frame();
        self.preview_title.setFrame(rect(tf.origin.x, tf.origin.y, text_w, tf.size.height));
        let qf = self.preview_quote.frame();
        self.preview_quote.setFrame(rect(qf.origin.x, qf.origin.y, text_w, qf.size.height));
    }
}

// ---- Allow Heimdall ----

fn permission_look(permission: Permission) -> (&'static str, u32) {
    match permission {
        Permission::Microphone => ("mic.fill", 0xFF9F0A),
        Permission::SystemAudio => ("waveform", 0xFF375F),
        Permission::ScreenRecording => ("rectangle.dashed.badge.record", 0xBF5AF2),
        Permission::Accessibility => ("accessibility", 0x0A84FF),
    }
}

/// Why each permission is needed: the row's tooltip.
fn reason(permission: Permission) -> &'static str {
    match permission {
        Permission::Microphone => "Hears you through every microphone.",
        Permission::SystemAudio => "Hears calls and apps like Discord and Chrome.",
        Permission::ScreenRecording => "Takes the screenshot when you say “look at this”.",
        Permission::Accessibility => "Reads Discord's speaker names and who is speaking.",
    }
}

/// A permission's state as its row says it: the words, and whether they are green.
/// A permission row's words. Screen Recording and Accessibility are optional (they never hold Start back): until
/// allowed they read Optional, in grey, asked or not (macOS reports no denial for them, VM run 5 Nov: "Denied" before
/// any choice; VM run 5 Nov 05:07: nothing said they were optional). The microphone's denial is macOS's own.
pub(crate) fn permission_words(permission: Permission, state: PermissionState) -> (&'static str, bool) {
    match (permission, state) {
        // System audio too (Toby, 5 Nov 07:45): listening runs on the microphone alone; its taps join once allowed.
        (Permission::ScreenRecording | Permission::Accessibility | Permission::SystemAudio, s) if s != PermissionState::Granted => ("Optional", false),
        (Permission::Microphone, PermissionState::NotDetermined) => ("Required", false),
        _ => permission_text(state),
    }
}

pub(crate) fn permission_text(state: PermissionState) -> (&'static str, bool) {
    match state {
        PermissionState::Granted => ("Allowed", true),
        PermissionState::Denied => ("Denied", false),
        PermissionState::NotDetermined => ("Not asked", false),
        PermissionState::Unconfirmed => ("Ready", false),
    }
}

pub(super) struct PermRow {
    pub bg: Retained<Plate>,
    pub state: Retained<NSTextField>,
    pub check: Retained<NSImageView>,
    pub open: Retained<Pad>,
}

pub(super) struct AllowPage {
    pub frame: Frame,
    pub title: Retained<NSTextField>,
    pub rows: Vec<PermRow>,
    pub allow: Retained<Pad>,
}

const PERM_CARD: f64 = 620.0;

impl AllowPage {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        let title = heading(doc, "", 28.0, H1_Y, mtm);
        let n = Permission::ALL.len() as f64;
        let card = Plate::card(rect(0.0, 0.0, PERM_CARD, 8.0 + n * PERM_ROW), mtm);
        let mut rows = vec![];
        for (i, permission) in Permission::ALL.iter().enumerate() {
            let y = 4.0 + i as f64 * PERM_ROW;
            let row = FlippedView::new(rect(0.0, y, PERM_CARD, PERM_ROW), mtm);
            row.setAutoresizingMask(Mask::ViewWidthSizable);
            row.setToolTip(Some(&ns(reason(*permission))));
            let bg = Plate::new(rect(4.0, 2.0, PERM_CARD - 8.0, PERM_ROW - 4.0), 10.0, mtm);
            bg.set_fill(None);
            bg.setAutoresizingMask(Mask::ViewWidthSizable);
            row.addSubview(&bg);
            let (name, color) = permission_look(*permission);
            let sym = badge_icon(&row, name, color, 16.0, (PERM_ROW - 36.0) / 2.0, 36.0, mtm);
            let _ = sym;
            let perm_title = match *permission {
                Permission::SystemAudio => "System Audio",
                other => other.title(),
            };
            let title = text(&row, perm_title, &medium(15.0), &t1(), 64.0, 14.0, 310.0, left(), mtm);
            title.setAutoresizingMask(Mask::ViewWidthSizable);
            let subtitle = text(&row, reason(*permission), &regular(12.0), &t2(), 64.0, 35.0, 340.0, left(), mtm);
            subtitle.setAutoresizingMask(Mask::ViewWidthSizable);
            let state = text(&row, "Not asked", &regular(13.5), &t3(), 0.0, 0.0, 0.0, right(), mtm);
            let check = check_image(mtm);
            row.addSubview(&check);
            let is_mic = *permission == Permission::Microphone;
            let action = if is_mic { sel!(setupAllowMic:) } else { sel!(setupOpenSettings:) };
            // Microphone is the sole required permission -> primary blue CTA; uniform 114pt width aligns status column (`V1`, `E1`, `H4`).
            let open = Pad::button(if is_mic { "Allow" } else { "Open Settings" }, is_mic, true, 114.0, target, action, mtm);
            open.setTag(i as isize);
            row.addSubview(&open);
            card.addSubview(&row);
            rows.push(PermRow { bg, state, check, open });
        }
        card.set_lines((1..Permission::ALL.len()).map(|i| 4.0 + i as f64 * PERM_ROW).collect(), 64.0);
        Band::wrap(doc, &card, CONTENT_Y, PERM_CARD, SIDE, mtm);
        // Demote bulk "Allow All" to secondary so the single required Microphone grant is the focused primary action (`V1`).
        let allow = Pad::button("Allow All", false, false, 110.0, target, sel!(setupAllow:), mtm);
        let allow_y = CONTENT_Y + 8.0 + n * PERM_ROW + 16.0;
        centred(&allow, doc, allow_y);
        let privacy = text(
            doc,
            "Private by default \u{b7} All listening runs locally on this Mac. Change permissions any time in System Settings.",
            &regular(12.0),
            &t2(),
            48.0,
            allow_y + 42.0,
            W - 96.0,
            NSTextAlignment::Center,
            mtm,
        );
        privacy.setAutoresizingMask(Mask::ViewWidthSizable);
        frame.set_height(allow_y + 68.0);
        Self { frame, title, rows, allow }
    }

    pub(super) fn sync(&self, permissions: &[(Permission, PermissionState)], all_granted: bool, requesting: bool) {
        for (row, permission) in self.rows.iter().zip(Permission::ALL) {
            let state = permissions.iter().find(|(p, _)| *p == permission).map(|e| e.1).unwrap_or(PermissionState::NotDetermined);
            let (words, green) = permission_words(permission, state);
            retext(&row.state, words, true);
            row.state.setTextColor(Some(&*if green { hex(GREEN, 1.0) } else if words == "Denied" || words == "Required" { hex(ORANGE, 1.0) } else { t3() }));
            if permission == Permission::Microphone && !green {
                row.bg.set_fill(Some(hex(ORANGE, 0.065)));
            } else {
                row.bg.set_fill(None);
            }
            // System Audio has no status call: say why it is not "Allowed" yet where the user looks for it.
            let tip = (state == PermissionState::Unconfirmed).then_some("macOS has no status for this one. It shows Allowed once sound arrives from an app in App Audio.");
            row.state.setToolTip(tip.map(ns).as_deref());
            row.check.setHidden(!green);
            row.open.setHidden(state.satisfied());
            if permission == Permission::Microphone {
                row.open.retitle(if state == PermissionState::Denied { "Open Settings" } else { "Allow" }, 114.0);
            }
            let w = unsafe { row.state.superview() }.map_or(PERM_CARD, |v| v.frame().size.width);
            lay_right(&[view(&row.open), view(&row.state), view(&row.check)], w - 18.0, PERM_ROW, 8.0);
        }
        self.allow.setHidden(all_granted);
        self.allow.setEnabled(!requesting);
    }
}

// ---- Home folder ----

pub(super) struct HomePage {
    pub frame: Frame,
    pub band: Retained<Band>,
    pub card: Retained<Plate>,
    pub icon: Retained<NSImageView>,
    pub name: Retained<NSTextField>,
    pub files: Retained<NSTextField>,
    pub pending: Retained<FlippedView>,
    pub pending_line: Retained<NSTextField>,
    pub error: Retained<NSTextField>,
}

const HOME_ROW: f64 = 64.0;

impl HomePage {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, &SetupStep::Home.title(""), 28.0, H1_Y, mtm);
        let sub = text(
            doc,
            "Heimdall keeps its notes, memory, and archive in this folder. You can move it anytime.",
            &regular(13.5),
            &t2(),
            48.0,
            H1_Y + 38.0,
            W - 96.0,
            NSTextAlignment::Center,
            mtm,
        );
        sub.setAutoresizingMask(Mask::ViewWidthSizable);
        let card = Plate::card(rect(0.0, 0.0, CARD, 8.0 + HOME_ROW), mtm);
        let icon = image_view(rect(16.0, 4.0 + (HOME_ROW - 40.0) / 2.0, 40.0, 40.0), None, None, mtm);
        card.addSubview(&icon);
        let choose = Pad::button("Choose…", false, true, 0.0, target, sel!(setupChooseHome:), mtm);
        choose.setFrameOrigin(NSPoint::new(CARD - 16.0 - choose.frame().size.width, 4.0 + (HOME_ROW - 28.0) / 2.0));
        choose.setAutoresizingMask(Mask::ViewMinXMargin);
        card.addSubview(&choose);
        let text_w = CARD - 68.0 - choose.frame().size.width - 32.0;
        let name = text(&card, "", &medium(15.0), &t1(), 68.0, 4.0 + 13.0, text_w, left(), mtm);
        name.setAutoresizingMask(Mask::ViewWidthSizable);
        let files = text(&card, "", &regular(12.5), &t2(), 68.0, 4.0 + 35.0, text_w, left(), mtm);
        files.setAutoresizingMask(Mask::ViewWidthSizable);
        // A chosen folder that means moving the files: the size, the restart and the confirm.
        let pending = FlippedView::new(rect(0.0, 4.0 + HOME_ROW, CARD, HOME_ROW), mtm);
        pending.setAutoresizingMask(Mask::ViewWidthSizable);
        pending.addSubview(&image_view(rect(24.0, (HOME_ROW - 24.0) / 2.0, 24.0, 24.0), symbol("arrow.right.circle.fill", 20.0, 0.0), Some(&blue()), mtm));
        let confirm = Pad::button("Move and Restart", true, true, 0.0, target, sel!(setupConfirmMove:), mtm);
        confirm.setFrameOrigin(NSPoint::new(CARD - 16.0 - confirm.frame().size.width, (HOME_ROW - 28.0) / 2.0));
        confirm.setAutoresizingMask(Mask::ViewMinXMargin);
        pending.addSubview(&confirm);
        let line_w = CARD - 68.0 - confirm.frame().size.width - 32.0;
        let pending_line = text(&pending, "", &medium(14.0), &t1(), 68.0, 13.0, line_w, left(), mtm);
        pending_line.setAutoresizingMask(Mask::ViewWidthSizable);
        let restart = text(&pending, "Heimdall restarts to move them.", &regular(12.5), &t2(), 68.0, 35.0, line_w, left(), mtm);
        restart.setAutoresizingMask(Mask::ViewWidthSizable);
        pending.setHidden(true);
        card.addSubview(&pending);
        let error = text(&card, "", &regular(12.5), &hex(ORANGE, 1.0), 16.0, 0.0, CARD - 32.0, left(), mtm);
        error.setAutoresizingMask(Mask::ViewWidthSizable);
        error.setHidden(true);
        let band = Band::wrap(doc, &card, H1_Y + 74.0, CARD, SIDE, mtm);
        frame.set_height(H1_Y + 74.0 + 8.0 + 2.0 * HOME_ROW + 34.0);
        Self { frame, band, card, icon, name, files, pending, pending_line, error }
    }

    pub(super) fn sync(&self, home: &HomeState) {
        // A folder that is not there yet (a sample in renders) still reads as a folder.
        let icon = if home.home.is_dir() { Some(app_icon(&home.home)) } else { NSImage::imageNamed(unsafe { objc2_app_kit::NSImageNameFolder }) };
        self.icon.setImage(icon.as_deref());
        // The folder's name, as Finder shows it; the full path on hover.
        let name = home.home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tilde(&home.home));
        self.name.setStringValue(&ns(&name));
        self.name.setToolTip(Some(&ns(&home.home.to_string_lossy())));
        self.files.setStringValue(&ns(&format!("My files are in {}", tilde(&home.data))));
        let mut h = 8.0 + HOME_ROW;
        let mut lines = vec![];
        match &home.pending {
            Some(m) => {
                self.pending_line.setStringValue(&ns(&format!("Move {} to {}", size_text(m.bytes), tilde(&m.to))));
                self.pending.setHidden(false);
                lines.push(4.0 + HOME_ROW);
                h += HOME_ROW;
            }
            None => self.pending.setHidden(true),
        }
        self.error.setStringValue(&ns(home.error.as_deref().unwrap_or("")));
        self.error.setHidden(home.error.is_none());
        if home.error.is_some() {
            let f = self.error.frame();
            self.error.setFrameOrigin(NSPoint::new(f.origin.x, h - 4.0 + ((34.0 - f.size.height) / 2.0).round() - 4.0));
            lines.push(h - 4.0);
            h += 30.0;
        }
        self.card.set_lines(lines, 16.0);
        self.band.set_height(h);
    }
}

// ---- the status lists: T3 Code and the coding agents (`.acts`) ----

pub(super) struct ActRow {
    pub row: Retained<FlippedView>,
    pub icon: Retained<NSImageView>,
    pub name: Retained<NSTextField>,
    pub shield: Retained<NSImageView>,
    pub state: Retained<NSTextField>,
    pub check: Retained<NSImageView>,
    pub spinner: Retained<NSProgressIndicator>,
    pub button: Retained<Pad>,
}

const ACTS: f64 = 640.0;

fn act_row(card: &NSView, button: &str, primary: bool, target: &AnyObject, action: objc2::runtime::Sel, mtm: MainThreadMarker) -> ActRow {
    let row = FlippedView::new(rect(0.0, 0.0, ACTS, ACT_ROW), mtm);
    row.setAutoresizingMask(Mask::ViewWidthSizable);
    let icon = image_view(rect(14.0, (ACT_ROW - 30.0) / 2.0, 30.0, 30.0), None, Some(&t1()), mtm);
    row.addSubview(&icon);
    let font = medium(14.5);
    let name = text(&row, "", &font, &t1(), 54.0, ((ACT_ROW - line_height(&font)) / 2.0).round(), 300.0, left(), mtm);
    let shield = image_view(rect(0.0, (ACT_ROW - 16.0) / 2.0, 16.0, 16.0), symbol("xmark.shield.fill", 12.0, 0.0), Some(&hex(ORANGE, 1.0)), mtm);
    shield.setHidden(true);
    row.addSubview(&shield);
    let state = text(&row, "", &regular(13.5), &t2(), 0.0, 0.0, 0.0, right(), mtm);
    let check = check_image(mtm);
    row.addSubview(&check);
    let spinner = spinner(rect(0.0, 0.0, 16.0, 16.0), mtm);
    row.addSubview(&spinner);
    let button = Pad::button(button, primary, true, 0.0, target, action, mtm);
    row.addSubview(&button);
    card.addSubview(&row);
    ActRow { row, icon, name, shield, state, check, spinner, button }
}

impl ActRow {
    /// Places the right side (button, state words, check or spinner) and gives the name what is left.
    fn lay(&self, name: &str, dim: Option<&str>) {
        let w = self.row.frame().size.width;
        let left_edge = lay_right(&[view(&self.button), view(&self.state), view(&self.check), view(&self.spinner)], w - 14.0, ACT_ROW, 8.0);
        // `.name .dim`: the version after the name, quieter.
        let s = match dim {
            Some(d) => {
                let full = format!("{name}  {d}");
                let base = super::super::util::attributed(&full, &medium(14.5), &t1());
                let attr = objc2_foundation::NSMutableAttributedString::initWithAttributedString(objc2_foundation::NSMutableAttributedString::alloc(), &base);
                let start = name.encode_utf16().count() + 2;
                let range = objc2_foundation::NSRange::new(start, d.encode_utf16().count());
                let (dim, font) = (t3(), regular(14.5));
                unsafe {
                    attr.addAttribute_value_range(objc2_app_kit::NSForegroundColorAttributeName, AsRef::<AnyObject>::as_ref(&*dim), range);
                    attr.addAttribute_value_range(objc2_app_kit::NSFontAttributeName, AsRef::<AnyObject>::as_ref(&*font), range);
                }
                self.name.setAttributedStringValue(&attr);
                full
            }
            None => {
                self.name.setStringValue(&ns(name));
                name.to_string()
            }
        };
        let _ = s;
        let x = 54.0;
        let f = self.name.frame();
        let natural = self.name.attributedStringValue().size().width.ceil() + 4.0;
        let room = (left_edge - 10.0 - x).max(40.0);
        self.name.setFrame(rect(x, f.origin.y, natural.min(room), f.size.height));
        let nf = self.name.frame();
        self.shield.setFrameOrigin(NSPoint::new(nf.origin.x + nf.size.width + 4.0, ((ACT_ROW - 16.0) / 2.0).round()));
    }

    fn set_state(&self, words: Option<(&str, Retained<NSColor>)>, done: bool, working: bool, button: Option<&str>) {
        match words {
            Some((w, color)) => {
                self.state.setHidden(false);
                retext(&self.state, w, true);
                self.state.setTextColor(Some(&color));
            }
            None => self.state.setHidden(true),
        }
        self.check.setHidden(!done);
        self.spinner.setHidden(!working);
        if working { unsafe { self.spinner.startAnimation(None) } } else { unsafe { self.spinner.stopAnimation(None) } }
        match button {
            Some(title) => {
                self.button.setHidden(false);
                self.button.retitle(title, 0.0);
            }
            None => self.button.setHidden(true),
        }
    }
}

/// Lays visible rows top-down in a card; returns the card's height.
fn stack_rows(card: &Plate, rows: &[&ActRow]) -> f64 {
    let mut y = 4.0;
    let mut lines = vec![];
    for (i, r) in rows.iter().filter(|r| !r.row.isHidden()).enumerate() {
        if i > 0 {
            lines.push(y);
        }
        let f = r.row.frame();
        r.row.setFrame(rect(0.0, y, f.size.width, ACT_ROW));
        y += ACT_ROW;
    }
    card.set_lines(lines, 54.0);
    y + 4.0
}

pub(super) struct T3Page {
    actions: Vec<ActRow>,
    reply: Retained<NSTextField>,
    pub frame: Frame,
    pub band: Retained<Band>,
    pub card: Retained<Plate>,
    pub found: ActRow,
    pub install: ActRow,
    pub connect: ActRow,
    /// ---- public-t3 ---- Open T3 Code (the public edition): shown while T3 Code has no agent account
    /// (`T3Setup::no_account`: "Sign in to an agent in T3 Code") or does not answer (`T3Setup::silent`).
    pub account: ActRow,
    /// ---- pub1204 custom ---- Your own model server (the relay-only edition, once T3 Code is connected): opens the
    /// Custom Provider panel; "Connected" with the server's host once OpenCode holds one.
    pub custom: ActRow,
    /// Dedicated Muse Glimmer 1.5 + Splash recommendation card (Toby, 22 Dec 10:37: sole local model recommendation).
    pub local_band: Retained<Band>,
    pub local_card: Retained<Plate>,
    pub local_status: Retained<NSTextField>,
    pub local_connect: Retained<Pad>,
    pub local_copy: Retained<Pad>,
    // ---- t3native ---- The agent harnesses Heimdall writes its MCP entry into, and the picked one's by-hand command.
    // Hidden while the app lists none (the personal and public editions).
    pub harness_band: Retained<Band>,
    pub harness_card: Retained<Plate>,
    /// The picked row's quiet fill, behind it in the card.
    pub harness_pick: Retained<Plate>,
    pub harness_rows: Vec<ActRow>,
    /// A transparent button over each row's name: a click picks that harness (its command shows below).
    pub harness_pickers: Vec<Retained<objc2_app_kit::NSButton>>,
    pub command_band: Retained<Band>,
    pub command_card: Retained<Plate>,
    pub command: Retained<NSTextField>,
    /// `T3Setup::note` under the command: why Continue waits, or what a Write failed on (review 20 Nov, F15).
    pub note: Retained<NSTextField>,
}

// ---- t3native ----
/// Setup ▸ Connect T3 Code's harness rows: one per `harness::MCP_HARNESSES` (Claude Code, Codex, Grok, Antigravity,
/// OpenCode), of which the app lists those T3 Code finds here.
pub(super) const HARNESS_MCP_SLOTS: usize = 7;
/// Added to a row's index in the tag of the transparent button over its name (a pick, not a Write).
pub(crate) const HARNESS_PICK: usize = 100;
/// Between the T3 card and the harness card, and the harness card and the command.
const T3_GAP: f64 = 10.0;
const COMMAND_PAD: f64 = 14.0;

/// The harness whose command shows: the one picked (by a click on it or its Write), else the first not written yet,
/// else the first; `None` with no rows.
pub(crate) fn harness_shown(rows: &[HarnessMcpRow], picked: Option<&str>) -> Option<usize> {
    picked.and_then(|id| rows.iter().position(|r| r.id == id))
        .or_else(|| rows.iter().position(|r| !r.written))
        .or((!rows.is_empty()).then_some(0))
}

/// T3 Code's connect row: dimmed until T3 Code is here (the prototype's pending rows), then Connect, then done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectRow {
    Pending,
    Ask,
    Done,
}

/// The T3 Code list's rows as words: (found line, its version, its state), whether the install row shows and what it
/// says, whether the connect row shows and whether it is done.
pub(crate) struct T3Rows {
    pub found: String,
    pub version: Option<String>,
    pub found_ok: bool,
    pub found_warning: Option<&'static str>,
    pub install: Option<(Option<String>, Option<String>, Option<&'static str>)>,
    pub connect: ConnectRow,
}

pub(crate) fn t3_rows(t3: &T3Setup) -> T3Rows {
    let ready = t3.ready();
    let (found, version, found_ok, found_warning) = match &t3.found {
        Some(app) => (format!("Found {}", app.name), Some(app.version.clone()), app.supports_v2, (!app.supports_v2).then_some("Needs 0.1.0 or later")),
        None => ("T3 Code isn’t installed yet".into(), None, false, None),
    };
    // (working stage, failure, button)
    let install = (!ready).then(|| match &t3.install {
        T3Install::Working(stage) => (Some(stage.clone()), None, None),
        T3Install::Failed(why) => (None, Some(why.clone()), Some("Download Page")),
        T3Install::Idle => (None, None, Some("Install")),
    });
    T3Rows { found, version, found_ok, found_warning, install, connect: if !ready { ConnectRow::Pending } else if t3.connect_allowed { ConnectRow::Done } else { ConnectRow::Ask } }
}

impl T3Page {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, &SetupStep::T3.title(""), 28.0, H1_Y, mtm);
        let card = Plate::card(rect(0.0, 0.0, ACTS, 8.0 + 3.0 * ACT_ROW), mtm);
        let found = act_row(&card, "Install", false, target, sel!(setupT3:), mtm);
        let install = act_row(&card, "Install", false, target, sel!(setupT3:), mtm);
        badge_icon(&install.row, "arrow.down.circle.fill", BLUE, 14.0, (ACT_ROW - 28.0) / 2.0, 28.0, mtm);
        install.icon.setHidden(true);
        let connect = act_row(&card, "Connect", true, target, sel!(setupT3:), mtm);
        badge_icon(&connect.row, "point.3.connected.trianglepath.dotted", GREEN, 14.0, (ACT_ROW - 28.0) / 2.0, 28.0, mtm);
        connect.icon.setHidden(true);
        let account = act_row(&card, "Open T3 Code", false, target, sel!(setupT3Account:), mtm);
        badge_icon(&account.row, "person.crop.circle.badge.exclamationmark", ORANGE, 14.0, (ACT_ROW - 28.0) / 2.0, 28.0, mtm);
        account.icon.setHidden(true);
        account.row.setHidden(true);
        let custom = act_row(&card, "Connect…", false, target, sel!(setupCustom:), mtm);
        badge_icon(&custom.row, "server.rack", TEAL, 14.0, (ACT_ROW - 28.0) / 2.0, 28.0, mtm);
        custom.icon.setHidden(true);
        custom.row.setHidden(true);
        let action_specs = [
            ("person.circle.fill", BLUE),
            ("clock.fill", INDIGO),
            ("person.badge.plus", TEAL),
            ("arrow.clockwise", ORANGE),
            ("bubble.left.fill", PURPLE),
            ("info.circle.fill", 0x636366),
        ];
        let actions = action_specs
            .iter().enumerate().map(|(i, (icon, tint))| {
                let row = act_row(&card, "Choose…", false, target, sel!(setupT3Options:), mtm);
                row.button.setTag(i as isize);
                badge_icon(&row.row, icon, *tint, 14.0, (ACT_ROW - 28.0) / 2.0, 28.0, mtm);
                row.icon.setHidden(true);
                row.row.setHidden(true);
                row
            }).collect();
        let reply = NSTextField::wrappingLabelWithString(&ns(""), mtm);
        reply.setFont(Some(&regular(13.5)));
        reply.setTextColor(Some(&t1()));
        reply.setSelectable(true);
        reply.setHidden(true);
        doc.addSubview(&reply);
        let band = Band::wrap(doc, &card, 58.0, ACTS, SIDE, mtm);
        frame.set_height(58.0 + 8.0 + 3.0 * ACT_ROW);

        // Quiet secondary disclosure for advanced users who want a local or custom model (NEVER recommended to beginners — Toby, 24 Dec 01:12).
        let local_h = 44.0;
        let local_card = Plate::card(rect(0.0, 0.0, ACTS, local_h), mtm);
        let local_status = text(&local_card, "Advanced \u{b7} Use a local or custom model instead", &regular(13.0), &t2(), 16.0, 13.0, 380.0, left(), mtm);
        local_status.setAutoresizingMask(Mask::ViewWidthSizable);
        let local_copy = Pad::button("Copy Local Prompt", false, true, 0.0, target, sel!(setupCopyLocalPrompt:), mtm);
        local_copy.setHidden(true);
        let local_connect = Pad::button("Set Up…", false, true, 0.0, target, sel!(setupCustom:), mtm);
        let lc_w = local_connect.frame().size.width;
        local_connect.setFrameOrigin(NSPoint::new(ACTS - 14.0 - lc_w, 8.0));
        local_connect.setAutoresizingMask(Mask::ViewMinXMargin);
        local_card.addSubview(&local_copy);
        local_card.addSubview(&local_connect);
        let local_band = Band::wrap(doc, &local_card, CONTENT_Y + 8.0 + 3.0 * ACT_ROW + 12.0, ACTS, SIDE, mtm);
        local_band.setHidden(true);
        // ---- t3native ---- The harness card and the command under it, placed by `sync`.
        let harness_card = Plate::card(rect(0.0, 0.0, ACTS, 8.0 + HARNESS_MCP_SLOTS as f64 * ACT_ROW), mtm);
        let harness_pick = Plate::new(rect(4.0, 4.0, ACTS - 8.0, ACT_ROW), 8.0, mtm);
        harness_pick.set_fill(Some(white(0.05)));
        harness_pick.setAutoresizingMask(Mask::ViewWidthSizable);
        harness_card.addSubview(&harness_pick);
        let mut harness_rows = vec![];
        let mut harness_pickers = vec![];
        for i in 0..HARNESS_MCP_SLOTS {
            let row = act_row(&harness_card, "Write", false, target, sel!(setupHarness:), mtm);
            row.button.setTag(i as isize);
            let picker = objc2_app_kit::NSButton::new(mtm);
            picker.setTransparent(true);
            picker.setBordered(false);
            picker.setTitle(&objc2_foundation::NSString::from_str(""));
            picker.setTag((HARNESS_PICK + i) as isize);
            unsafe {
                picker.setTarget(Some(target));
                picker.setAction(Some(sel!(setupHarness:)));
            }
            picker.setFrame(rect(0.0, 0.0, ACTS / 2.0, ACT_ROW));
            row.row.addSubview(&picker);
            harness_rows.push(row);
            harness_pickers.push(picker);
        }
        let harness_band = Band::wrap(doc, &harness_card, CONTENT_Y, ACTS, SIDE, mtm);
        harness_band.setHidden(true);
        let command_card = Plate::card(rect(0.0, 0.0, ACTS, 40.0), mtm);
        let command = NSTextField::wrappingLabelWithString(&objc2_foundation::NSString::from_str(""), mtm);
        command.setFont(Some(&objc2_app_kit::NSFont::monospacedSystemFontOfSize_weight(12.0, 0.0)));
        command.setTextColor(Some(&t1()));
        command.setSelectable(true);
        command.setEditable(false);
        command.setFrame(rect(COMMAND_PAD, COMMAND_PAD - 2.0, ACTS - 2.0 * COMMAND_PAD, 16.0));
        command.setAutoresizingMask(Mask::ViewWidthSizable);
        command_card.addSubview(&command);
        let command_band = Band::wrap(doc, &command_card, CONTENT_Y, ACTS, SIDE, mtm);
        command_band.setHidden(true);
        let note = text(doc, "", &regular(12.5), &hex(ORANGE, 1.0), 0.0, CONTENT_Y, W, NSTextAlignment::Center, mtm);
        note.setAutoresizingMask(Mask::ViewWidthSizable);
        note.setHidden(true);
        Self { actions, reply, frame, band, card, found, install, connect, account, custom, local_band, local_card, local_status, local_connect, local_copy, harness_band, harness_card, harness_pick, harness_rows, harness_pickers, command_band, command_card, command, note }
    }

    /// The harness card and the command (Heimdall T3; hidden while the app lists no harness): each row's mark, name,
    /// written or not and its Write; the picked row lit, its command in the selectable monospace field.
    fn sync_harnesses(&self, rows: &[HarnessMcpRow], picked: Option<&str>, below: f64) -> f64 {
        let shown = !rows.is_empty();
        // In public builds, keep raw ~/.codex/config.toml out of the default newcomer screen unless a harness is picked
        // or the build is personal t3native.
        let show_cmd = shown && (!cfg!(feature = "public") || picked.is_some());
        self.harness_band.setHidden(!shown);
        self.command_band.setHidden(!show_cmd);
        if !shown {
            for r in &self.harness_rows { r.set_state(None, false, false, None); }
            return below;
        }
        for (n, r) in self.harness_rows.iter().enumerate() {
            let entry = rows.get(n);
            r.row.setHidden(entry.is_none());
            let Some(h) = entry else { continue };
            r.icon.setImage(mark_image(harness_mark(&h.label), 16.0).as_deref());
            r.icon.setContentTintColor(Some(&t1()));
            // Render 32px @2x bundled provider marks at exact 16x16pt native Retina size (zero soft upscaling, `E1`).
            r.icon.setFrame(rect(20.0, ((ACT_ROW - 16.0) / 2.0).round(), 16.0, 16.0));
            if h.written {
                r.set_state(Some(("Connected", hex(GREEN, 1.0))), true, false, None);
            } else {
                r.set_state(Some(("Ready to link", t3())), false, false, Some("Connect"));
            }
            r.lay(&h.label, None);
        }
        let list: Vec<&ActRow> = self.harness_rows.iter().collect();
        let h = stack_rows(&self.harness_card, &list);
        let y = below + T3_GAP;
        self.harness_band.setFrameOrigin(NSPoint::new(0.0, y));
        self.harness_band.set_height(h);
        let at = harness_shown(rows, picked);
        if let Some(f) = at.and_then(|i| self.harness_rows.get(i)).map(|r| r.row.frame()) {
            self.harness_pick.setFrame(rect(4.0, f.origin.y + 2.0, self.harness_card.frame().size.width - 8.0, ACT_ROW - 4.0));
        }
        // Only highlight a selected harness row when the manual CLI config panel is open (prevents stray highlight box).
        self.harness_pick.setHidden(at.is_none() || !show_cmd);
        // Each picker covers the row up to its state words, never its button.
        for (r, p) in self.harness_rows.iter().zip(&self.harness_pickers) {
            let right = [view(&r.button), view(&r.state), view(&r.check)].iter().filter(|v| !v.isHidden()).map(|v| v.frame().origin.x).fold(r.row.frame().size.width, f64::min);
            p.setFrame(rect(0.0, 0.0, (right - 8.0).max(0.0), ACT_ROW));
        }
        let command = at.map(|i| rows[i].command.as_str()).unwrap_or_default();
        self.command.setStringValue(&objc2_foundation::NSString::from_str(command));
        let width = self.command_card.frame().size.width - 2.0 * COMMAND_PAD;
        self.command.setPreferredMaxLayoutWidth(width);
        let text_h = self.command.fittingSize().height.ceil().max(16.0);
        self.command.setFrame(rect(COMMAND_PAD, COMMAND_PAD, width, text_h));
        if show_cmd {
            let cy = y + h + 12.0;
            self.command_band.setFrameOrigin(NSPoint::new(0.0, cy));
            self.command_band.set_height(text_h + 2.0 * COMMAND_PAD);
            cy + text_h + 2.0 * COMMAND_PAD
        } else {
            y + h
        }
    }

    pub(super) fn sync(&self, state: &T3Setup, picked: Option<&str>) {
        let t3 = state;
        let rows = t3_rows(t3);
        let done = rows.connect == ConnectRow::Done;
        // Always show T3 Code's real official app icon (never a generic SF Symbol).
        self.found.icon.setImage(t3_app_icon(t3.found.as_ref()).as_deref());
        self.found.icon.setContentTintColor(None);

        let public = crate::RELAY_ONLY && cfg!(feature = "public");
        let warning = rows.found_warning.map(|w| (w, hex(ORANGE, 1.0)));
        let update = state.onboarding.update.as_deref();

        if done {
            // Connected: single clean T3 Code status row (zero redundant "Found" + "Connect" double rows).
            self.found.set_state(Some(("Connected", hex(GREEN, 1.0))), true, false, None);
            self.found.name.setTextColor(Some(&t1()));
            self.found.lay(&rows.found, rows.version.as_deref());
            self.install.row.setHidden(true);
            self.install.set_state(None, false, false, None);
            self.connect.row.setHidden(true);
            self.connect.set_state(None, false, false, None);
        } else if t3.ready() {
            // T3 Code found & ready: single row with direct "Connect T3 Code" button (brings in detected logins automatically).
            self.found.set_state(warning.or_else(|| update.map(|s| (s, t2()))), false, false, Some("Connect T3 Code"));
            self.found.button.set_look(Look::Button { title: "Connect T3 Code".into(), primary: true, small: true });
            self.found.button.fit(0.0);
            self.found.name.setTextColor(Some(&t1()));
            self.found.lay(&rows.found, rows.version.as_deref());
            self.install.row.setHidden(true);
            self.install.set_state(None, false, false, None);
            self.connect.row.setHidden(true);
            self.connect.set_state(None, false, false, None);
        } else {
            // T3 Code missing or too old: clean one-click "Install & Connect T3 Code" row.
            let (working, failed, btn_label) = match &t3.install {
                T3Install::Working(stage) => (Some(stage.as_str()), None, None),
                T3Install::Failed(why) => (None, Some(why.as_str()), Some("Download Page")),
                T3Install::Idle => (None, None, Some("Install & Connect T3 Code")),
            };
            let words = working.map(|w| (w, t2())).or(failed.map(|f| (f, hex(ORANGE, 1.0)))).or(warning);
            self.found.set_state(words, false, working.is_some(), btn_label);
            if let Some(lbl) = btn_label {
                self.found.button.set_look(Look::Button { title: lbl.into(), primary: failed.is_none(), small: true });
                self.found.button.fit(0.0);
            }
            self.found.name.setTextColor(Some(&t1()));
            let headline = if t3.found.is_some() { rows.found.as_str() } else { "T3 Code" };
            let detail = if t3.found.is_some() { rows.version.as_deref() } else { Some("Links your logged-in coding agents automatically") };
            self.found.lay(headline, detail);
            self.install.row.setHidden(true);
            self.install.set_state(None, false, false, None);
            self.connect.row.setHidden(true);
            self.connect.set_state(None, false, false, None);
        }

        // ---- public-t3 ---- connected, but no agent account in T3 Code: what to do, and its button.
        let no_account = state.no_account.is_some() && done;
        self.account.row.setHidden(!no_account && !state.silent());
        if no_account {
            self.account.set_state(Some(("No agent", hex(ORANGE, 1.0))), false, false, Some("Open T3 Code"));
            self.account.lay("Sign in to an agent in T3 Code", None);
        } else if state.silent() {
            self.account.set_state(None, false, false, Some("Open T3 Code"));
            self.account.lay("T3 Code isn\u{2019}t answering", None);
        } else {
            self.account.set_state(None, false, false, None);
        }

        let custom = crate::RELAY_ONLY && done && !public;
        self.custom.row.setHidden(!custom);
        match state.custom.as_deref().filter(|_| custom) {
            Some(host) => {
                self.custom.set_state(Some(("Connected", hex(GREEN, 1.0))), true, false, Some("Change…"));
                self.custom.lay("Your own model server", Some(host));
            }
            None if custom => {
                self.custom.set_state(None, false, false, Some("Connect…"));
                self.custom.lay("Your own model server", None);
            }
            None => self.custom.set_state(None, false, false, None),
        }

        let o = &state.onboarding;
        let has_routes = done && !o.routes.is_empty();
        let failed = done && (state.silent() || state.no_account.is_some()) && !state.repaired();
        let mut list = vec![&self.found, &self.install, &self.connect, &self.account];
        for (i, row) in self.actions.iter().enumerate() {
            // Keep Connect AI clean and uncluttered: hide noisy "Add provider" and "Unofficial companion" boilerplate rows.
            let (shown, name, detail, button) = match i {
                0 => (has_routes, "Main Agent", o.main.as_deref().or(Some("Automatic")), Some("Choose…")),
                1 => (has_routes, "Background Tasks", o.background.as_deref().or(Some("Default")), Some("Choose…")),
                3 => (failed, "Check connection", Some("May take a moment on local models"), Some("Check Again")),
                4 => (o.link.is_some() || (failed && has_routes), "Troubleshoot in T3 Code", o.main.as_deref(), if o.link.is_some() { Some("Open Chat") } else if o.busy { None } else { Some("Ask…") }),
                _ => (false, "", None, None),
            };
            row.row.setHidden(!public || !shown);
            row.set_state(None, false, public && shown && i == 4 && o.busy, button);
            if shown {
                row.lay(name, detail);
            }
            if i == 3 { list.push(&self.custom); }
            list.push(row);
        }
        let h = stack_rows(&self.card, &list);
        self.band.set_height(h);
        let y = 58.0 + h;
        // Show ALL supported harnesses with their real official icons right under T3 Code.
        let mut bottom = self.sync_harnesses(&state.harness_mcp, picked, y);

        // Remove the clunky "Advanced · Use a local or custom model instead" banner (Toby, 24 Dec 01:51).
        // Only show the custom server row if the user has already configured a custom/local endpoint.
        let show_local = public && state.custom.is_some();
        self.local_band.setHidden(!show_local);
        if let Some(host) = state.custom.as_deref().filter(|_| show_local) {
            self.local_band.setFrameOrigin(NSPoint::new(0.0, bottom + 10.0));
            self.local_status.setStringValue(&ns(&format!("Local / custom model \u{b7} {host}")));
            self.local_status.setTextColor(Some(&hex(GREEN, 1.0)));
            self.local_connect.retitle("Change…", 0.0);
            let w = self.local_card.frame().size.width;
            let lc_w = self.local_connect.frame().size.width;
            self.local_connect.setFrameOrigin(NSPoint::new(w - 14.0 - lc_w, 8.0));
            bottom += 10.0 + self.local_band.frame().size.height;
        }
        self.reply.setHidden(o.reply.is_none());
        if let Some(reply) = &o.reply {
            let width = self.card.frame().size.width - 28.0;
            self.reply.setStringValue(&ns(reply));
            self.reply.setPreferredMaxLayoutWidth(width);
            let height = self.reply.fittingSize().height.ceil();
            self.reply.setFrame(rect((self.frame.doc.frame().size.width - width) / 2.0, bottom + 10.0, width, height));
            bottom += height + 10.0;
        }
        let note = state.note.as_deref().filter(|_| crate::RELAY_ONLY || !state.harness_mcp.is_empty());
        self.note.setStringValue(&ns(note.unwrap_or("")));
        self.note.setHidden(note.is_none());
        if note.is_some() {
            let f = self.note.frame();
            self.note.setFrameOrigin(NSPoint::new(f.origin.x, bottom + 10.0));
            bottom += 10.0 + f.size.height;
        }
        if crate::RELAY_ONLY || !state.harness_mcp.is_empty() { self.frame.set_height(bottom + 12.0); }
    }
}

/// The most harnesses `harness::ensure` finds: Claude Code, T3 Code, Codex, OpenCode, Grok.
pub(super) const HARNESS_SLOTS: usize = 5;
pub(super) const DENY_LINES: usize = 4;
const DENY_ROW: f64 = 28.0;

/// A harness's mark: the provider's own where Heimdall ships it, else a symbol.
fn harness_mark(name: &str) -> &'static str {
    match name {
        "Claude Code" => "anthropic",
        "Codex" => "codex",
        "OpenCode" => "opencode",
        "Grok" => "grok",
        "Antigravity" => "antigravity",
        "Muse" | "Muse Code" => "muse",
        "T3 Code" => "point.3.connected.trianglepath.dotted",
        _ => "terminal",
    }
}

pub(super) struct HarnessPage {
    pub frame: Frame,
    pub band: Retained<Band>,
    pub card: Retained<Plate>,
    pub rows: Vec<ActRow>,
    pub none: ActRow,
    pub deny_band: Retained<Band>,
    pub deny: Vec<(Retained<NSImageView>, Retained<NSTextField>)>,
}

impl HarnessPage {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, &SetupStep::Harnesses.title(""), 28.0, H1_Y, mtm);
        let card = Plate::card(rect(0.0, 0.0, ACTS, 8.0 + HARNESS_SLOTS as f64 * ACT_ROW), mtm);
        let rows: Vec<ActRow> = (0..HARNESS_SLOTS).map(|_| act_row(&card, "", false, target, sel!(setupNothing:), mtm)).collect();
        let none = act_row(&card, "", false, target, sel!(setupNothing:), mtm);
        none.icon.setImage(None);
        none.icon.setHidden(true);
        none.set_state(None, false, false, None);
        none.name.setTextColor(Some(&t2()));
        none.lay("None on this Mac", None);
        let band = Band::wrap(doc, &card, CONTENT_Y, ACTS, SIDE, mtm);
        // The deny list, in two columns under the list.
        let deny_card = Plate::card(rect(0.0, 0.0, ACTS, 12.0 + 2.0 * DENY_ROW), mtm);
        let mut deny = vec![];
        for i in 0..DENY_LINES {
            let (col, line) = (i / 2, i % 2);
            let x = 16.0 + col as f64 * ACTS / 2.0;
            let y = 6.0 + line as f64 * DENY_ROW;
            let icon = image_view(rect(x, y + (DENY_ROW - 16.0) / 2.0, 16.0, 16.0), symbol("xmark.shield.fill", 12.0, 0.0), Some(&hex(ORANGE, 1.0)), mtm);
            deny_card.addSubview(&icon);
            let font = regular(12.5);
            let label = text(&deny_card, "", &font, &t2(), x + 24.0, y + ((DENY_ROW - line_height(&font)) / 2.0).round(), ACTS / 2.0 - 48.0, left(), mtm);
            if col == 1 {
                icon.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
                label.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
            }
            deny.push((icon, label));
        }
        let deny_band = Band::wrap(doc, &deny_card, CONTENT_Y + 8.0 + HARNESS_SLOTS as f64 * ACT_ROW + 12.0, ACTS, SIDE, mtm);
        frame.set_height(CONTENT_Y + 8.0 + HARNESS_SLOTS as f64 * ACT_ROW + 12.0 + 12.0 + 2.0 * DENY_ROW);
        Self { frame, band, card, rows, none, deny_band, deny }
    }

    pub(super) fn sync(&self, harnesses: &HarnessSetup) {
        for (n, row) in self.rows.iter().enumerate() {
            let entry = harnesses.rows.get(n);
            row.row.setHidden(entry.is_none());
            let Some(h) = entry else { continue };
            row.icon.setImage(mark_image(harness_mark(&h.name), 18.0).as_deref());
            row.icon.setContentTintColor(Some(&t1()));
            row.shield.setHidden(!h.guarded);
            row.set_state(Some(if h.ready { ("Never asks", t1()) } else { ("Asks first", t3()) }), h.ready, false, None);
            row.lay(&h.name, None);
        }
        self.none.row.setHidden(!harnesses.rows.is_empty());
        let mut list: Vec<&ActRow> = self.rows.iter().collect();
        list.push(&self.none);
        let h = stack_rows(&self.card, &list);
        self.band.set_height(h);
        // Shown only when a guarded harness is: the others are not held to it.
        let guarded = harnesses.rows.iter().any(|r| r.guarded);
        self.deny_band.setHidden(!guarded || harnesses.deny.is_empty());
        let f = self.deny_band.frame();
        self.deny_band.setFrameOrigin(NSPoint::new(f.origin.x, CONTENT_Y + h + 12.0));
        for (n, (icon, label)) in self.deny.iter().enumerate() {
            let item = harnesses.deny.get(n);
            icon.setHidden(item.is_none());
            label.setHidden(item.is_none());
            label.setStringValue(&ns(item.map_or("", String::as_str)));
        }
    }
}

// ---- Do you want dictation with Vella? ----

/// What the Vella page offers: the add tile's words, and whether "Not now" is a choice (only while Vella is missing).
pub(crate) fn vella_tiles(vella: &VellaSetup) -> (&'static str, bool) {
    if vella.found.is_some() {
        ("Use it", false)
    } else if vella.brew {
        ("Add Vella", true)
    } else {
        ("Get Vella…", true)
    }
}

pub(super) struct VellaPage {
    pub frame: Frame,
    pub add: Retained<Pad>,
    pub not_now: Retained<Pad>,
    pub icon: Retained<NSImageView>,
    pub icon_plate: Retained<Plate>,
    pub status: Retained<NSTextField>,
    pub spinner: Retained<NSProgressIndicator>,
    /// Under the card: the install's stage beside the spinner, or why it failed.
    pub progress: Retained<NSTextField>,
    pub diagram_icon: Retained<NSImageView>,
    pub diagram_heimdall: Retained<AppTile>,
    pub card: Retained<Plate>,
}

const VELLA_HEAD: f64 = 80.0;
/// Vella 2.1.2 on disk (`du`, 4 Nov 2026, the same units as Parakeet's and Phonon S's sizes).
pub(crate) const VELLA_SIZE: &str = "32 MB";
const VELLA_DIAGRAM: f64 = 74.0;

impl VellaPage {
    pub(super) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, &SetupStep::Vella.title(""), 28.0, H1_Y, mtm);
        let strip = FlippedView::new(rect(0.0, 0.0, 2.0 * TILE.0 + 10.0, TILE.1), mtm);
        let add = Pad::new(rect(0.0, 0.0, TILE.0, TILE.1), Look::Tile { image: None, image_side: 30.0, title: "Add Vella".into(), caption: None }, target, sel!(setupVella:), 0, mtm);
        let not_now = Pad::new(rect(TILE.0 + 10.0, 0.0, TILE.0, TILE.1), Look::Tile { image: symbol("minus", 18.0, 0.0), image_side: 22.0, title: "Not now".into(), caption: None }, target, sel!(setupVella:), 1, mtm);
        strip.addSubview(&add);
        strip.addSubview(&not_now);
        centred(&strip, doc, CONTENT_Y);
        let card = Plate::card(rect(0.0, 0.0, CARD, VELLA_HEAD + VELLA_DIAGRAM), mtm);
        // `.addon-head`: the app's icon, its name and line, and its state at the right.
        let icon_plate = Plate::new(rect(16.0, 14.0, 52.0, 52.0), 12.0, mtm);
        icon_plate.set_fill(Some(hex(0x141418, 1.0)));
        icon_plate.set_ring(Some((white(0.12), 0.5)));
        let glyph = image_view(rect(12.0, 12.0, 28.0, 28.0), symbol("waveform", 22.0, 0.0), Some(&hex(0xB9A8FF, 1.0)), mtm);
        icon_plate.addSubview(&glyph);
        card.addSubview(&icon_plate);
        let icon = image_view(rect(16.0, 14.0, 52.0, 52.0), None, None, mtm);
        card.addSubview(&icon);
        let head = text(&card, "Dictate into any app using the same speech model.", &semibold(15.0), &t1(), 82.0, 20.0, CARD - 82.0 - 150.0, left(), mtm);
        head.setAutoresizingMask(Mask::ViewWidthSizable);
        let line = text(&card, "A dictation app: hold a key and talk into any text field.", &regular(13.0), &t2(), 82.0, 41.0, CARD - 82.0 - 170.0, left(), mtm);
        line.setAutoresizingMask(Mask::ViewWidthSizable);
        // The right slot: the size, or the version found. An install's progress goes under the card.
        let status = text(&card, "", &regular(13.0), &t3(), 0.0, 22.0, 0.0, right(), mtm);
        status.setAutoresizingMask(Mask::ViewMinXMargin);
        // `.share`: Heimdall, a blue line, "Parakeet, shared", a blue line, Vella.
        let pill_font = medium(12.5);
        let pill_w = (super::super::util::text_width("Parakeet, shared", &pill_font) + 24.0).ceil();
        let diagram_w = 46.0 + 70.0 + pill_w + 70.0 + 46.0;
        let diagram = FlippedView::new(rect(0.0, VELLA_HEAD, diagram_w, VELLA_DIAGRAM - 18.0), mtm);
        let heimdall = AppTile::new(0.0, 5.0, 46.0, 11.0, false, mtm);
        heimdall.set_mark_share(0.6);
        diagram.addSubview(&heimdall);
        let line_at = |x: f64| {
            let l = Plate::new(rect(x, 5.0 + 22.0, 70.0, 2.0), 0.0, mtm);
            l.set_fill(Some(blue()));
            diagram.addSubview(&l);
        };
        line_at(46.0);
        let pill = Plate::new(rect(116.0, 5.0 + 23.0 - 15.0, pill_w, 30.0), 15.0, mtm);
        pill.set_fill(Some(hex(BLUE, 0.16)));
        text(&pill, "Parakeet, shared", &pill_font, &NSColor::whiteColor(), 0.0, ((30.0 - line_height(&pill_font)) / 2.0).round(), pill_w, NSTextAlignment::Center, mtm);
        diagram.addSubview(&pill);
        line_at(116.0 + pill_w);
        let vella_tile = Plate::new(rect(116.0 + pill_w + 70.0, 5.0, 46.0, 46.0), 11.0, mtm);
        vella_tile.set_fill(Some(hex(0x141418, 1.0)));
        vella_tile.set_ring(Some((white(0.12), 0.5)));
        let glyph = image_view(rect(11.0, 11.0, 24.0, 24.0), symbol("waveform", 18.0, 0.0), Some(&hex(0xB9A8FF, 1.0)), mtm);
        vella_tile.addSubview(&glyph);
        diagram.addSubview(&vella_tile);
        let diagram_icon = image_view(rect(116.0 + pill_w + 70.0, 5.0, 46.0, 46.0), None, None, mtm);
        diagram.addSubview(&diagram_icon);
        diagram.setFrameOrigin(NSPoint::new(((CARD - diagram_w) / 2.0).round(), VELLA_HEAD));
        diagram.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
        card.addSubview(&diagram);
        Band::wrap(doc, &card, CONTENT_Y + TILE.1 + 18.0, CARD, SIDE, mtm);
        let progress_y = CONTENT_Y + TILE.1 + 18.0 + VELLA_HEAD + VELLA_DIAGRAM + 14.0;
        let progress_row = FlippedView::new(rect(0.0, 0.0, 10.0, 20.0), mtm);
        let spinner = spinner(rect(0.0, 2.0, 16.0, 16.0), mtm);
        progress_row.addSubview(&spinner);
        let progress = text(&progress_row, "", &regular(13.0), &t2(), 24.0, 1.0, 0.0, left(), mtm);
        centred(&progress_row, doc, progress_y);
        frame.set_height(progress_y + 20.0);
        Self { frame, add, not_now, icon, icon_plate, status, spinner, progress, diagram_icon, diagram_heimdall: heimdall, card }
    }

    /// `add`: Add Vella is the choice (the default; Not now clears it). Installed, "Use it" is the only tile.
    pub(super) fn sync(&self, vella: &VellaSetup, add: bool, identity: &Identity) {
        let (add_title, offers_not_now) = vella_tiles(vella);
        let app = vella.found.as_ref().map(|a| app_icon(&a.path));
        let caption = Some(("Suggested".to_string(), t3()));
        self.add.set_look(Look::Tile { image: app.clone().or_else(|| symbol("waveform", 22.0, 0.0)), image_side: if app.is_some() { 34.0 } else { 24.0 }, title: add_title.into(), caption });
        self.not_now.setHidden(!offers_not_now);
        // One tile when Vella is here: centred alone.
        if let Some(strip) = unsafe { self.add.superview() } {
            let w = if offers_not_now { 2.0 * TILE.0 + 10.0 } else { TILE.0 };
            let f = strip.frame();
            let pw = unsafe { strip.superview() }.map_or(W, |p| p.frame().size.width);
            strip.setFrame(rect(((pw - w) / 2.0).round(), f.origin.y, w, f.size.height));
        }
        let working = matches!(vella.install, T3Install::Working(_));
        self.add.set_selected(vella.found.is_some() || add);
        self.not_now.set_selected(vella.found.is_none() && !add);
        self.icon.setImage(app.as_deref());
        self.icon.setHidden(app.is_none());
        self.icon_plate.setHidden(app.is_some());
        self.diagram_icon.setImage(app.as_deref());
        self.diagram_icon.setHidden(app.is_none());
        self.diagram_heimdall.set_icon(&identity.icon);
        let words = match &vella.found {
            Some(a) => format!("Found Vella {}", a.version),
            None => VELLA_SIZE.into(),
        };
        let w = self.card.frame().size.width;
        retext(&self.status, &words, false);
        let sf = self.status.frame();
        self.status.setFrame(rect(w - 16.0 - sf.size.width, 22.0, sf.size.width, sf.size.height));
        // Under the card: the install's stage with the spinner, or why it failed; nothing at rest.
        let (line, color) = match (&vella.found, &vella.install) {
            (None, T3Install::Working(stage)) => (stage.clone(), t2()),
            (None, T3Install::Failed(why)) => (why.clone(), hex(ORANGE, 1.0)),
            _ => (String::new(), t2()),
        };
        retext(&self.progress, &line, false);
        self.progress.setTextColor(Some(&color));
        self.progress.setHidden(line.is_empty());
        self.spinner.setHidden(!working);
        if working { unsafe { self.spinner.startAnimation(None) } } else { unsafe { self.spinner.stopAnimation(None) } }
        if let Some(row) = unsafe { self.progress.superview() } {
            let pw = (self.progress.frame().size.width.min(W - 2.0 * SIDE - 24.0)).max(0.0);
            let x = if working { 24.0 } else { 0.0 };
            self.progress.setFrame(rect(x, 1.0, pw, self.progress.frame().size.height));
            let rw = x + pw;
            let f = row.frame();
            let parent_w = unsafe { row.superview() }.map_or(W, |p| p.frame().size.width);
            row.setFrame(rect(((parent_w - rw) / 2.0).round(), f.origin.y, rw, 20.0));
        }
    }
}

// ---- Customise me ----

pub(super) struct CustomPage {
    pub frame: Frame,
    pub hero: Retained<AppTile>,
    pub well: Retained<Plate>,
    pub field: Retained<NSTextField>,
    pub error: Retained<NSTextField>,
    pub marks_strip: Retained<FlippedView>,
    pub marks: Vec<(Icon, Retained<Pad>)>,
    pub wake: Retained<NSTextField>,
    /// The wake word, "Send it", and the voice, left to right.
    pub chips: Vec<Retained<Plate>>,
    pub voice: Retained<NSTextField>,
    pub preview: Retained<Preview>,
    target: Retained<AnyObject>,
    pub watch: Retained<FieldWatch>,
}

const MARK: f64 = 40.0;
const MARK_GAP: f64 = 8.0;
const HERO: f64 = 132.0;

/// The greeting the island will say: "Hi Toby. I'm Heimdall.", or without a name the user never gave.
pub(crate) fn greeting(user: &str, name: &str) -> String {
    if user.is_empty() || user == crate::identity::PUBLIC_USER { format!("Hi. I’m {name}.") } else { format!("Hi {user}. I’m {name}.") }
}

fn wake_chip(parent: &NSView, symbol_name: &str, words: &str, mtm: MainThreadMarker) -> (Retained<Plate>, Retained<NSTextField>) {
    let font = medium(14.0);
    let chip = Plate::new(rect(0.0, 0.0, 100.0, 32.0), 16.0, mtm);
    chip.set_fill(Some(fill2()));
    chip.addSubview(&image_view(rect(12.0, 9.0, 14.0, 14.0), symbol(symbol_name, 12.0, 0.0), Some(&white(0.85)), mtm));
    let label = text(&chip, words, &font, &NSColor::whiteColor(), 32.0, ((32.0 - line_height(&font)) / 2.0).round(), 0.0, left(), mtm);
    let w = 32.0 + label.frame().size.width + 14.0;
    chip.setFrame(rect(0.0, 0.0, w.ceil(), 32.0));
    parent.addSubview(&chip);
    (chip, label)
}

impl CustomPage {
    pub(super) fn build(target: &AnyObject, identity: &Identity, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, &SetupStep::Customise.title(""), 28.0, H1_Y, mtm);
        let mut y = CONTENT_Y;
        let hero = AppTile::new(0.0, 0.0, HERO, 38.0, true, mtm);
        hero.set_mark_share(0.5);
        centred(&hero, doc, y - hero.margin());
        y += HERO + 14.0;
        let (well, field) = big_field(doc, rect(((W - 260.0) / 2.0).round(), y, 260.0, 42.0), 22.0, unsafe { objc2_app_kit::NSFontWeightSemibold }, "Name", mtm);
        well.setAutoresizingMask(Mask::ViewMinXMargin | Mask::ViewMaxXMargin);
        let watch = FieldWatch::new(mtm);
        // The page keeps `watch` (the delegate is weak).
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*watch))) };
        let error = text(doc, "", &regular(12.5), &hex(ORANGE, 1.0), 0.0, y + 44.0, W, NSTextAlignment::Center, mtm);
        error.setAutoresizingMask(Mask::ViewWidthSizable);
        error.setHidden(true);
        y += 42.0 + 18.0;
        let marks_strip = FlippedView::new(rect(0.0, 0.0, 10.0, MARK), mtm);
        centred(&marks_strip, doc, y);
        y += MARK + 18.0;
        let wakes = FlippedView::new(rect(0.0, 0.0, 10.0, 32.0), mtm);
        let (chip, wake) = wake_chip(&wakes, "mic.fill", "“Heimdall”", mtm);
        let (send, _) = wake_chip(&wakes, "paperplane.fill", "“Send it”", mtm);
        let (voice_chip, voice) = wake_chip(&wakes, "speaker.wave.2.fill", "Edwin", mtm);
        centred(&wakes, doc, y);
        y += 32.0 + 18.0;
        let preview = Preview::new(rect(0.0, 0.0, 420.0, 74.0), mtm);
        centred(&preview, doc, y);
        frame.set_height(y + 74.0);
        let target = unsafe { Retained::retain(target as *const AnyObject as *mut AnyObject) }.expect("target");
        let mut page = Self { frame, hero, well, field, error, marks_strip, marks: vec![], wake, chips: vec![chip, send, voice_chip], voice, preview, target, watch };
        page.sync(identity, mtm);
        page.field.setStringValue(&ns(&identity.name));
        page
    }

    pub(super) fn sync(&mut self, identity: &Identity, mtm: MainThreadMarker) {
        let icons = super::super::personalise::grid_icons(&identity.icon);
        if icons != self.marks.iter().map(|(i, _)| i.clone()).collect::<Vec<_>>() {
            for (_, p) in self.marks.drain(..) {
                p.removeFromSuperview();
            }
            for (i, icon) in icons.iter().enumerate() {
                let pad = Pad::new(rect(i as f64 * (MARK + MARK_GAP), 0.0, MARK, MARK), Look::Mark(icon.clone()), &self.target, sel!(setupMark:), i as isize, mtm);
                self.marks_strip.addSubview(&pad);
                self.marks.push((icon.clone(), pad));
            }
            let w = icons.len() as f64 * (MARK + MARK_GAP) - MARK_GAP;
            let f = self.marks_strip.frame();
            let pw = unsafe { self.marks_strip.superview() }.map_or(W, |p| p.frame().size.width);
            self.marks_strip.setFrame(rect(((pw - w) / 2.0).round(), f.origin.y, w, MARK));
        }
        for (icon, pad) in &self.marks {
            pad.set_selected(*icon == identity.icon);
        }
        self.hero.set_icon(&identity.icon);
        // The field's text, which may be ahead of the saved name while it is typed.
        let typed = self.field.stringValue().to_string();
        self.preview_name(identity, &typed);
    }

    /// The name as typed so far: the wake word and the island greeting follow it before it is committed.
    pub(super) fn preview_name(&self, identity: &Identity, typed: &str) {
        let name = if typed.trim().is_empty() { identity.name.as_str() } else { typed.trim() };
        self.wake.setStringValue(&ns(&format!("“{name}”")));
        self.lay_chips();
        self.preview.set(&identity.icon, &greeting(&identity.user_name, name));
    }

    pub(super) fn show_error(&self, reason: Option<&str>) {
        self.error.setStringValue(&ns(reason.unwrap_or("")));
        self.error.setHidden(reason.is_none());
    }

    /// The voice chip: the voice as it speaks now (none known yet: the chip hides).
    pub(super) fn set_voice(&self, name: Option<&str>) {
        self.voice.setStringValue(&ns(name.unwrap_or("")));
        self.chips[2].setHidden(name.is_none());
        self.lay_chips();
    }

    /// `.wakes`: the chips sized to their words, 10 pt apart, the row centred.
    fn lay_chips(&self) {
        let mut x = 0.0;
        for chip in self.chips.iter().filter(|c| !c.isHidden()) {
            let label = chip.subviews().iter().filter_map(|v| v.downcast::<NSTextField>().ok()).next();
            let lw = label.as_ref().map_or(0.0, |l| {
                l.sizeToFit();
                l.frame().size.width
            });
            let w = (32.0 + lw + 14.0).ceil();
            chip.setFrame(rect(x, 0.0, w, 32.0));
            x += w + 10.0;
        }
        let w = (x - 10.0).max(0.0);
        if let Some(wakes) = unsafe { self.chips[0].superview() } {
            let f = wakes.frame();
            let pw = unsafe { wakes.superview() }.map_or(W, |p| p.frame().size.width);
            wakes.setFrame(rect(((pw - w) / 2.0).round(), f.origin.y, w, 32.0));
        }
    }
}

/// The voice as the user hears it now: Phonon S's preset, the ElevenLabs or own-engine voice, or the local model.
pub(crate) fn voice_name(voice: &SpeechVoiceState) -> Option<String> {
    use crate::speech_voice::LocalVoice;
    if voice.own {
        return voice.own_engine.selected.as_ref().map(|(_, n)| n.clone());
    }
    if voice.api {
        return voice.elevenlabs.selected.as_ref().map(|(_, n)| n.clone());
    }
    match voice.local {
        LocalVoice::Phonon => (!voice.preset.is_empty()).then(|| voice.preset.clone()),
        LocalVoice::PokkaMini | LocalVoice::PokkaFull => {
            (!voice.pokka_voice.is_empty()).then(|| voice.pokka_voice.clone())
        }
        LocalVoice::None => Some("None".into()),
        other => Some(other.title().to_string()),
    }
}

define_class!(
    /// The name fields' delegate: typing on Customise updates the wake word, the greeting and Start before it is
    /// committed; on both pages the well's ring follows editing.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupFieldWatch"]
    pub struct FieldWatch;

    unsafe impl NSObjectProtocol for FieldWatch {}

    unsafe impl NSControlTextEditingDelegate for FieldWatch {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, _note: &NSNotification) {
            super::super::with_state(|s| if let Some(w) = s.setup.as_mut() { w.name_typed() });
        }

        // After the event: by then the field editor is attached or gone, so the rings read it right.
        #[unsafe(method(controlTextDidBeginEditing:))]
        fn control_text_did_begin_editing(&self, _note: &NSNotification) {
            super::super::with_state_after_event(|s| if let Some(w) = s.setup.as_mut() { w.sync_focus() });
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, _note: &NSNotification) {
            super::super::with_state_after_event(|s| if let Some(w) = s.setup.as_mut() { w.sync_focus() });
        }
    }

    unsafe impl NSTextFieldDelegate for FieldWatch {}
);

impl FieldWatch {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

#[test]
fn british_voice_group_is_not_the_ukrainian_language() {
    let mut preset = crate::speech_voice::VoicePreset { group: "UK men".into(), name: "Edwin".into(), desc: String::new() };
    assert_eq!(voice_lang_badge(&preset).as_deref(), Some("EN"));
    assert_eq!(voice_flag(&preset, Some("EN")), "🇬🇧");
    preset.group = "UK".into();
    assert_eq!(voice_lang_badge(&preset).as_deref(), Some("UK"));
}

#[test]
fn voice_tile_prefers_a_complete_opening_phrase() {
    let preset = crate::speech_voice::VoicePreset {
        group: "UK men".into(), name: "Edwin".into(),
        desc: "Efficient and firm, sincere in attention".into(),
    };
    assert_eq!(voice_timbre(&preset).as_deref(), Some("Efficient and firm"));
}
