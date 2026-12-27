//! Native text fields in the island ("a little text input so I can type a message to you"): the Other
//! row of a question card, and the composer at the foot of the pulled-down conversation.
//!
//! A field is a real NSTextField in the click target's window, placed on its slot's rect (`Content::Field`), so a click
//! on it takes the keyboard. That window is the only one of the island's that may become key (`KeyPanel`), and only
//! when a field asks (`becomesKeyOnlyIfNeeded`): a card on screen never takes focus from the app Toby types in.
//! Option plus a digit answers the card on screen while it is open: its Carbon keys exist only for that time
//! (`sync_digits`), and a press goes to the island as `Event::AskDigit`.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2::runtime::{Bool, ProtocolObject};
use objc2_app_kit::{NSBackingStoreType, NSColor, NSControlTextEditingDelegate, NSPanel, NSTextField, NSTextFieldDelegate, NSView, NSWindowStyleMask};
use objc2_foundation::{MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSRect};

use super::super::draw::hotkey;
use super::host::with_host;
use super::measure::ns_font;
use crate::island::object::{Content, Event, FrameModel, Rect, Target};
use crate::mac::util::{ns, rect};

/// Carbon's key codes for 1 to 4 (kVK_ANSI_1 to kVK_ANSI_4) and Option's modifier mask.
const DIGIT_CODES: [u32; 4] = [0x12, 0x13, 0x14, 0x15];
const OPTION: u32 = 0x0800;
/// Hot-key ids of the card's digits: `SIGNATURE` keys are Heimdall's, and `shortcuts` routes these ids here.
pub(crate) const DIGIT_IDS: [u32; 4] = [101, 102, 103, 104];

define_class!(
    /// The click target's window. It may become key, and does only when a field in it asks (`becomesKeyOnlyIfNeeded`).
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallIslandKeyPanel"]
    pub(crate) struct KeyPanel;

    impl KeyPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        /// ⌘C while the island has the keyboard (`copy::command_c`), and the field's other Edit keys (⌘V, ⌘X, ⌘A, ⌘Z,
        /// ⇧⌘Z: `copy::edit_command`, bug note 2026-11-10T16-30-03).
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &objc2_app_kit::NSEvent) -> bool {
            super::copy::command_c(self, event) || super::copy::edit_command(self, event) || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

impl KeyPanel {
    /// The panel as an `NSPanel`, built like the island's other windows (`host::make_panel`).
    pub(crate) fn new(frame: NSRect, style: NSWindowStyleMask, mtm: MainThreadMarker) -> Retained<NSPanel> {
        let this = Self::alloc(mtm).set_ivars(());
        let panel: Retained<Self> = unsafe { msg_send![super(this), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] };
        panel.into_super()
    }
}

/// What a field's typing reports to: its owner, the island's `Target` for it.
pub(crate) struct FieldIvars {
    owner: Target,
    /// The composer's text length at its field editor's last selection change: a change at the same length is a
    /// caret move, not an edit (`selectionChanged:`).
    len: Cell<usize>,
    /// The clip view (its address) whose scrolling this target listens to (`watch_scroll`); 0 before the first.
    clip: Cell<usize>,
    /// Typing step 21: the plain composer's draft and its selection (UTF-16 location, length) as its editing last
    /// ended, given back when it takes the keyboard again with the same draft (`restore_selection`).
    kept: std::cell::RefCell<Option<(String, (usize, usize))>>,
}

define_class!(
    /// The target of one field: its text changes and Return go to the island as the owner's events.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallIslandFieldTarget"]
    #[ivars = FieldIvars]
    pub(crate) struct FieldTarget;

    impl FieldTarget {
        /// The text changed (typing, paste, delete).
        #[unsafe(method(fieldChanged:))]
        fn field_changed(&self, note: &NSNotification) {
            let Some(object) = note.object() else { return };
            let Some(field) = object.downcast_ref::<NSTextField>() else { return };
            changed(&self.ivars().owner, field.stringValue().to_string());
            // Typing steps 17–21: an edit that adds or removes a line with no scroll (a paste in the middle) hides
            // the lines it now cuts. Gated in `hide_partial_lines`: nothing more is read while the text fits.
            if matches!(self.ivars().owner, Target::Composer) {
                if let Some(editor) = field.currentEditor().and_then(|e| e.downcast::<objc2_app_kit::NSTextView>().ok()) {
                    hide_partial_lines(&editor);
                }
            }
        }

        /// Return in the field.
        #[unsafe(method(fieldReturned:))]
        fn field_returned(&self, sender: &AnyObject) {
            let Some(field) = sender.downcast_ref::<NSTextField>() else { return };
            returned(&self.ivars().owner, field);
        }

        /// VM bug notes 15 (typing step 20, overflow-home): the field editor's selection changed. A caret move in the
        /// plain composer (Home, End, a click, a set selection) with no edit scrolls the caret into view: moving the
        /// caret to the start of an overflowing text left it scrolled 85 pt down, the caret out of sight, while the
        /// field held its size. Only a move: an edit is left to the editor's own scrolling, and nothing scrolls when
        /// the caret is already in view (`scrollRangeToVisible` moves only as far as it must).
        #[unsafe(method(selectionChanged:))]
        fn selection_changed(&self, note: &NSNotification) {
            if !matches!(self.ivars().owner, Target::Composer) {
                return;
            }
            let Some(object) = note.object() else { return };
            let Ok(editor) = object.downcast::<objc2_app_kit::NSTextView>() else { return };
            // The field editor is shared by the window's fields: it is this composer's only while the field it edits
            // reports to this target.
            if !self.edits_with(&editor) {
                return;
            }
            self.watch_scroll(&editor);
            let len = editor.string().length();
            if self.ivars().len.replace(len) == len {
                editor.scrollRangeToVisible(editor.selectedRange());
            }
            hide_partial_lines(&editor);
        }

        /// Typing steps 17–21: the composer's editor scrolled (typing, a caret move, the trackpad): the lines it cuts
        /// at the top or bottom are hidden again for where it is now.
        #[unsafe(method(clipScrolled:))]
        fn clip_scrolled(&self, note: &NSNotification) {
            let Some(object) = note.object() else { return };
            let Ok(clip) = object.downcast::<objc2_app_kit::NSClipView>() else { return };
            let Some(doc) = clip.documentView() else { return };
            let Ok(editor) = doc.downcast::<objc2_app_kit::NSTextView>() else { return };
            if self.edits_with(&editor) {
                hide_partial_lines(&editor);
            }
        }

        /// Typing steps 17–21: the composer stopped editing: its own hidden lines are drawn again before the shared
        /// field editor goes to another field. Only for the plain composer's own field (the notification's object,
        /// whose delegate is this target) and the editor that edited it; no other field or editor is touched. Its
        /// draft and selection are kept for its next focus (typing step 21, `restore_selection`).
        #[unsafe(method(controlTextDidEndEditing:))]
        fn did_end_editing(&self, note: &NSNotification) {
            if !matches!(self.ivars().owner, Target::Composer) {
                return;
            }
            let Some(object) = note.object() else { return };
            let Ok(field) = object.downcast::<NSTextField>() else { return };
            let target: Option<Retained<AnyObject>> = unsafe { msg_send![&*field, delegate] };
            let me = self as *const Self as *const u8;
            if !target.is_some_and(|t| std::ptr::eq(&*t as *const AnyObject as *const u8, me)) {
                return;
            }
            let Some(info) = note.userInfo() else { return };
            let editor: Option<Retained<AnyObject>> = unsafe { msg_send![&*info, objectForKey: &*ns("NSFieldEditor")] };
            if let Some(editor) = editor.and_then(|e| e.downcast::<objc2_app_kit::NSTextView>().ok()) {
                let sel = editor.selectedRange();
                *self.ivars().kept.borrow_mut() = Some((editor.string().to_string(), (sel.location, sel.length)));
                show_own_lines(&editor);
            }
        }

        /// A command the field editor cannot handle itself: Esc (cancelOperation:) in an Other row closes its card as
        /// dismissed, as the x does. Only while the field has focus, so no other app's Esc is taken.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn command_by_selector(&self, _control: &AnyObject, _text: &AnyObject, selector: objc2::runtime::Sel) -> Bool {
            // night1206 secret: Esc in a secret card's field cancels it the same way.
            let (Target::AskOther { id, .. } | Target::AskSecret(id)) = &self.ivars().owner else { return Bool::NO };
            if selector != sel!(cancelOperation:) {
                return Bool::NO;
            }
            let id = id.clone();
            with_host(|h| h.apply(Event::AskDismiss(id)));
            Bool::YES
        }
    }
);

unsafe impl NSObjectProtocol for FieldTarget {}
unsafe impl NSControlTextEditingDelegate for FieldTarget {}
unsafe impl NSTextFieldDelegate for FieldTarget {}

impl FieldTarget {
    fn new(owner: Target, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(FieldIvars { owner, len: Cell::new(usize::MAX), clip: Cell::new(0), kept: std::cell::RefCell::new(None) });
        unsafe { msg_send![super(this), init] }
    }

    /// Whether the shared field editor `editor` is editing the plain composer this target serves.
    fn edits_with(&self, editor: &objc2_app_kit::NSTextView) -> bool {
        if !matches!(self.ivars().owner, Target::Composer) {
            return false;
        }
        let field: Option<Retained<AnyObject>> = unsafe { msg_send![editor, delegate] };
        let Some(field) = field.and_then(|f| f.downcast::<NSTextField>().ok()) else { return false };
        let target: Option<Retained<AnyObject>> = unsafe { msg_send![&*field, delegate] };
        let me = self as *const Self as *const u8;
        target.is_some_and(|t| std::ptr::eq(&*t as *const AnyObject as *const u8, me))
    }

    /// Typing step 21 (expanded again): the plain composer just took the keyboard (`makeFirstResponder`, which selects
    /// its whole text): the caret and selection it had as its editing ended come back when the draft is the same one
    /// (`kept_selection`), and its cut lines are hidden for where that scrolls it. Called only where the composer is
    /// already given the keyboard (`Fields::sync`): it never takes focus itself. A different draft keeps AppKit's own
    /// selection.
    fn restore_selection(&self, field: &NSTextField) {
        let Some(saved) = self.ivars().kept.borrow_mut().take() else { return };
        let Some(editor) = field.currentEditor().and_then(|e| e.downcast::<objc2_app_kit::NSTextView>().ok()) else { return };
        if !self.edits_with(&editor) {
            return;
        }
        let draft = editor.string().to_string();
        if let Some((at, len)) = kept_selection(Some((saved.0.as_str(), saved.1)), &draft) {
            editor.setSelectedRange(objc2_foundation::NSRange::new(at, len));
            editor.scrollRangeToVisible(editor.selectedRange());
        }
        hide_partial_lines(&editor);
    }

    /// Typing steps 17–21: listens to the clip view the composer's editor scrolls in (once per clip view), so a scroll
    /// with no edit or caret move (the trackpad) hides the lines it cuts too. Only listens: nothing about the clip
    /// view or its scrolling is changed.
    fn watch_scroll(&self, editor: &objc2_app_kit::NSTextView) {
        let Some(clip) = (unsafe { editor.superview() }) else { return };
        if clip.downcast_ref::<objc2_app_kit::NSClipView>().is_none() {
            return;
        }
        let id = &*clip as *const NSView as usize;
        if self.ivars().clip.replace(id) == id {
            return;
        }
        unsafe {
            objc2_foundation::NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self,
                sel!(clipScrolled:),
                Some(objc2_app_kit::NSViewBoundsDidChangeNotification),
                Some(&clip),
            );
        }
    }
}

/// Whether the shared field editor `editor` is currently editing the plain notch composer (not a secret field or ask card).
pub(crate) fn is_composer_editor(editor: &objc2_app_kit::NSTextView) -> bool {
    let field: Option<Retained<AnyObject>> = unsafe { msg_send![editor, delegate] };
    let Some(field) = field.and_then(|f| f.downcast::<NSTextField>().ok()) else { return false };
    let target: Option<Retained<AnyObject>> = unsafe { msg_send![&*field, delegate] };
    let Some(target) = target.and_then(|t| t.downcast::<FieldTarget>().ok()) else { return false };
    matches!(target.ivars().owner, Target::Composer)
}

/// One field and its target. Kept while its card (or the composer) lives, so typed text stays with it when its
/// question is off the tab on screen.
struct FieldView {
    view: Retained<NSTextField>,
    /// The card (its request id) the field belongs to; `None` for the composer.
    card: Option<String>,
    /// The model's text the last time the field was synced, so a change the model made is written once.
    seen: String,
    target: Retained<FieldTarget>,
}

/// The fields of the island, by owner.
#[derive(Default)]
pub(crate) struct Fields {
    views: HashMap<String, FieldView>,
    /// ⌃⌘H asked for the keyboard in the composer: it takes it as soon as it is placed.
    focus: bool,
    /// The cards whose field asked for the keyboard (`OtherField::focus`) and had it: each takes it once.
    focused: HashSet<String>,
    /// A field that had the keyboard left the screen (`take_released`).
    released: bool,
    /// Night 1111 [input]: the composer's kind last placed (`COMPOSER` or `SECRET`): the lock switched it while it
    /// showed, so the new one takes the keyboard.
    composer_kind: Option<&'static str>,
    /// Night 1111 [input]: until this wall time (ms) the composer's field is being swapped by its lock: the old field
    /// leaving does not give the keyboard back (`composer_switching`).
    switch_until_ms: u64,
}

/// Where the native field sits against its slot: its cell draws text 1.75 pt in and 1.5 pt higher than the island draws
/// the same font on the same rect (measured in `checks::open_chat`), so the field moves by that and typed text takes
/// the drawn placeholder's place exactly.
const TEXT_SHIFT: (f64, f64) = (-1.75, 1.5);

/// The composer's owner key (`format!("{owner:?}")` of `Target::Composer`).
const COMPOSER: &str = "Composer";
/// Night 1111 [input]: the locked composer's owner key (`Target::ComposerSecret`).
const SECRET: &str = "ComposerSecret";
/// night1206 secret: whether an owner key is a secret card's secure field (`Target::AskSecret`).
fn is_secret_card_field(key: &str) -> bool { key.starts_with("AskSecret(") }

impl Fields {
    /// Places the frame's fields on their slots (`parent` is the click target's content view, `size` the window's
    /// size: island points, y down from the top). Fields not on screen are taken off the view, keeping their text;
    /// fields of cards that are gone are dropped. `cards` are the request ids of the cards the island still holds.
    pub(crate) fn sync(&mut self, frame: &FrameModel, parent: &NSView, size: (f64, f64), cards: &HashSet<String>, mtm: MainThreadMarker) {
        let mut shown: HashSet<String> = HashSet::new();
        let mut composer_now: Option<&'static str> = None;
        let mut handed_over = false;
        // Night 1111 [input]: the lock's switch cross-fades the two fields; while it runs, the keyboard waits for the new
        // one instead of going back to the app Toby was in. A pull-up is no switch: its field gives the keyboard back.
        let switching = now_ms() < self.switch_until_ms
            && frame.slots.iter().any(|s| matches!(&*s.content, Content::Field { owner: Target::Composer | Target::ComposerSecret, .. }));
        for s in &frame.slots {
            // A leaving copy (`~`) of a field is not the field: its window is removed as the copy leaves, never kept
            // (the last frame of a motion may still hold it, and nothing would place it again).
            if s.id.contains('~') {
                continue;
            }
            let Content::Field { font, owner, text, focus_until_ms } = &*s.content else { continue };
            let key = format!("{owner:?}");
            let entry = self.views.entry(key.clone()).or_insert_with(|| new_view(owner, *font, mtm));
            // The model's text, written only when the model changed it (a pick dropped the Other answer): what Toby
            // types is already in the model, so an unchanged text is never written back over his typing.
            if let Some(text) = text {
                if *text != entry.seen {
                    entry.seen = text.clone();
                    if entry.view.stringValue().to_string() != *text {
                        entry.view.setStringValue(&ns(text));
                    }
                }
            }
            // Bug note 2026-12-15T00-00-49-2: the frame is set only when the slot moved (it used to be set on every
            // frame), and the composer's text follows a new frame at once: a new width rewraps it (its lines go to the
            // island), and the caret stays in view (the one-line field re-scrolled sideways under a resize).
            let want = local(s.rect.offset(TEXT_SHIFT.0, TEXT_SHIFT.1), size);
            let old = entry.view.frame();
            if !same_frame(old, want) {
                entry.view.setFrame(want);
                if key == COMPOSER {
                    if (old.size.width - want.size.width).abs() > 0.25 {
                        report_lines(&entry.view, true);
                    }
                    keep_caret_in_view(&entry.view);
                }
            }
            if unsafe { entry.view.superview() }.is_none() {
                parent.addSubview(&entry.view);
            }
            // A name field that answers Toby's click takes the keyboard once, as it is first placed, and only while the
            // card is still the answer to that click (not after it waited behind another card or tucked away).
            let card_focus = now_ms() < *focus_until_ms && entry.card.as_ref().is_some_and(|c| self.focused.insert(c.clone()));
            // Night 1111 [input]: the lock switched the composer while it showed: the other field takes the keyboard.
            let kind = match key.as_str() { COMPOSER => Some(COMPOSER), SECRET => Some(SECRET), _ => None };
            let switched = kind.is_some() && self.composer_kind.is_some() && self.composer_kind != kind;
            if kind.is_some() {
                composer_now = kind;
            }
            handed_over |= switched;
            if (self.focus && key == COMPOSER) || card_focus || switched {
                if key == COMPOSER {
                    self.focus = false;
                }
                if let Some(window) = parent.window().filter(|_| should_focus_field(true, frontmost_allows_focus())) {
                    // The click target is a non-activating panel: it takes the keyboard without bringing Heimdall
                    // forward, as a click on the field does.
                    window.makeKeyWindow();
                    window.makeFirstResponder(Some(&entry.view));
                    // Typing step 21: the same draft gets its caret back, not AppKit's select-all.
                    if key == COMPOSER {
                        entry.target.restore_selection(&entry.view);
                    }
                }
            }
            shown.insert(key);
        }
        for (key, fv) in &self.views {
            if !shown.contains(key) && unsafe { fv.view.superview() }.is_some() {
                // The secret field's own switch hands the keyboard to the composer: not a release.
                let released = remove(&fv.view);
                self.released |= released && !switching;
            }
            // Night 1111 [input]: a secret never waits off screen in its field (night1206 secret: a secret card's neither).
            if (key == SECRET || is_secret_card_field(key)) && !shown.contains(key) && !fv.view.stringValue().is_empty() {
                fv.view.setStringValue(&ns(""));
            }
        }
        if composer_now.is_some() || !switching {
            self.composer_kind = composer_now;
        }
        if handed_over {
            self.switch_until_ms = 0;
        }
        // A dropped field leaves the view too: a card can go while its leaving frame still places the field, and a
        // field forgotten on the view stays there invisible, taking the clicks meant for what is drawn under it
        // (day 26: an expired card's Dismiss and the Connect T3 button went dead after a card with an Other row).
        self.focused.retain(|c| cards.contains(c));
        self.views.retain(|_, fv| {
            let keep = fv.card.as_ref().is_none_or(|c| cards.contains(c));
            if !keep && unsafe { fv.view.superview() }.is_some() {
                fv.view.removeFromSuperview();
            }
            keep
        });
    }

    /// Checks: types `text` into the field whose owner key contains `needle` (the native field shows it; the island's
    /// model takes it through `Event::AskOther`, which the check sends too).
    pub(crate) fn type_for_check(&self, needle: &str, text: &str) -> bool {
        let mut typed = false;
        for (key, fv) in &self.views {
            if key.contains(needle) && unsafe { fv.view.superview() }.is_some() {
                fv.view.setStringValue(&ns(text));
                typed = true;
            }
        }
        typed
    }

    /// Every field off the screen (the island is at rest, or the window hides).
    pub(crate) fn hide(&mut self) {
        for (key, fv) in &self.views {
            if unsafe { fv.view.superview() }.is_some() {
                self.released |= remove(&fv.view);
            }
            if key == SECRET || is_secret_card_field(key) {
                fv.view.setStringValue(&ns(""));
            }
        }
        self.composer_kind = None;
    }

    /// Builds the composer's field and readies AppKit's text editing ahead of time (at install, while the click
    /// target is not on screen): the first ⌃⌘H then only places and focuses it. The first `makeFirstResponder` of a
    /// text field in the process costs 25-28 ms (the field editor and the text system set up), and it used to land on
    /// the opening motion's fourth frame, three dropped frames on the first open (audit 27 Oct). The window is never
    /// key here, so no keyboard is taken; the field leaves the view at once.
    pub(crate) fn prepare_composer(&mut self, window: &objc2_app_kit::NSWindow, mtm: MainThreadMarker) {
        let fv = self.views.entry(COMPOSER.to_string()).or_insert_with(|| new_view(&Target::Composer, crate::island::object::Font::Field, mtm));
        let Some(parent) = window.contentView() else { return };
        if window.isVisible() || unsafe { fv.view.superview() }.is_some() {
            return;
        }
        parent.addSubview(&fv.view);
        window.makeFirstResponder(Some(&fv.view));
        window.makeFirstResponder(None);
        fv.view.removeFromSuperview();
    }

    /// Night 1111 [input]: the lock is swapping the composer's field (for up to two seconds of its motion).
    pub(crate) fn composer_switching(&mut self) {
        self.switch_until_ms = now_ms() + 2000;
    }

    /// The composer takes the keyboard the next time it is placed (now, if it is on screen).
    pub(crate) fn focus_composer(&mut self) {
        self.focus = true;
    }

    /// Nothing opened: a later pull-down by click does not take the keyboard.
    pub(crate) fn cancel_focus(&mut self) {
        self.focus = false;
    }

    /// Whether the composer is on screen and edits (it has the keyboard's field editor).
    pub(crate) fn composer_focused(&self) -> bool {
        [COMPOSER, SECRET].iter().any(|k| self.views.get(*k).is_some_and(|fv| unsafe { fv.view.superview() }.is_some() && fv.view.currentEditor().is_some()))
    }

    /// Checks: the locked composer's secure field (placed or not).
    pub(crate) fn secret_field(&self) -> Option<Retained<NSTextField>> {
        self.views.get(SECRET).map(|fv| fv.view.clone())
    }

    /// Whether a field that had the keyboard left the screen since the last call.
    pub(crate) fn take_released(&mut self) -> bool {
        std::mem::take(&mut self.released)
    }

    // ---- night1206 secret ----
    /// Secret card `id`'s value, taken out of its secure field (which is left empty): its OK was clicked. Empty when the
    /// field is gone or holds nothing.
    pub(crate) fn take_secret(&mut self, id: &str) -> crate::model::SecretText {
        let key = format!("{:?}", Target::AskSecret(id.to_owned()));
        let Some(fv) = self.views.get(&key) else { return crate::model::SecretText::new("") };
        let value = fv.view.stringValue().to_string();
        fv.view.setStringValue(&ns(""));
        crate::model::SecretText::new(value)
    }
    /// Checks and renders: secret card `id`'s native field (placed or not).
    pub(crate) fn secret_card_field(&self, id: &str) -> Option<Retained<NSTextField>> {
        self.views.get(&format!("{:?}", Target::AskSecret(id.to_owned()))).map(|fv| fv.view.clone())
    }
    /// Checks and renders: types `text` into secret card `id`'s secure field, as Toby would.
    pub(crate) fn type_secret_for_check(&self, id: &str, text: &str) -> bool {
        let key = format!("{:?}", Target::AskSecret(id.to_owned()));
        self.views.get(&key).is_some_and(|fv| { fv.view.setStringValue(&ns(text)); true })
    }
    // ---- end night1206 secret ----

    /// Checks: the composer's native field (placed or not).
    pub(crate) fn composer(&self) -> Option<Retained<NSTextField>> {
        self.views.get(COMPOSER).map(|fv| fv.view.clone())
    }
}

// ---- bug note 2026-12-15T00-00-49-2: the composer wraps ----

thread_local! {
    /// The composer's wrapped lines last sent to the island (`Event::ComposerLines`).
    static LINES: std::cell::Cell<u8> = const { std::cell::Cell::new(1) };
    /// The composer font's line height, measured once (`NSLayoutManager::defaultLineHeightForFont`).
    static LINE_H: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

/// Frames that differ by less than a hundredth of a point are the same: the field is not set again.
fn same_frame(a: NSRect, b: NSRect) -> bool {
    let close = |x: f64, y: f64| (x - y).abs() < 0.01;
    close(a.origin.x, b.origin.x) && close(a.origin.y, b.origin.y) && close(a.size.width, b.size.width) && close(a.size.height, b.size.height)
}

/// Lines of text `height` points tall at `line` points a line (a cell adds a point or two of its own, well under half
/// a line), at least one, at most what an event carries.
pub(crate) fn lines_for(height: f64, line: f64) -> u8 {
    if !(height.is_finite() && line.is_finite() && line > 0.0) {
        return 1;
    }
    (height / line).round().clamp(1.0, f64::from(u8::MAX)) as u8
}

fn line_height(field: &NSTextField) -> f64 {
    let cached = LINE_H.with(|c| c.get());
    if cached > 0.0 {
        return cached;
    }
    let Some(font) = field.font() else { return crate::island::object::COMPOSER_LINE_H };
    let h = objc2_app_kit::NSLayoutManager::new().defaultLineHeightForFont(&font);
    let h = if h > 0.0 { h } else { crate::island::object::COMPOSER_LINE_H };
    LINE_H.with(|c| c.set(h));
    h
}

/// The lines the composer's text wraps onto at the field's width now.
fn wrapped_lines(field: &NSTextField) -> u8 {
    let w = field.frame().size.width;
    if w <= 1.0 || field.stringValue().length() == 0 {
        return 1;
    }
    let Some(cell) = field.cell() else { return 1 };
    let tall = rect(0.0, 0.0, w, 1.0e5);
    lines_for(cell.cellSizeForBounds(tall).height, line_height(field))
}

/// Sends the composer's wrapped lines to the island when they changed. `later`: from inside a frame (`Fields::sync`,
/// the host is busy), on the main queue's next turn.
fn report_lines(field: &NSTextField, later: bool) {
    let n = wrapped_lines(field);
    if LINES.with(|l| l.replace(n)) == n && later {
        return;
    }
    if later {
        // Typing sweep 15 Dec (`typing-keys` 213–245): the count is taken again as the report lands, never carried
        // from the frame that asked for it. The persona's narrower composer rewrapped the overflowing draft to more
        // than five lines; the report sat on the main queue across the clear and landed on the fourth key typed
        // after it, and the one-line draft took the five-line field and fill for seventeen keys (its shrink waited
        // for the next motion's slot). Measured now, a cleared or retyped draft reports what it holds.
        dispatch2::DispatchQueue::main().exec_async(|| {
            let Some(field) = with_host(|h| h.fields.composer()).flatten() else { return };
            let n = wrapped_lines(&field);
            LINES.with(|l| l.set(n));
            with_host(|h| h.apply(Event::ComposerLines(n)));
        });
    } else {
        with_host(|h| h.apply(Event::ComposerLines(n)));
    }
}

/// After the composer's frame changed: its text starts at its first line again while every line fits (a line wrapped
/// before the field grew to hold it scrolled the text up), and the caret is scrolled into view.
fn keep_caret_in_view(field: &NSTextField) {
    let Some(editor) = field.currentEditor() else { return };
    if LINES.with(|l| l.get()) <= crate::island::object::COMPOSER_LINES {
        editor.scrollPoint(objc2_foundation::NSPoint::new(0.0, 0.0));
    }
    editor.scrollRangeToVisible(editor.selectedRange());
    if let Ok(editor) = editor.downcast::<objc2_app_kit::NSTextView>() {
        hide_partial_lines(&editor);
    }
}

// ---- typing steps 17–21: no half-cut line in an overflowing composer ----
//
// Past five lines the plain composer scrolls inside its field, and its editor's visible area (101 pt here) is no whole
// number of lines: the line it cuts at the top (burst, overflow) or bottom (overflow-home, expanded-again) showed as a
// strip of half glyphs. Those lines are drawn in a clear colour instead: paint only. The text, its layout, the caret,
// the selection, the field's frame and the editor's scrolling are untouched (clipping the field and snapping the scroll
// to whole lines both broke the typing sweep). Only the plain composer's own editor is ever read or painted, and when
// its editing ends only the runs this file put there (its own clear colour, `HIDE`) are removed, before the shared
// editor serves another field.
//
// Round two (climb-one judged, 15 Dec): round one asked the editor for its TextKit 1 layout manager on every selection
// change. That switches a TextKit 2 field editor to TextKit 1 as the composer takes the keyboard, and every line
// became 19 pt instead of 18 (the typed text sat 1 pt right and 0.5 pt low of the drawn placeholder). Now nothing is
// read while the text fits (`overflows`: the line count the island already holds and the editor's own frame), a
// TextKit 2 editor is read and painted through its text layout manager (layout fragments and rendering attributes),
// and the TextKit 1 calls run only on an editor that has no text layout manager, one already on TextKit 1, so they
// never switch it.

/// How far (points) a line may reach past the visible area and still count as whole: the editor's raw visible rect
/// sits a point or two off its text at rest.
const CUT_SLACK: f64 = 1.0;

/// The lines (indices into `lines`, each its top and bottom in the editor's coordinates) that the visible area from
/// `top` to `bottom` cuts: partly inside, partly outside by more than `CUT_SLACK`. None while the whole text fits the
/// visible area, however it sits.
pub(crate) fn cut_lines(lines: &[(f64, f64)], top: f64, bottom: f64) -> Vec<usize> {
    let (Some(first), Some(last)) = (lines.first(), lines.last()) else { return Vec::new() };
    if !(top.is_finite() && bottom.is_finite()) || last.1 - first.0 <= bottom - top + CUT_SLACK {
        return Vec::new();
    }
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, &(t, b))| (b > top && t < bottom && (t < top - CUT_SLACK || b > bottom + CUT_SLACK)).then_some(i))
        .collect()
}

/// Whether the composer's text may reach past what its field shows: more lines than the field grows to (the count the
/// island already holds, `LINES`), or an editor taller than its visible area. Two numbers already at hand: the gate
/// that keeps every ordinary state (up to five lines) from any layout read.
pub(crate) fn overflows(lines: u8, editor_h: f64, visible_h: f64) -> bool {
    lines > crate::island::object::COMPOSER_LINES || (editor_h.is_finite() && visible_h.is_finite() && editor_h > visible_h + CUT_SLACK)
}

/// The caret and selection (location, length, UTF-16) to give back when the composer takes the keyboard again with the
/// draft it had (`saved`: the draft and its selection as its editing ended): only for that same draft and a selection
/// inside it. A different draft keeps AppKit's own selection.
pub(crate) fn kept_selection(saved: Option<(&str, (usize, usize))>, draft: &str) -> Option<(usize, usize)> {
    let (text, (at, len)) = saved?;
    if text != draft {
        return None;
    }
    let end = at.checked_add(len)?;
    (end <= draft.encode_utf16().count()).then_some((at, len))
}

thread_local! {
    /// The clear colour that hides a cut line: this file's own instance, so only its own runs are ever removed
    /// (`show_own_lines`), never a foreground the text system or another field put there.
    static HIDE: Retained<NSColor> = NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 0.0);
    /// Whether this file's clear runs may be in the composer's editor now: nothing is looked for or removed otherwise.
    static HIDDEN: Cell<bool> = const { Cell::new(false) };
    /// The text length and character ranges last hidden: the same cut on the same text is not painted again (a scroll
    /// that keeps the same lines cut, the selection and text notifications of one key).
    static PAINTED: std::cell::RefCell<(usize, Vec<(usize, usize)>)> = const { std::cell::RefCell::new((usize::MAX, Vec::new())) };
}

/// One laid-out line of the editor: its top and bottom in the editor's coordinates, and its characters (UTF-16).
struct Line {
    top: f64,
    bottom: f64,
    chars: (usize, usize),
}

/// The lines of a TextKit 2 editor, from its layout fragments (laid out if they were not yet).
fn lines_tk2(tlm: &objc2_app_kit::NSTextLayoutManager, origin: objc2_foundation::NSPoint) -> Vec<Line> {
    use objc2_app_kit::NSTextElementProvider as _;
    let Some(tcm) = tlm.textContentManager() else { return Vec::new() };
    let start = tcm.documentRange().location();
    let out = std::cell::RefCell::new(Vec::new());
    let block = block2::RcBlock::new(|frag: std::ptr::NonNull<objc2_app_kit::NSTextLayoutFragment>| -> Bool {
        let frag = unsafe { frag.as_ref() };
        let f = frag.layoutFragmentFrame();
        let at = tcm.offsetFromLocation_toLocation(&start, &frag.rangeInElement().location());
        if at < 0 {
            return Bool::YES;
        }
        for line in frag.textLineFragments().iter() {
            let b = line.typographicBounds();
            let r = line.characterRange();
            let top = f.origin.y + b.origin.y + origin.y;
            out.borrow_mut().push(Line { top, bottom: top + b.size.height, chars: (at as usize + r.location, r.length) });
        }
        Bool::YES
    });
    let _ = tlm.enumerateTextLayoutFragmentsFromLocation_options_usingBlock(
        Some(&*start),
        objc2_app_kit::NSTextLayoutFragmentEnumerationOptions::EnsuresLayout,
        &block,
    );
    drop(block);
    out.into_inner()
}

/// The lines of an editor already on TextKit 1 (`textLayoutManager` is none), from its layout manager.
fn lines_tk1(editor: &objc2_app_kit::NSTextView, origin: objc2_foundation::NSPoint) -> Vec<Line> {
    let Some(lm) = (unsafe { editor.layoutManager() }) else { return Vec::new() };
    let glyphs = lm.numberOfGlyphs();
    let mut out = Vec::new();
    let mut i = 0;
    while i < glyphs {
        let mut range = objc2_foundation::NSRange::new(0, 0);
        let r = unsafe { lm.lineFragmentRectForGlyphAtIndex_effectiveRange(i, &mut range) };
        let chars = unsafe { lm.characterRangeForGlyphRange_actualGlyphRange(range, std::ptr::null_mut()) };
        out.push(Line { top: r.origin.y + origin.y, bottom: r.origin.y + r.size.height + origin.y, chars: (chars.location, chars.length) });
        i = (range.location + range.length).max(i + 1);
    }
    out
}

/// A TextKit 2 text range for the characters `chars` (UTF-16).
fn text_range(tcm: &objc2_app_kit::NSTextContentManager, chars: (usize, usize)) -> Option<Retained<objc2_app_kit::NSTextRange>> {
    use objc2::AllocAnyThread as _;
    use objc2_app_kit::NSTextElementProvider as _;
    let start = tcm.documentRange().location();
    let a = tcm.locationFromLocation_withOffset(&start, chars.0 as isize)?;
    let b = tcm.locationFromLocation_withOffset(&start, (chars.0 + chars.1) as isize)?;
    objc2_app_kit::NSTextRange::initWithLocation_endLocation(objc2_app_kit::NSTextRange::alloc(), &a, Some(&*b))
}

/// Draws again the lines this file hid in the composer's own `editor`: removes only its own clear runs (`HIDE`), and
/// only when it put some there (`HIDDEN`). Callers pass the plain composer's editor only.
fn show_own_lines(editor: &objc2_app_kit::NSTextView) {
    if !HIDDEN.with(|h| h.replace(false)) {
        return;
    }
    PAINTED.with(|p| *p.borrow_mut() = (usize::MAX, Vec::new()));
    let key = unsafe { objc2_app_kit::NSForegroundColorAttributeName };
    HIDE.with(|hide| {
        let mine = &**hide as *const NSColor as *const u8;
        if let Some(tlm) = editor.textLayoutManager() {
            use objc2_app_kit::NSTextElementProvider as _;
            let Some(tcm) = tlm.textContentManager() else { return };
            let start = tcm.documentRange().location();
            let own = std::cell::RefCell::new(Vec::new());
            let block = block2::RcBlock::new(
                |_: std::ptr::NonNull<objc2_app_kit::NSTextLayoutManager>,
                 attrs: std::ptr::NonNull<objc2_foundation::NSDictionary<objc2_foundation::NSAttributedStringKey, AnyObject>>,
                 range: std::ptr::NonNull<objc2_app_kit::NSTextRange>|
                 -> Bool {
                    let value = unsafe { attrs.as_ref() }.objectForKey(key);
                    if value.is_some_and(|v| std::ptr::eq(&*v as *const AnyObject as *const u8, mine)) {
                        own.borrow_mut().push(objc2::Message::retain(unsafe { range.as_ref() }));
                    }
                    Bool::YES
                },
            );
            tlm.enumerateRenderingAttributesFromLocation_reverse_usingBlock(&start, false, &block);
            drop(block);
            for range in own.into_inner() {
                tlm.removeRenderingAttribute_forTextRange(key, &range);
            }
        } else if let Some(lm) = unsafe { editor.layoutManager() } {
            // Already TextKit 1 (no text layout manager): asking for its layout manager switches nothing.
            let len = editor.string().length();
            let mut i = 0;
            while i < len {
                let mut run = objc2_foundation::NSRange::new(0, 0);
                let value = unsafe { lm.temporaryAttribute_atCharacterIndex_effectiveRange(key, i, &mut run) };
                let end = (run.location + run.length).min(len);
                if value.is_some_and(|v| std::ptr::eq(&*v as *const AnyObject as *const u8, mine)) && end > run.location {
                    lm.removeTemporaryAttribute_forCharacterRange(key, objc2_foundation::NSRange::new(run.location, end - run.location));
                }
                i = end.max(i + 1);
            }
        }
    });
}

/// Hides the lines the plain composer's own `editor` cuts at its visible area's edges (`cut_lines`), and draws its
/// other lines again. Callers pass the composer's editor only. While the text fits and nothing is hidden it reads two
/// frames and returns: no layout is asked for.
fn hide_partial_lines(editor: &objc2_app_kit::NSTextView) {
    let hidden = HIDDEN.with(Cell::get);
    let vis = editor.visibleRect();
    if !hidden && !overflows(LINES.with(Cell::get), editor.frame().size.height, vis.size.height) {
        return;
    }
    let len = editor.string().length();
    let origin = editor.textContainerOrigin();
    let tlm = editor.textLayoutManager();
    let lines = match &tlm {
        Some(tlm) => lines_tk2(tlm, origin),
        None => lines_tk1(editor, origin),
    };
    let tops: Vec<(f64, f64)> = lines.iter().map(|l| (l.top, l.bottom)).collect();
    let cut: Vec<(usize, usize)> = cut_lines(&tops, vis.origin.y, vis.origin.y + vis.size.height)
        .into_iter()
        .map(|k| lines[k].chars)
        .filter(|&(at, n)| n > 0 && at + n <= len)
        .collect();
    if hidden && PAINTED.with(|p| p.borrow().0 == len && p.borrow().1 == cut) {
        return;
    }
    show_own_lines(editor);
    if cut.is_empty() {
        return;
    }
    let key = unsafe { objc2_app_kit::NSForegroundColorAttributeName };
    HIDE.with(|hide| {
        let value: &AnyObject = hide;
        if let Some(tlm) = &tlm {
            let Some(tcm) = tlm.textContentManager() else { return };
            for &chars in &cut {
                if let Some(range) = text_range(&tcm, chars) {
                    unsafe { tlm.addRenderingAttribute_value_forTextRange(key, Some(value), &range) };
                }
            }
        } else if let Some(lm) = unsafe { editor.layoutManager() } {
            for &(at, n) in &cut {
                unsafe { lm.addTemporaryAttribute_value_forCharacterRange(key, value, objc2_foundation::NSRange::new(at, n)) };
            }
        }
    });
    HIDDEN.with(|h| h.set(true));
    PAINTED.with(|p| *p.borrow_mut() = (len, cut));
}

#[cfg(test)]
mod cut_line_tests {
    use super::{cut_lines, kept_selection, overflows};

    /// Ten 18 pt lines (the 567-character overflow) in the composer's 101 pt visible area.
    fn ten() -> Vec<(f64, f64)> {
        (0..10).map(|i| (18.0 * i as f64, 18.0 * (i + 1) as f64)).collect()
    }

    #[test]
    fn overflow_at_the_end_hides_the_cut_top_line_only() {
        // Typing step 19 (`typing-probes`): visible from 85.37 to 186.37, the caret on the last line.
        assert_eq!(cut_lines(&ten(), 85.37, 186.37), vec![4]);
    }

    #[test]
    fn overflow_at_home_hides_the_cut_bottom_line_only() {
        // Typing step 20: the caret at 0, visible from -2.63; the sixth line (90–108) is cut at 98.37.
        assert_eq!(cut_lines(&ten(), -2.63, 98.37), vec![5]);
        // Step 21 (expanded again): 19 pt lines, visible from -1.5.
        let tall: Vec<(f64, f64)> = (0..10).map(|i| (19.0 * i as f64, 19.0 * (i + 1) as f64)).collect();
        assert_eq!(cut_lines(&tall, -1.5, 99.5), vec![5]);
        // Step 21 with the caret given back at the end: 19 pt lines scrolled to the last one (190 − 101 = 89).
        assert_eq!(cut_lines(&tall, 89.0, 190.0), vec![4]);
    }

    #[test]
    fn a_burst_one_line_past_the_field_hides_its_first_line() {
        // Typing step 17: six lines, scrolled 13.37 pt.
        let six: Vec<(f64, f64)> = (0..6).map(|i| (18.0 * i as f64, 18.0 * (i + 1) as f64)).collect();
        assert_eq!(cut_lines(&six, 13.37, 114.37), vec![0]);
    }

    #[test]
    fn text_that_fits_is_never_hidden() {
        // Steps 01–16: up to five lines, the raw visible rect a little off the text either way.
        let five: Vec<(f64, f64)> = (0..5).map(|i| (18.0 * i as f64, 18.0 * (i + 1) as f64)).collect();
        assert!(cut_lines(&five, -2.63, 98.37).is_empty());
        assert!(cut_lines(&five, 3.0, 104.0).is_empty(), "fits, even when it sits off its first line");
        assert!(cut_lines(&[(0.0, 18.0)], -1.7, 27.3).is_empty());
        assert!(cut_lines(&[], 0.0, 100.0).is_empty());
    }

    #[test]
    fn a_line_inside_by_its_slack_stays_and_a_broken_rect_hides_nothing() {
        // A whole line that reaches under a point past the edge is whole.
        assert_eq!(cut_lines(&ten(), 0.5, 90.8), vec![5]);
        assert!(cut_lines(&ten(), f64::NAN, 100.0).is_empty());
    }

    #[test]
    fn ordinary_states_never_reach_the_layout() {
        // Steps 01–16 (`climb-base` typing probes): one to five lines, the editor no taller than what it shows.
        for (lines, editor_h, visible_h) in [(1, 29.0, 29.0), (2, 47.0, 47.0), (4, 83.0, 83.0), (5, 101.0, 101.0), (5, 101.5, 101.0)] {
            assert!(!overflows(lines, editor_h, visible_h), "{lines} lines, editor {editor_h} in {visible_h}");
        }
        assert!(!overflows(1, f64::NAN, 29.0));
    }

    #[test]
    fn overflowing_text_is_measured() {
        // Steps 17, 19–21: six or ten lines; either the island's count or the editor's height says so.
        assert!(overflows(6, 101.0, 101.0), "the count first, before the editor has grown");
        assert!(overflows(10, 186.0, 101.0));
        assert!(overflows(5, 114.0, 101.0), "the editor grew before the count arrived");
    }

    #[test]
    fn the_same_draft_gets_its_caret_back() {
        // Step 21: the 567-character draft, the caret at its end as it was pulled up.
        let draft = "x".repeat(567);
        assert_eq!(kept_selection(Some((draft.as_str(), (567, 0))), &draft), Some((567, 0)));
        assert_eq!(kept_selection(Some(("hello", (1, 3))), "hello"), Some((1, 3)), "a selection too");
        // UTF-16: 'ń' is one unit, '😀' two.
        assert_eq!(kept_selection(Some(("dzień 😀", (8, 0))), "dzień 😀"), Some((8, 0)));
    }

    #[test]
    fn another_draft_or_a_stale_selection_keeps_appkits() {
        assert_eq!(kept_selection(None, "hello"), None);
        assert_eq!(kept_selection(Some(("hello", (5, 0))), "hello!"), None, "the draft changed");
        assert_eq!(kept_selection(Some(("hello", (5, 0))), ""), None, "cleared");
        assert_eq!(kept_selection(Some(("hi", (1, 5))), "hi"), None, "past its end");
        assert_eq!(kept_selection(Some(("hi", (usize::MAX, 1))), "hi"), None);
    }
}

// ---- end typing steps 17–21 ----

#[cfg(test)]
mod wrap_tests {
    use super::{lines_for, same_frame};
    use crate::mac::util::rect;

    #[test]
    fn one_line_with_the_cells_own_points_is_one_line() {
        assert_eq!(lines_for(18.0, 18.0), 1);
        assert_eq!(lines_for(20.0, 18.0), 1);
        assert_eq!(lines_for(0.0, 18.0), 1);
    }

    #[test]
    fn wrapped_text_counts_its_lines() {
        assert_eq!(lines_for(36.0 + 2.0, 18.0), 2);
        assert_eq!(lines_for(5.0 * 18.0 + 2.0, 18.0), 5);
        assert_eq!(lines_for(40.0 * 18.0, 18.0), 40, "past the shown lines: the island caps them, not the count");
    }

    #[test]
    fn a_broken_measure_is_one_line() {
        assert_eq!(lines_for(f64::NAN, 18.0), 1);
        assert_eq!(lines_for(36.0, 0.0), 1);
        assert_eq!(lines_for(1.0e9, 18.0), u8::MAX);
    }

    #[test]
    fn a_frame_is_set_again_only_when_it_moved() {
        let a = rect(10.0, 20.0, 300.0, 22.0);
        assert!(same_frame(a, rect(10.001, 20.0, 300.0, 22.0)));
        assert!(!same_frame(a, rect(10.0, 20.0, 299.5, 22.0)), "a narrower field rewraps");
        assert!(!same_frame(a, rect(10.0, 20.0, 300.0, 40.0)), "a grown field");
    }
}

// ---- end bug note 2026-12-15T00-00-49-2 ----

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Takes a field off the screen. True when it was typing in (it had the keyboard): the host gives the keyboard back.
fn remove(view: &NSTextField) -> bool {
    let editing = view.currentEditor().is_some();
    if editing {
        if let Some(window) = view.window() {
            window.makeFirstResponder(None);
        }
    }
    view.removeFromSuperview();
    editing
}

/// An island rect in the click target's window: its origin at the top-centre of the window, y down.
fn local(r: Rect, (w, h): (f64, f64)) -> NSRect {
    rect(r.x + w / 2.0, h - r.y - r.h, r.w, r.h)
}

fn new_view(owner: &Target, font: crate::island::object::Font, mtm: MainThreadMarker) -> FieldView {
    let target = FieldTarget::new(owner.clone(), mtm);
    // Night 1111 [input]: the locked composer is a secure field: bullets on screen (and in the archive's screen
    // recording), and AppKit refuses copy and cut from it.
    // night1206 secret: a secret card's field is a secure one too.
    let view: Retained<NSTextField> = if matches!(owner, Target::ComposerSecret | Target::AskSecret(_)) {
        objc2_app_kit::NSSecureTextField::initWithFrame(objc2_app_kit::NSSecureTextField::alloc(mtm), rect(0.0, 0.0, 10.0, 10.0)).into_super()
    } else {
        NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(0.0, 0.0, 10.0, 10.0))
    };
    view.setBezeled(false);
    view.setBordered(false);
    view.setDrawsBackground(false);
    view.setEditable(true);
    view.setSelectable(true);
    // Bug note 2026-12-15T00-00-49-2 ("the line shifts horizontally instead of wrapping"): the plain composer wraps,
    // and the island grows it by a line for each wrapped line (`Event::ComposerLines`, `layout::composer_grow`), so no
    // line is ever cut (a wrapping field of one line's height cut its top line in half). Return still sends.
    // Every other field (an Other row, a secret) is one line that scrolls with the caret, as before.
    let wraps = matches!(owner, Target::Composer);
    view.setUsesSingleLineMode(!wraps);
    if let Some(cell) = view.cell() {
        cell.setWraps(wraps);
        cell.setScrollable(!wraps);
        if wraps {
            cell.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByWordWrapping);
            cell.setTruncatesLastVisibleLine(false);
        }
    }
    view.setFocusRingType(objc2_app_kit::NSFocusRingType::None);
    view.setFont(Some(&ns_font(font)));
    view.setTextColor(Some(&NSColor::whiteColor()));
    unsafe {
        view.setTarget(Some(&target));
        view.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        view.setAction(Some(sel!(fieldReturned:)));
        objc2_foundation::NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &target,
            sel!(fieldChanged:),
            Some(objc2_app_kit::NSControlTextDidChangeNotification),
            Some(&view),
        );
        // The plain composer's caret moves keep the caret in view (`selectionChanged:`). The field editor exists only
        // while the field edits and is shared, so every editor's changes come here and the target picks its own.
        if wraps {
            objc2_foundation::NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &target,
                sel!(selectionChanged:),
                Some(objc2_app_kit::NSTextViewDidChangeSelectionNotification),
                None,
            );
        }
    }
    let card = match owner {
        Target::AskOther { id, .. } | Target::AskSecret(id) => Some(id.clone()),
        _ => None,
    };
    FieldView { view, card, seen: String::new(), target }
}

/// Toby typed: the owner's text. An Other row answers its question's text; the composer reports whether it is empty
/// (its placeholder), and sends on Return only.
fn changed(owner: &Target, text: String) {
    match owner {
        Target::AskOther { id, question } => {
            let (id, question) = (id.clone(), *question);
            with_host(|h| h.apply(Event::AskOther { id, question, text }));
        }
        Target::Composer | Target::ComposerSecret => {
            let empty = text.is_empty();
            with_host(|h| h.apply(Event::ComposerEmpty(empty)));
            // Bug note 2026-12-15T00-00-49-2: the lines it wraps onto, each change at once (the island grows it).
            if matches!(owner, Target::Composer) {
                if let Some(field) = with_host(|h| h.fields.composer()).flatten() {
                    report_lines(&field, false);
                }
            }
        }
        // night1206 secret: only whether it holds something reaches the island, never what.
        Target::AskSecret(id) => {
            let (id, empty) = (id.clone(), text.is_empty());
            with_host(|h| h.apply(Event::AskSecretEmpty { id, empty }));
        }
        _ => {}
    }
}

/// Return in a field: an Other row brings up its card's next open question, or sends the card once none is left;
/// the composer sends its text and clears itself.
fn returned(owner: &Target, field: &NSTextField) {
    match owner {
        Target::AskOther { id, .. } => {
            let id = id.clone();
            with_host(|h| h.apply(Event::AskReturn(id)));
        }
        Target::Composer => {
            let text = field.stringValue().to_string();
            field.setStringValue(&ns(""));
            // The island makes the sent composer one line again (`Event::ComposerSent`).
            LINES.with(|l| l.set(1));
            with_host(|h| h.apply(Event::ComposerSent(text)));
        }
        // Night 1111 [input]: the secret leaves the field at once, to the app only (`Event::SecretSent`).
        Target::ComposerSecret => {
            let secret = crate::model::SecretText::new(field.stringValue().to_string().trim());
            field.setStringValue(&ns(""));
            with_host(|h| h.apply(Event::SecretSent(secret)));
        }
        // night1206 secret: Return sends the secret card's value once, to the app only, and empties the field.
        Target::AskSecret(id) => {
            let secret = crate::model::SecretText::new(field.stringValue().to_string());
            field.setStringValue(&ns(""));
            let id = id.clone();
            with_host(|h| h.apply(Event::AskSecretSent { id, secret }));
        }
        _ => {}
    }
}

// Match the UI demo's game guard against the frontmost app only. A Wine wrapper
// can expose the game's display name and the loader's executable, or vice versa.
fn game_app(name: &str) -> bool {
    let path = name.trim().to_ascii_lowercase().replace('\\', "/");
    let exe = path.rsplit('/').next().unwrap_or_default();
    (path.contains("/steamapps/common/") && !exe.ends_with(".log"))
        || matches!(exe, "democracy4.exe" | "democracy 4.exe" | "democracy 4" | "democracy4"
            | "sikarugir" | "wine" | "wine64" | "wine64-preloader" | "wine-preloader")
}

fn digits_allowed() -> bool {
    hotkey::has_action() && frontmost_allows_focus()
}

pub(crate) fn frontmost_allows_focus() -> bool {
    let Some(app) = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication() else { return false };
    let name = app.localizedName().map(|n| n.to_string());
    let path = app.executableURL().and_then(|u| u.path()).map(|p| p.to_string());
    allow_front(name.as_deref(), path.as_deref())
}

pub(crate) fn allow_front(name: Option<&str>, path: Option<&str>) -> bool {
    (name.is_some() || path.is_some()) && !name.is_some_and(game_app) && !path.is_some_and(game_app)
}

pub(crate) fn should_focus_field(requested: bool, allowed: bool) -> bool {
    requested && allowed
}

/// Option plus digit `id`: answers the card on screen with its option. `false` for an id that is not a card's digit.
pub(crate) fn digit_pressed(id: u32) -> bool {
    let Some(n) = DIGIT_IDS.iter().position(|d| *d == id) else { return false };
    // A Carbon event may already be queued when the game comes forward.
    if digits_allowed() {
        with_host(|h| h.apply(Event::AskDigit(n + 1)));
    }
    true
}

/// The digits a card with `want` options (at most four) needs, against the `registered` ones now: the indices to
/// register and the indices to release (index `k` is digit `k + 1`). A closed card wants none.
pub(crate) fn digit_change(registered: usize, want: usize) -> (Vec<usize>, Vec<usize>) {
    let want = want.min(DIGIT_IDS.len());
    if want >= registered {
        ((registered..want).collect(), Vec::new())
    } else {
        (Vec::new(), (want..registered).collect())
    }
}

fn digit_count(want: usize, allowed: bool) -> usize {
    if allowed { want.min(DIGIT_IDS.len()) } else { 0 }
}

/// Registers the digits of the card on screen (`want`: its current tab's options, at most four) and releases the rest.
/// Returns the count registered now.
pub(crate) fn sync_digits(registered: usize, want: usize, mtm: MainThreadMarker) -> usize {
    let want = digit_count(want, want > 0 && digits_allowed());
    let (register, release) = digit_change(registered, want);
    for k in register {
        if let Err(e) = hotkey::register(DIGIT_IDS[k], DIGIT_CODES[k], OPTION, mtm) {
            eprintln!("Island: Option+{} for a question: {e}", k + 1);
        }
    }
    for k in release {
        hotkey::unregister(DIGIT_IDS[k]);
    }
    want
}

#[cfg(test)]
mod digit_tests {
    use super::{allow_front, digit_change, digit_count};

    #[test]
    fn switching_apps_releases_then_restores_only_the_current_tabs_digits() {
        let game = allow_front(Some("Sikarugir"), None);
        let desktop = allow_front(Some("Finder"), None);
        let held = digit_count(4, desktop);
        let playing = digit_count(4, game);
        assert_eq!(digit_change(held, playing), (vec![], vec![0, 1, 2, 3]));
        assert_eq!(digit_change(playing, digit_count(2, game)), (vec![], vec![]));
        assert_eq!(digit_change(playing, digit_count(2, desktop)), (vec![0, 1], vec![]));
        assert_eq!(digit_change(playing, digit_count(0, desktop)), (vec![], vec![]));
    }

    #[test]
    fn game_name_or_loader_keeps_option_digits_for_the_foreground() {
        for name in ["Democracy 4", "Democracy4.exe", "Sikarugir", "Wine", "wine64", "wine-preloader",
                     "/opt/bin/wine64-preloader", r"C:\Games\Democracy 4.exe", "/SteamApps/common/Test/Test"] {
            assert!(!allow_front(Some(name), Some("/bin/other")), "{name}");
            assert!(!allow_front(Some("Other"), Some(name)), "{name}");
        }
        assert!(!allow_front(None, None));
        assert!(allow_front(Some("Finder"), None));
        assert!(allow_front(None, Some("/Applications/Steam.app/Contents/MacOS/steam_osx")));
        assert!(allow_front(Some("Wine Notes"), Some("/tmp/Democracy4.exe.log")));
    }

    #[test]
    fn a_two_option_tab_registers_exactly_one_and_two() {
        assert_eq!(digit_change(0, 2), (vec![0, 1], vec![]));
    }

    #[test]
    fn field_focus_yields_to_frontmost_game() {
        assert!(!super::should_focus_field(true, allow_front(Some("Sikarugir"), None)));
        assert!(!super::should_focus_field(true, allow_front(Some("Democracy 4"), Some("/bin/other"))));
        assert!(!super::should_focus_field(true, allow_front(Some("Other"), Some("/opt/bin/wine"))));
        assert!(!super::should_focus_field(true, allow_front(None, None)));
        assert!(!super::should_focus_field(false, allow_front(Some("Finder"), None)));
        assert!(super::should_focus_field(true, allow_front(Some("Finder"), None)));
    }

    #[test]
    fn a_four_option_tab_registers_one_to_four() {
        assert_eq!(digit_change(0, 4), (vec![0, 1, 2, 3], vec![]));
    }

    #[test]
    fn a_closed_card_registers_none_and_releases_what_it_held() {
        assert_eq!(digit_change(0, 0), (vec![], vec![]));
        assert_eq!(digit_change(4, 0), (vec![], vec![0, 1, 2, 3]));
    }

    #[test]
    fn a_tab_change_releases_the_digits_it_no_longer_has() {
        assert_eq!(digit_change(4, 2), (vec![], vec![2, 3]));
        assert_eq!(digit_change(2, 4), (vec![2, 3], vec![]));
    }
}
