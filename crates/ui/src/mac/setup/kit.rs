//! Setup's drawn pieces, after the approved prototype (`Projects/Heimdall/lab/setup-wizard`, its CSS): plates (cards,
//! model cards, fields), pads (tiles, voice tiles, mark cells, buttons, chips), the page dots and the app tile. Every
//! piece draws in `drawRect:` from its own state, so offscreen renders show exactly what the window shows, and nothing
//! draws at rest.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing as _, NSAutoresizingMaskOptions as Mask, NSBezierPath, NSButton, NSColor,
    NSCompositingOperation, NSControlSize, NSFocusRingType, NSFont, NSGradient, NSGraphicsContext, NSImage,
    NSLineBreakMode, NSProgressIndicator, NSProgressIndicatorStyle, NSTextAlignment, NSTextField, NSView,
};
use objc2_core_graphics::CGContext;
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use super::super::util::{attributed, ns, rect};
use crate::identity::Icon;

// ---- the prototype's palette (`:root`) ----

pub(crate) fn hex(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let c = |shift: u32| ((rgb >> shift) & 0xff) as f64 / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(c(16), c(8), c(0), alpha)
}
pub(crate) fn white(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha)
}
pub(crate) const BLUE: u32 = 0x0A84FF;
pub(crate) const GREEN: u32 = 0x30D158;
pub(crate) const ORANGE: u32 = 0xFF9F0A;
pub(crate) const INDIGO: u32 = 0x5E5CE6;
pub(crate) const PURPLE: u32 = 0xBF5AF2;
pub(crate) const TEAL: u32 = 0x30B0C7;
/// `.mcard .mr em`: "Suggested".
pub(crate) const YELLOW: u32 = 0xFFD60A;
/// The window (`#win`): refined Apple-dark obsidian canvas (zero banding, crisp tonal separation).
pub(crate) const BACKGROUND: u32 = 0x0B0D12;
pub(crate) fn t1() -> Retained<NSColor> { white(0.96) }
pub(crate) fn t2() -> Retained<NSColor> { white(0.70) }
pub(crate) fn t3() -> Retained<NSColor> { white(0.50) }
pub(crate) fn sep() -> Retained<NSColor> { white(0.095) }
pub(crate) fn fill() -> Retained<NSColor> { white(0.064) }
pub(crate) fn fill2() -> Retained<NSColor> { white(0.125) }
pub(crate) fn blue() -> Retained<NSColor> { hex(BLUE, 1.0) }

pub(crate) fn weight(size: f64, w: f64) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, w)
}
pub(crate) fn regular(size: f64) -> Retained<NSFont> { weight(size, 0.0) }
pub(crate) fn medium(size: f64) -> Retained<NSFont> { weight(size, unsafe { objc2_app_kit::NSFontWeightMedium }) }
pub(crate) fn semibold(size: f64) -> Retained<NSFont> { weight(size, unsafe { objc2_app_kit::NSFontWeightSemibold }) }
pub(crate) fn bold(size: f64) -> Retained<NSFont> { weight(size, unsafe { objc2_app_kit::NSFontWeightBold }) }
pub(crate) fn tabular(size: f64, w: f64) -> Retained<NSFont> { NSFont::monospacedDigitSystemFontOfSize_weight(size, w) }

fn rounded(r: NSRect, radius: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius)
}

fn inset(r: NSRect, d: f64) -> NSRect {
    rect(r.origin.x + d, r.origin.y + d, r.size.width - 2.0 * d, r.size.height - 2.0 * d)
}

/// `box-shadow: 0 0 0 Wpx color inset`: a ring inside the edge.
fn ring(r: NSRect, radius: f64, color: &NSColor, width: f64) {
    let path = rounded(inset(r, width / 2.0), (radius - width / 2.0).max(0.0));
    path.setLineWidth(width);
    color.setStroke();
    path.stroke();
}

/// `image` (a template symbol or mark) in `color`, aspect-fit and centred in `r`; a non-template image as it is.
pub(crate) fn draw_image(image: &NSImage, r: NSRect, color: Option<&NSColor>) {
    let size = image.size();
    if size.width <= 0.0 || size.height <= 0.0 {
        return;
    }
    let k = (r.size.width / size.width).min(r.size.height / size.height);
    let (w, h) = (size.width * k, size.height * k);
    let at = rect(r.origin.x + (r.size.width - w) / 2.0, r.origin.y + (r.size.height - h) / 2.0, w, h);
    let draw = || unsafe { image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(at, NSRect::ZERO, NSCompositingOperation::SourceOver, 1.0, true, None) };
    let Some(color) = color.filter(|_| image.isTemplate()) else {
        draw();
        return;
    };
    let Some(context) = NSGraphicsContext::currentContext() else { return };
    let cg = context.CGContext();
    CGContext::save_g_state(Some(&cg));
    CGContext::set_alpha(Some(&cg), color.alphaComponent());
    unsafe { CGContext::begin_transparency_layer(Some(&cg), None) };
    draw();
    color.colorWithAlphaComponent(1.0).set();
    objc2_app_kit::NSRectFillUsingOperation(at, NSCompositingOperation::SourceAtop);
    CGContext::end_transparency_layer(Some(&cg));
    CGContext::restore_g_state(Some(&cg));
}

/// One line in `r`, cut with an ellipsis where it would pass `r`'s right edge.
pub(crate) fn draw_truncated(text: &str, font: &NSFont, color: &NSColor, r: NSRect) {
    let style = objc2_app_kit::NSMutableParagraphStyle::new();
    style.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    let s = objc2_foundation::NSMutableAttributedString::initWithAttributedString(objc2_foundation::NSMutableAttributedString::alloc(), &attributed(text, font, color));
    let range = objc2_foundation::NSRange::new(0, text.encode_utf16().count());
    unsafe { s.addAttribute_value_range(objc2_app_kit::NSParagraphStyleAttributeName, AsRef::<AnyObject>::as_ref(&*style), range) };
    s.drawInRect(r);
}

/// One line centred on `cx`, its top at `y`; clipped to `max` wide by truncation.
pub(crate) fn draw_centered(text: &str, font: &NSFont, color: &NSColor, cx: f64, y: f64, max: f64) {
    let s = attributed(text, font, color);
    let size = s.size();
    let w = size.width.min(max);
    s.drawInRect(rect((cx - w / 2.0).round(), y, w.ceil() + 1.0, size.height.ceil()));
}

/// A symbol as a template image at `size` points.
/// One colour: a symbol with a hierarchical layer (the laptop's screen) would tint two-tone.
pub(crate) fn symbol(name: &str, size: f64, w: f64) -> Option<Retained<NSImage>> {
    let image = super::super::util::symbol_sized(name, size, w)?;
    let mono = objc2_app_kit::NSImageSymbolConfiguration::configurationPreferringMonochrome();
    image.imageWithSymbolConfiguration(&mono).or(Some(image))
}

/// An app's own icon from its bundle (its `.icns`), as Finder shows it.
pub(crate) fn app_icon(path: &std::path::Path) -> Retained<NSImage> {
    objc2_app_kit::NSWorkspace::sharedWorkspace().iconForFile(&ns(&path.to_string_lossy()))
}

// ---- plates: cards, model cards, fields ----

pub struct PlateIvars {
    fill: RefCell<Option<Retained<NSColor>>>,
    /// Top and bottom colours of a vertical gradient (under the fill).
    gradient: RefCell<Option<(Retained<NSColor>, Retained<NSColor>)>>,
    ring: RefCell<Option<(Retained<NSColor>, f64)>>,
    radius: Cell<f64>,
    /// Hairlines between rows: their y, from `line_inset` to the right edge.
    lines: RefCell<Vec<f64>>,
    line_inset: Cell<f64>,
}

define_class!(
    /// A rounded plate: the prototype's `.card`, `.mcard`, `.perm`, `.acts`, the fields' wells and the model icons.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupPlate"]
    #[ivars = PlateIvars]
    pub struct Plate;

    impl Plate {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }
    }
);

impl Plate {
    pub(crate) fn new(frame: NSRect, radius: f64, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PlateIvars {
            fill: RefCell::new(Some(fill())),
            gradient: RefCell::new(None),
            ring: RefCell::new(None),
            radius: Cell::new(radius),
            lines: RefCell::new(vec![]),
            line_inset: Cell::new(16.0),
        });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// `.card`: elevated dark-glass surface with crisp hairline and subtle top specular edge.
    pub(crate) fn card(frame: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let p = Self::new(frame, 14.0, mtm);
        p.set_ring(Some((white(0.13), 0.75)));
        p
    }

    pub(crate) fn set_fill(&self, color: Option<Retained<NSColor>>) {
        *self.ivars().fill.borrow_mut() = color;
        self.setNeedsDisplay(true);
    }
    pub(crate) fn set_gradient(&self, colors: Option<(Retained<NSColor>, Retained<NSColor>)>) {
        *self.ivars().gradient.borrow_mut() = colors;
        self.setNeedsDisplay(true);
    }
    pub(crate) fn set_ring(&self, ring: Option<(Retained<NSColor>, f64)>) {
        *self.ivars().ring.borrow_mut() = ring;
        self.setNeedsDisplay(true);
    }
    /// Selected (`.mcard.on`, `.tile.on`): blue 14% with a 2 pt blue ring; otherwise a card.
    pub(crate) fn set_selected(&self, on: bool) {
        if on {
            self.set_fill(Some(hex(BLUE, 0.14)));
            self.set_ring(Some((blue(), 2.0)));
        } else {
            self.set_fill(Some(fill()));
            self.set_ring(Some((white(0.06), 1.0)));
        }
    }
    pub(crate) fn set_lines(&self, lines: Vec<f64>, inset: f64) {
        *self.ivars().lines.borrow_mut() = lines;
        self.ivars().line_inset.set(inset);
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let b = self.bounds();
        let radius = self.ivars().radius.get();
        let path = rounded(b, radius);
        if let Some((top, bottom)) = self.ivars().gradient.borrow().as_ref() {
            // Flipped: 90 degrees runs from the top down.
            if let Some(g) = NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), top, bottom) {
                g.drawInBezierPath_angle(&path, 90.0);
            }
        }
        if let Some(f) = self.ivars().fill.borrow().as_ref() {
            f.setFill();
            path.fill();
        }
        let inset = self.ivars().line_inset.get();
        for y in self.ivars().lines.borrow().iter() {
            sep().setFill();
            objc2_app_kit::NSRectFillUsingOperation(rect(inset, *y, b.size.width - inset, 1.0), NSCompositingOperation::SourceOver);
        }
        if let Some((color, width)) = self.ivars().ring.borrow().as_ref() {
            ring(b, radius, color, *width);
        }
        // Subtle 0.5pt top inner specular sheen on dark-glass cards (T2 greyscale depth).
        if self.ivars().fill.borrow().is_some() && radius >= 12.0 && b.size.height >= 40.0 {
            white(0.085).setFill();
            objc2_app_kit::NSRectFillUsingOperation(rect(radius, 0.75, (b.size.width - 2.0 * radius).max(0.0), 0.5), NSCompositingOperation::SourceOver);
        }
    }
}

/// A model card's icon (`.mcard .mic`): a 40-pt rounded square in a blue-to-indigo gradient with a white symbol.
pub(crate) fn model_icon(parent: &NSView, symbol_name: &str, x: f64, y: f64, side: f64, mtm: MainThreadMarker) -> Retained<Plate> {
    badge_icon(parent, symbol_name, BLUE, x, y, side, mtm)
}

/// Refined frameless Apple-native glyph holder (zero colored squircle boxes).
pub(crate) fn badge_icon(parent: &NSView, symbol_name: &str, _rgb: u32, x: f64, y: f64, side: f64, mtm: MainThreadMarker) -> Retained<Plate> {
    let plate = Plate::new(rect(x, y, side, side), 0.0, mtm);
    plate.set_fill(None);
    plate.set_ring(None);
    let glyph = (side * 0.72).clamp(18.0, 24.0).round();
    let image = image_view(
        rect(((side - glyph) / 2.0).round(), ((side - glyph) / 2.0).round(), glyph, glyph),
        symbol(symbol_name, glyph * 0.82, unsafe { objc2_app_kit::NSFontWeightMedium }),
        Some(&white(0.84)),
        mtm,
    );
    plate.addSubview(&image);
    parent.addSubview(&plate);
    plate
}

/// Updates an existing frameless glyph plate's symbol or real product logo in place.
pub(crate) fn set_badge_icon(plate: &Plate, symbol_name: &str, _rgb: u32) {
    let side = plate.bounds().size.width.max(24.0);
    let glyph = (side * 0.72).clamp(18.0, 24.0).round();
    plate.set_fill(None);
    plate.set_gradient(None);
    plate.set_ring(None);
    if let Some(iv) = plate.subviews().iter().filter_map(|v| v.downcast::<objc2_app_kit::NSImageView>().ok()).next() {
        iv.setImage(symbol(symbol_name, glyph * 0.82, unsafe { objc2_app_kit::NSFontWeightMedium }).as_deref());
        iv.setContentTintColor(Some(&white(0.84)));
    }
}

/// Sets a real bundled product logo image inside a frameless icon plate (e.g. Muse, T3 Code).
pub(crate) fn set_badge_image(plate: &Plate, image: Option<Retained<NSImage>>, tint: Option<&NSColor>) {
    plate.set_fill(None);
    plate.set_gradient(None);
    plate.set_ring(None);
    if let Some(iv) = plate.subviews().iter().filter_map(|v| v.downcast::<objc2_app_kit::NSImageView>().ok()).next() {
        iv.setImage(image.as_deref());
        iv.setContentTintColor(tint);
    }
}

/// A compact rounded capsule badge (for language coverage, "Recommended", section counts).
pub(crate) fn pill_view(parent: &NSView, label: &str, rgb: u32, alpha: f64, fg: &NSColor, mtm: MainThreadMarker) -> (Retained<Plate>, Retained<NSTextField>) {
    let font = semibold(11.5);
    let w = (super::super::util::text_width(label, &font) + 14.0).ceil();
    let h = 21.0;
    let p = Plate::new(rect(0.0, 0.0, w, h), h / 2.0, mtm);
    p.set_fill(Some(hex(rgb, alpha)));
    p.set_ring(Some((hex(rgb, (alpha * 1.8).min(0.65)), 0.75)));
    let tf = text(&p, label, &font, fg, 0.0, ((h - line_height(&font)) / 2.0).round(), w, NSTextAlignment::Center, mtm);
    parent.addSubview(&p);
    (p, tf)
}

pub(crate) fn image_view(frame: NSRect, image: Option<Retained<NSImage>>, tint: Option<&NSColor>, mtm: MainThreadMarker) -> Retained<objc2_app_kit::NSImageView> {
    let view = objc2_app_kit::NSImageView::new(mtm);
    view.setFrame(frame);
    view.setImage(image.as_deref());
    view.setContentTintColor(tint);
    view.setImageScaling(objc2_app_kit::NSImageScaling::ScaleProportionallyUpOrDown);
    view
}

// ---- labels ----

/// A one-line label at `(x, y)`, `width` wide (0: its own width); `align` left, centre or right.
pub(crate) fn text(parent: &NSView, s: &str, font: &NSFont, color: &NSColor, x: f64, y: f64, width: f64, align: NSTextAlignment, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&ns(s), mtm);
    field.setFont(Some(font));
    field.setTextColor(Some(color));
    field.setAlignment(align);
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    field.sizeToFit();
    let size = field.frame().size;
    field.setFrame(rect(x, y, if width > 0.0 { width } else { size.width }, size.height));
    parent.addSubview(&field);
    field
}

/// Sets a label's text and, when it hugs its text, its width (keeping the left or right edge).
pub(crate) fn retext(field: &NSTextField, s: &str, keep_right: bool) {
    field.setStringValue(&ns(s));
    let old = field.frame();
    field.sizeToFit();
    let size = field.frame().size;
    let x = if keep_right { old.origin.x + old.size.width - size.width } else { old.origin.x };
    field.setFrame(rect(x, old.origin.y, size.width, size.height));
}

/// A label's text height for `font` (one line).
pub(crate) fn line_height(font: &NSFont) -> f64 {
    attributed("Ag", font, &t1()).size().height.ceil()
}

/// The page's title: `.page h1` (28 pt bold) or `h1.q` (24 pt, two lines), centred across `width`.
pub(crate) fn heading(parent: &NSView, s: &str, size: f64, y: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let field = NSTextField::wrappingLabelWithString(&ns(s), mtm);
    field.setFont(Some(&bold(size)));
    field.setTextColor(Some(&t1()));
    field.setAlignment(NSTextAlignment::Center);
    let w = parent.frame().size.width;
    let lines = s.matches('\n').count() as f64 + 1.0;
    let h = (size * 1.25 * lines).ceil();
    field.setFrame(rect(0.0, y, w, h));
    field.setAutoresizingMask(Mask::ViewWidthSizable);
    parent.addSubview(&field);
    field
}

pub(crate) fn spinner(frame: NSRect, mtm: MainThreadMarker) -> Retained<NSProgressIndicator> {
    let spinner = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm), frame);
    spinner.setStyle(NSProgressIndicatorStyle::Spinning);
    spinner.setControlSize(NSControlSize::Small);
    spinner.setDisplayedWhenStopped(false);
    spinner
}

// ---- pads: tiles, voices, marks, buttons ----

/// What a pad draws.
pub(crate) enum Look {
    /// `.tile`, 132 × 96: a mark (a template tinted white, or an app icon as it is), the title, a caption under it.
    Tile { image: Option<Retained<NSImage>>, image_side: f64, title: String, caption: Option<(String, Retained<NSColor>)> },
    /// `.vt`, a voice speaker tile: crisp native flag, speaker name, subtle timbre detail, and active acoustic bars.
    Voice { name: String, flag: String, lang: Option<String> },
    /// Level-1 language selector pill in the two-level Language -> Speaker Voice picker.
    LangPill { flag: String, name: String },
    /// `.mk`, 40 × 40: one mark.
    Mark(Icon),
    /// `.btn`: primary (blue) or secondary; `small` is `.btn.sm`.
    Button { title: String, primary: bool, small: bool },
    /// Interactive checkbox row for the Dynamic Copy Agent Setup Prompt builder (real product asset or clean glyph).
    CheckRow { image: Option<Retained<NSImage>>, symbol: String, title: String, summary: String, checked: bool },
    /// Selectable voice pack card (Pokka Mini vs. Pokka Full) with visual language flags.
    PackCard { symbol: String, title: String, subtitle: String, size: String, flags: String, suggested: bool },
}

pub struct PadIvars {
    look: RefCell<Look>,
    selected: Cell<bool>,
    hovered: Cell<bool>,
}

define_class!(
    /// A clickable drawn control: a button whose cell never draws (the look is `Look`); target, action, tag, key
    /// equivalent and accessibility are the button's own.
    #[unsafe(super(NSButton, objc2_app_kit::NSControl, NSView, objc2_app_kit::NSResponder, objc2::runtime::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupPad"]
    #[ivars = PadIvars]
    pub struct Pad;

    impl Pad {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            false
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&objc2_app_kit::NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            for area in self.trackingAreas().iter() {
                self.removeTrackingArea(&area);
            }
            let opts = objc2_app_kit::NSTrackingAreaOptions::MouseEnteredAndExited
                | objc2_app_kit::NSTrackingAreaOptions::ActiveInKeyWindow
                | objc2_app_kit::NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                objc2_app_kit::NSTrackingArea::initWithRect_options_owner_userInfo(
                    objc2_app_kit::NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    opts,
                    Some(AsRef::<AnyObject>::as_ref(self)),
                    None,
                )
            };
            self.addTrackingArea(&area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &objc2_app_kit::NSEvent) {
            if !self.ivars().hovered.replace(true) {
                self.redraw();
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &objc2_app_kit::NSEvent) {
            if self.ivars().hovered.replace(false) {
                self.redraw();
            }
        }
    }
);

impl Pad {
    pub(crate) fn new(frame: NSRect, look: Look, target: &AnyObject, action: Sel, tag: isize, mtm: MainThreadMarker) -> Retained<Self> {
        let title = match &look {
            Look::Tile { title, .. }
            | Look::Voice { name: title, .. }
            | Look::LangPill { name: title, .. }
            | Look::Button { title, .. }
            | Look::CheckRow { title, .. }
            | Look::PackCard { title, .. } => title.clone(),
            Look::Mark(icon) => super::super::personalise::mark_title(icon),
        };
        let this = Self::alloc(mtm).set_ivars(PadIvars { look: RefCell::new(look), selected: Cell::new(false), hovered: Cell::new(false) });
        let pad: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        pad.setTitle(&ns(&title));
        pad.setBordered(false);
        pad.setFocusRingType(NSFocusRingType::None);
        pad.setTag(tag);
        unsafe {
            pad.setTarget(Some(target));
            pad.setAction(Some(action));
        }
        pad
    }

    /// A footer or card button sized to its title (`min` wide at least).
    pub(crate) fn button(title: &str, primary: bool, small: bool, min: f64, target: &AnyObject, action: Sel, mtm: MainThreadMarker) -> Retained<Self> {
        let pad = Self::new(rect(0.0, 0.0, 10.0, 10.0), Look::Button { title: title.into(), primary, small }, target, action, 0, mtm);
        pad.fit(min);
        pad
    }

    /// A button's width from its title: padding 18 (14 small) a side, at least `min`.
    pub(crate) fn fit(&self, min: f64) {
        let Look::Button { title, small, .. } = &*self.ivars().look.borrow() else { return };
        let (h, pad, size) = if *small { (28.0, 14.0, 13.0) } else { (32.0, 18.0, 14.0) };
        let w = (attributed(title, &medium(size), &t1()).size().width + 2.0 * pad).ceil().max(min);
        let f = self.frame();
        self.setFrame(rect(f.origin.x, f.origin.y, w, h));
    }

    pub(crate) fn retitle(&self, title: &str, min: f64) {
        if let Look::Button { title: t, .. } = &mut *self.ivars().look.borrow_mut() {
            if t == title {
                return;
            }
            *t = title.into();
        }
        self.setTitle(&ns(title));
        let right = self.frame().origin.x + self.frame().size.width;
        self.fit(min);
        let f = self.frame();
        self.setFrameOrigin(NSPoint::new(right - f.size.width, f.origin.y));
        self.redraw();
    }

    fn redraw(&self) {
        AsRef::<NSView>::as_ref(self).setNeedsDisplay(true);
    }

    pub(crate) fn label(&self) -> String {
        self.title().to_string()
    }

    pub(crate) fn is_selected(&self) -> bool {
        self.ivars().selected.get()
    }

    pub(crate) fn set_selected(&self, on: bool) {
        if self.ivars().selected.replace(on) != on {
            self.redraw();
        }
    }

    pub(crate) fn set_look(&self, look: Look) {
        // VoiceOver reads the button's title: it follows the drawn one.
        if let Look::Tile { title, .. }
            | Look::Voice { name: title, .. }
            | Look::LangPill { name: title, .. }
            | Look::Button { title, .. }
            | Look::CheckRow { title, .. }
            | Look::PackCard { title, .. } = &look
        {
            self.setTitle(&ns(title));
        }
        *self.ivars().look.borrow_mut() = look;
        self.redraw();
    }

    fn draw(&self) {
        let b = self.bounds();
        let on = self.ivars().selected.get();
        let hovered = self.ivars().hovered.get();
        let enabled = self.isEnabled();
        let pressed = self.isHighlighted();
        let Some(context) = NSGraphicsContext::currentContext() else { return };
        let cg = context.CGContext();
        CGContext::save_g_state(Some(&cg));
        match &*self.ivars().look.borrow() {
            Look::Button { .. } if !enabled => CGContext::set_alpha(Some(&cg), 0.35),
            Look::Tile { .. } | Look::Voice { .. } if !enabled => CGContext::set_alpha(Some(&cg), 0.45),
            _ => {}
        }
        unsafe { CGContext::begin_transparency_layer(Some(&cg), None) };
        match &*self.ivars().look.borrow() {
            Look::Tile { image, image_side, title, caption } => {
                let path = rounded(b, 12.0);
                (if on { hex(BLUE, 0.16) } else { fill() }).setFill();
                path.fill();
                if on { ring(b, 12.0, &blue(), 2.0) } else { ring(b, 12.0, &white(0.06), 1.0) }
                let title_font = medium(13.5);
                let caption_font = medium(11.5);
                let title_h = line_height(&title_font);
                // The icon and title sit where a plain tile has them; a caption hangs under the title.
                let gap = 9.0;
                let total = 30.0 + gap + title_h;
                let top = ((b.size.height - total) / 2.0).round();
                if let Some(image) = image {
                    let side = *image_side;
                    draw_image(image, rect((b.size.width - side) / 2.0, top + (30.0 - side) / 2.0, side, side), Some(&white(0.92)));
                }
                let cx = b.size.width / 2.0;
                draw_centered(title, &title_font, &*if on { NSColor::whiteColor() } else { t1() }, cx, top + 30.0 + gap, b.size.width - 12.0);
                if let Some((caption, color)) = caption {
                    draw_centered(caption, &caption_font, color, cx, top + 30.0 + gap + title_h, b.size.width - 12.0);
                }
            }
            Look::Voice { name, flag, lang } => {
                let path = rounded(b, 11.0);
                let bg = if on { hex(BLUE, 0.17) } else if hovered && enabled { white(0.085) } else { white(0.048) };
                bg.setFill();
                path.fill();
                if on {
                    ring(b, 11.0, &hex(BLUE, 0.90), 1.5);
                } else if hovered && enabled {
                    ring(b, 11.0, &white(0.18), 0.75);
                } else {
                    ring(b, 11.0, &white(0.095), 0.75);
                }
                // Left: crisp native country/language flag.
                let flag_font = regular(17.0);
                let fh = line_height(&flag_font);
                draw_centered(flag, &flag_font, &NSColor::whiteColor(), 21.0, ((b.size.height - fh) / 2.0).round() - 1.0, 24.0);
                // Right: luminous blue 3-bar mini acoustic indicator when selected.
                let mut right_limit = b.size.width - 10.0;
                if on {
                    let bx = b.size.width - 22.0;
                    let mid = b.size.height / 2.0;
                    let heights = [7.0_f64, 13.0, 9.0];
                    blue().setFill();
                    for (k, h) in heights.iter().enumerate() {
                        rounded(rect(bx + k as f64 * 4.5, mid - h / 2.0, 2.5, *h), 1.25).fill();
                    }
                    right_limit = bx - 6.0;
                }
                let x = 37.0;
                let tw = (right_limit - x).max(20.0);
                if let Some(sub) = lang.as_deref().filter(|s| !s.is_empty()) {
                    let nf = semibold(13.5);
                    let sf = regular(11.0);
                    draw_truncated(name, &nf, &*if on { NSColor::whiteColor() } else { t1() }, rect(x, 7.0, tw, line_height(&nf)));
                    draw_truncated(sub, &sf, &*if on { white(0.76) } else { t2() }, rect(x, 25.0, tw, line_height(&sf)));
                } else {
                    let font = medium(13.5);
                    draw_truncated(name, &font, &*if on { NSColor::whiteColor() } else { t1() }, rect(x, ((b.size.height - line_height(&font)) / 2.0).round(), tw, line_height(&font)));
                }
            }
            Look::LangPill { flag, name } => {
                let r = b.size.height / 2.0;
                let path = rounded(b, r);
                let bg = if on { hex(BLUE, 0.22) } else if hovered && enabled { white(0.09) } else { white(0.05) };
                bg.setFill();
                path.fill();
                if on {
                    ring(b, r, &hex(BLUE, 0.90), 1.25);
                } else if hovered && enabled {
                    ring(b, r, &white(0.18), 0.75);
                } else {
                    ring(b, r, &white(0.095), 0.75);
                }
                let ff = regular(12.0);
                let fh = line_height(&ff);
                draw_centered(flag, &ff, &NSColor::whiteColor(), 13.0, ((b.size.height - fh) / 2.0).round() - 0.5, 16.0);
                let nf = if on { semibold(11.0) } else { medium(11.0) };
                let nh = line_height(&nf);
                draw_truncated(name, &nf, &*if on { NSColor::whiteColor() } else { t1() }, rect(22.0, ((b.size.height - nh) / 2.0).round(), (b.size.width - 26.0).max(20.0), nh));
            }
            Look::CheckRow { image, symbol: sym, title, summary, checked } => {
                let path = rounded(b, 10.0);
                if hovered && enabled {
                    white(0.045).setFill();
                    path.fill();
                } else if pressed {
                    white(0.08).setFill();
                    path.fill();
                }
                // Left: real product asset or clean frameless monochrome glyph (ZERO colored squircle box).
                let icon_side = 22.0;
                let ir = rect(14.0, ((b.size.height - icon_side) / 2.0).round(), icon_side, icon_side);
                let fg = if *checked { white(0.92) } else { white(0.42) };
                if let Some(img) = image {
                    draw_image(img, ir, Some(&fg));
                } else if let Some(img) = symbol(sym, 17.0, unsafe { objc2_app_kit::NSFontWeightMedium }) {
                    draw_image(&img, ir, Some(&fg));
                }
                // Right checkbox rounded-square toggle (18x18) — reads as a configurable section selector, not a completed step (`R2`).
                let cb_side = 18.0;
                let cb = rect(b.size.width - 14.0 - cb_side, ((b.size.height - cb_side) / 2.0).round(), cb_side, cb_side);
                let cbp = rounded(cb, 5.0);
                if *checked {
                    hex(BLUE, 0.22).setFill();
                    cbp.fill();
                    ring(cb, 5.0, &hex(BLUE, 0.85), 1.25);
                    if let Some(chk) = symbol("checkmark", 9.5, unsafe { objc2_app_kit::NSFontWeightBold }) {
                        draw_image(&chk, inset(cb, 3.5), Some(&hex(BLUE, 1.0)));
                    }
                } else {
                    white(0.04).setFill();
                    cbp.fill();
                    ring(cb, 5.0, &white(0.24), 1.0);
                }
                let tx = 48.0;
                let tw = (cb.origin.x - tx - 12.0).max(60.0);
                let tf = semibold(13.5);
                let sf = regular(12.0);
                draw_truncated(title, &tf, &*if *checked { t1() } else { t2() }, rect(tx, 8.0, tw, line_height(&tf)));
                draw_truncated(summary, &sf, &t2(), rect(tx, 26.0, tw, line_height(&sf)));
            }
            Look::PackCard { symbol: sym, title, subtitle, size, flags, suggested } => {
                let path = rounded(b, 14.0);
                let bg = if on { hex(BLUE, 0.16) } else if hovered && enabled { white(0.08) } else { white(0.05) };
                bg.setFill();
                path.fill();
                if on {
                    ring(b, 14.0, &hex(BLUE, 0.90), 1.5);
                } else if hovered && enabled {
                    ring(b, 14.0, &white(0.18), 0.75);
                } else {
                    ring(b, 14.0, &white(0.105), 0.75);
                }
                // Top-left: clean frameless glyph.
                let ir = rect(14.0, 14.0, 22.0, 22.0);
                let icon_c = if on { blue() } else { white(0.84) };
                if let Some(img) = symbol(sym, 18.0, unsafe { objc2_app_kit::NSFontWeightMedium }) {
                    draw_image(&img, ir, Some(&icon_c));
                }
                // Top-right: reserved checkmark slot + size + optional Suggested label (NEVER collides with bottom flag strip).
                let check_slot = 24.0;
                if on {
                    let cb = rect(b.size.width - 14.0 - 18.0, 14.0, 18.0, 18.0);
                    blue().setFill();
                    NSBezierPath::bezierPathWithOvalInRect(cb).fill();
                    if let Some(chk) = symbol("checkmark", 9.5, unsafe { objc2_app_kit::NSFontWeightBold }) {
                        draw_image(&chk, inset(cb, 4.0), Some(&NSColor::whiteColor()));
                    }
                }
                let sz_font = tabular(14.0, unsafe { objc2_app_kit::NSFontWeightSemibold });
                let sz_w = attributed(size, &sz_font, &NSColor::whiteColor()).size().width.ceil() + 2.0;
                let sg_font = medium(11.0);
                let sg_w = if *suggested { attributed("Suggested", &sg_font, &t2()).size().width.ceil() + 2.0 } else { 0.0 };
                let right_x = b.size.width - 14.0 - if on { check_slot } else { 0.0 };
                let right_w = sz_w.max(sg_w) + if on { check_slot } else { 0.0 };
                attributed(size, &sz_font, &NSColor::whiteColor()).drawInRect(rect(right_x - sz_w, 14.0, sz_w, line_height(&sz_font)));
                if *suggested {
                    let sg_color = if on { hex(BLUE, 0.95) } else { t2() };
                    attributed("Suggested", &sg_font, &sg_color).drawInRect(rect(b.size.width - 14.0 - sg_w, 34.0, sg_w, line_height(&sg_font)));
                }
                // Title + subtitle next to glyph.
                let tx = 44.0;
                let tw = (b.size.width - tx - right_w - 18.0).max(70.0);
                let tf = semibold(15.0);
                draw_truncated(title, &tf, &NSColor::whiteColor(), rect(tx, 11.0, tw, line_height(&tf)));
                let sf = regular(12.0);
                draw_truncated(subtitle, &sf, &t2(), rect(tx, 31.0, tw, line_height(&sf)));
                // Bottom: full-width visual row of all supported language flags (zero truncation).
                let fl_font = regular(12.0);
                let fl_h = line_height(&fl_font);
                let fl_rect = rect(14.0, b.size.height - fl_h - 10.0, (b.size.width - 28.0).max(60.0), fl_h + 2.0);
                draw_truncated(flags, &fl_font, &t1(), fl_rect);
            }
            Look::Mark(icon) => {
                let path = rounded(b, 10.0);
                if on {
                    blue().setFill();
                    path.fill();
                } else {
                    fill().setFill();
                    path.fill();
                    ring(b, 10.0, &white(0.06), 1.0);
                }
                let side = 20.0;
                super::super::helmet::draw_icon(icon, rect(0.0, ((b.size.height - side) / 2.0).round(), b.size.width, side), false, &NSColor::whiteColor());
            }
            Look::Button { title, primary, small } => {
                let radius = if *small { 7.0 } else { 9.0 };
                let path = rounded(b, radius);
                if *primary {
                    blue().setFill();
                    path.fill();
                } else {
                    fill2().setFill();
                    path.fill();
                    ring(b, radius, &white(0.08), 0.5);
                }
                if pressed {
                    white(0.16).setFill();
                    path.fill();
                } else if hovered && enabled {
                    white(if *primary { 0.10 } else { 0.06 }).setFill();
                    path.fill();
                }
                let font = medium(if *small { 13.0 } else { 14.0 });
                let color = if *primary { NSColor::whiteColor() } else { t1() };
                draw_centered(title, &font, &color, b.size.width / 2.0, ((b.size.height - line_height(&font)) / 2.0).round(), b.size.width - 8.0);
            }
        }
        CGContext::end_transparency_layer(Some(&cg));
        CGContext::restore_g_state(Some(&cg));
    }
}

// ---- the page dots ----

pub struct DotsIvars {
    count: Cell<usize>,
    current: Cell<usize>,
    /// Optional continuous fill fraction during step transitions (`H4` smooth footer morph).
    frac_override: Cell<Option<f64>>,
    /// Whether the current step is optional (renders a quiet `· Optional` suffix).
    optional: Cell<bool>,
    /// Kept for API compatibility; progress is anchored cleanly at left so it never jumps.
    reserve: Cell<f64>,
}

define_class!(
    /// Footer progress bar anchored cleanly at the left edge so it never jumps when buttons change (`H1`).
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupDots"]
    #[ivars = DotsIvars]
    pub struct Dots;

    impl Dots {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let (n, current) = (self.ivars().count.get(), self.ivars().current.get());
            if n == 0 {
                return;
            }
            let bar_w = 132.0_f64;
            let bar_h = 5.0_f64;
            let label = if self.ivars().optional.get() {
                format!("Step {} of {n}  \u{b7}  Optional", (current + 1).min(n))
            } else {
                format!("Step {} of {n}", (current + 1).min(n))
            };
            let font = medium(11.5);
            let lw = attributed(&label, &font, &t2()).size().width.ceil() + 2.0;
            let x0 = 24.0_f64;
            let by = ((b.size.height - bar_h) / 2.0).round();
            // Track
            white(0.14).setFill();
            rounded(rect(x0, by, bar_w, bar_h), bar_h / 2.0).fill();
            // Filled progress (smoothly interpolated during step transitions when `frac_override` is set).
            let frac = self.ivars().frac_override.get().unwrap_or_else(|| ((current + 1).min(n) as f64) / (n as f64));
            let fill_w = (bar_w * frac).max(12.0);
            blue().setFill();
            rounded(rect(x0, by, fill_w, bar_h), bar_h / 2.0).fill();
            // Step counter label
            let ly = ((b.size.height - line_height(&font)) / 2.0).round();
            attributed(&label, &font, &t2()).drawInRect(rect(x0 + bar_w + 10.0, ly, lw, line_height(&font)));
        }
    }
);

/// A bespoke curved acoustic waveform view seeded per voice (`M1`, `R2`, `T3`):
/// draws a smooth organic Bézier envelope curve over distinct voice-specific harmonic bars.
pub struct WaveIvars {
    seed: Cell<u32>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupWave"]
    #[ivars = WaveIvars]
    pub struct WaveView;

    impl WaveView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let seed = self.ivars().seed.get();
            let mut amps = [0.0_f64; 22];
            for (i, a) in amps.iter_mut().enumerate() {
                let x = i as f64 / 21.0;
                let env = (x * std::f64::consts::PI).sin().powf(0.75);
                let phase1 = (seed as f64 * 0.37) + x * 9.5;
                let phase2 = (seed as f64 * 0.71) + x * 17.3;
                let modv = 0.52 + 0.30 * phase1.sin() + 0.18 * phase2.cos();
                *a = (env * modv).clamp(0.16, 1.0);
            }
            let n = amps.len() as f64;
            let bar_w = 3.0;
            let gap = ((b.size.width - n * bar_w) / (n - 1.0).max(1.0)).clamp(2.5, 4.5);
            let total = n * bar_w + (n - 1.0) * gap;
            let x0 = ((b.size.width - total) / 2.0).max(0.0);
            let mid = b.size.height / 2.0;
            let max_h = (b.size.height - 4.0).max(8.0);
            // Smooth curved acoustic spline behind the bars (`T3` organic curvature).
            let spline = NSBezierPath::bezierPath();
            for (i, &a) in amps.iter().enumerate() {
                let px = x0 + i as f64 * (bar_w + gap) + bar_w / 2.0;
                let py = mid - (max_h * a * 0.45);
                if i == 0 {
                    spline.moveToPoint(NSPoint::new(px, py));
                } else {
                    let prev_x = x0 + (i - 1) as f64 * (bar_w + gap) + bar_w / 2.0;
                    let prev_y = mid - (max_h * amps[i - 1] * 0.45);
                    let cx = (prev_x + px) / 2.0;
                    spline.curveToPoint_controlPoint1_controlPoint2(
                        NSPoint::new(px, py),
                        NSPoint::new(cx, prev_y),
                        NSPoint::new(cx, py),
                    );
                }
            }
            spline.setLineWidth(1.5);
            hex(ORANGE, 0.55).setStroke();
            spline.stroke();
            for (i, &a) in amps.iter().enumerate() {
                let h = (max_h * a).max(4.0);
                let x = x0 + i as f64 * (bar_w + gap);
                let c = if i < 12 { blue() } else { hex(TEAL, 0.85) };
                c.setFill();
                rounded(rect(x, mid - h / 2.0, bar_w, h), bar_w / 2.0).fill();
            }
        }
    }
);

impl WaveView {
    pub(crate) fn new(frame: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WaveIvars { seed: Cell::new(1) });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    pub(crate) fn set_voice_seed(&self, name: &str) {
        let hash = name.bytes().fold(17u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        self.ivars().seed.set(hash);
        self.setNeedsDisplay(true);
    }
}

define_class!(
    /// Clean, banding-free Apple-dark obsidian backdrop with subtle footer hairline divider.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupAmbientBackdrop"]
    pub struct AmbientBackdrop;

    impl AmbientBackdrop {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            hex(BACKGROUND, 1.0).setFill();
            NSBezierPath::fillRect(b);
            // Subtle macOS sheet footer hairline divider (clean separation without banding).
            let footer_y = (b.size.height - super::FOOTER).max(0.0);
            white(0.08).setFill();
            objc2_app_kit::NSRectFillUsingOperation(rect(0.0, footer_y, b.size.width, 0.75), NSCompositingOperation::SourceOver);
        }
    }
);

impl AmbientBackdrop {
    pub(crate) fn new(frame: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewHeightSizable);
        view
    }
}

impl Dots {
    pub(crate) fn new(frame: NSRect, count: usize, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DotsIvars { count: Cell::new(count), current: Cell::new(0), frac_override: Cell::new(None), optional: Cell::new(false), reserve: Cell::new(0.0) });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
    pub(crate) fn set_current(&self, i: usize) {
        self.ivars().current.set(i);
        self.ivars().frac_override.set(None);
        self.setNeedsDisplay(true);
    }
    #[cfg(feature = "lab")]
    pub(crate) fn set_transition_progress(&self, display_step: usize, frac: f64) {
        self.ivars().current.set(display_step);
        self.ivars().frac_override.set(Some(frac.clamp(0.0, 1.0)));
        self.setNeedsDisplay(true);
    }
    pub(crate) fn set_optional(&self, opt: bool) {
        if self.ivars().optional.replace(opt) != opt {
            self.setNeedsDisplay(true);
        }
    }
    pub(crate) fn set_reserve(&self, w: f64) {
        self.ivars().reserve.set(w);
        self.setNeedsDisplay(true);
    }
}

// ---- the app tile ----

pub struct TileIvars {
    icon: RefCell<Icon>,
    /// The tile's side and corner radius; the view is larger by `margin` a side for the shadow.
    side: Cell<f64>,
    radius: Cell<f64>,
    margin: Cell<f64>,
    /// `.halo` (Customise): a radial graphite; otherwise `.apptile`'s vertical one.
    radial: Cell<bool>,
    /// Optional semantic accent RGB (e.g. `BLUE` on Welcome, `GREEN` on all-green Ready) for rich Apple depth (`T4`).
    accent: Cell<Option<u32>>,
    /// The mark's share of the side.
    mark: Cell<f64>,
}

define_class!(
    /// The app tile (`.apptile`, `.halo`): the configured mark in white on graphite, with its shadow and edge.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupAppTile"]
    #[ivars = TileIvars]
    pub struct AppTile;

    impl AppTile {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }
    }
);

impl AppTile {
    /// A tile `side` points square at `(x, y)` (its own corner, not the view's).
    pub(crate) fn new(x: f64, y: f64, side: f64, radius: f64, radial: bool, mtm: MainThreadMarker) -> Retained<Self> {
        let margin = (side * 0.3).round();
        let this = Self::alloc(mtm).set_ivars(TileIvars {
            icon: RefCell::new(crate::identity::current().icon),
            side: Cell::new(side),
            radius: Cell::new(radius),
            margin: Cell::new(margin),
            radial: Cell::new(radial),
            accent: Cell::new(None),
            mark: Cell::new(0.56),
        });
        unsafe { msg_send![super(this), initWithFrame: rect(x - margin, y - margin, side + 2.0 * margin, side + 2.0 * margin)] }
    }
    pub(crate) fn set_accent(&self, rgb: Option<u32>) {
        if self.ivars().accent.replace(rgb) != rgb {
            self.setNeedsDisplay(true);
        }
    }
    pub(crate) fn set_icon(&self, icon: &Icon) {
        *self.ivars().icon.borrow_mut() = icon.clone();
        self.setNeedsDisplay(true);
    }
    pub(crate) fn icon(&self) -> Icon {
        self.ivars().icon.borrow().clone()
    }
    pub(crate) fn set_mark_share(&self, share: f64) {
        self.ivars().mark.set(share);
    }
    pub(crate) fn margin(&self) -> f64 {
        self.ivars().margin.get()
    }

    fn draw(&self) {
        let (side, radius, m) = (self.ivars().side.get(), self.ivars().radius.get(), self.ivars().margin.get());
        let tile = rect(m, m, side, side);
        let path = rounded(tile, radius);
        // `0 18px 40px rgba(0,0,0,.45)`, scaled to the tile.
        NSGraphicsContext::saveGraphicsState_class();
        let shadow = objc2_app_kit::NSShadow::new();
        shadow.setShadowColor(Some(&NSColor::colorWithWhite_alpha(0.0, 0.45)));
        shadow.setShadowBlurRadius(side * 0.2);
        shadow.setShadowOffset(NSSize::new(0.0, -side * 0.09));
        shadow.set();
        hex(0x161618, 1.0).setFill();
        path.fill();
        NSGraphicsContext::restoreGraphicsState_class();
        if let Some(rgb) = self.ivars().accent.get() {
            let (top, bot) = if rgb == GREEN { (hex(0x163529, 1.0), hex(0x0D1B16, 1.0)) } else { (hex(0x192B4D, 1.0), hex(0x0E1626, 1.0)) };
            if let Some(g) = NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &top, &bot) {
                g.drawInBezierPath_angle(&path, 90.0);
            }
            ring(tile, radius, &hex(rgb, 0.55), 1.0);
        } else if self.ivars().radial.get() {
            if let Some(g) = NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &hex(0x2C2C30, 1.0), &hex(0x161618, 1.0)) {
                g.drawInBezierPath_relativeCenterPosition(&path, NSPoint::new(0.0, 0.3));
            }
            ring(tile, radius, &white(0.08), 1.0);
        } else {
            if let Some(g) = NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &hex(0x2E2E31, 1.0), &hex(0x121214, 1.0)) {
                g.drawInBezierPath_angle(&path, 90.0);
            }
            // `0 1px 0 rgba(255,255,255,.12) inset` and the .5 px edge at 22%.
            NSGraphicsContext::saveGraphicsState_class();
            path.addClip();
            let light = rounded(tile, radius);
            light.appendBezierPath(&rounded(rect(m, m + (side / 156.0).max(0.5), side, side), radius));
            light.setWindingRule(objc2_app_kit::NSWindingRule::EvenOdd);
            white(0.12).setFill();
            light.fill();
            NSGraphicsContext::restoreGraphicsState_class();
            ring(tile, radius, &white(0.22), 0.5);
        }
        let s = side * self.ivars().mark.get();
        super::super::helmet::draw_icon(&self.ivars().icon.borrow(), rect(m, m + (side - s) / 2.0, side, s), false, &NSColor::whiteColor());
    }
}

// ---- the band: a centred child at most `cap` wide ----

pub struct BandIvars {
    cap: Cell<f64>,
    side: Cell<f64>,
}

define_class!(
    /// A full-width row that keeps its one child centred, `cap` wide at most and `side` in from both edges (the
    /// prototype's `max-width` cards in a page padded 48 pt a side). The child's own subviews follow by autoresizing.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupBand"]
    #[ivars = BandIvars]
    pub struct Band;

    impl Band {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize_subviews(&self, _old: NSSize) {
            self.place();
        }
    }
);

impl Band {
    /// A band at `y` across `width`, holding `child` (its height is the band's).
    pub(crate) fn wrap(parent: &NSView, child: &NSView, y: f64, cap: f64, side: f64, mtm: MainThreadMarker) -> Retained<Self> {
        let width = parent.frame().size.width;
        let h = child.frame().size.height;
        let this = Self::alloc(mtm).set_ivars(BandIvars { cap: Cell::new(cap), side: Cell::new(side) });
        let band: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, y, width, h)] };
        band.setAutoresizingMask(Mask::ViewWidthSizable);
        band.addSubview(child);
        band.place();
        parent.addSubview(&band);
        band
    }

    /// The child's width at the band's width now.
    pub(crate) fn child_width(&self) -> f64 {
        let w = self.bounds().size.width;
        self.ivars().cap.get().min(w - 2.0 * self.ivars().side.get()).max(0.0)
    }

    pub(crate) fn place(&self) {
        let w = self.bounds().size.width;
        let cw = self.child_width();
        for v in self.subviews().iter() {
            let f = v.frame();
            v.setFrame(rect(((w - cw) / 2.0).round(), f.origin.y, cw, f.size.height));
        }
    }

    /// Resizes the band and its child to `h` tall.
    pub(crate) fn set_height(&self, h: f64) {
        let f = self.frame();
        self.setFrame(rect(f.origin.x, f.origin.y, f.size.width, h));
        for v in self.subviews().iter() {
            let c = v.frame();
            v.setFrame(rect(c.origin.x, c.origin.y, c.size.width, h));
        }
    }
}

// ---- the island preview (Customise) ----

pub struct PreviewIvars {
    icon: RefCell<Icon>,
    greeting: RefCell<String>,
}

define_class!(
    /// `.pv`: a strip of desktop with the menu bar and the notch island greeting the user, as it will on first run.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallSetupPreview"]
    #[ivars = PreviewIvars]
    pub struct Preview;

    impl Preview {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }
    }
);

impl Preview {
    pub(crate) fn new(frame: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PreviewIvars { icon: RefCell::new(Icon::Helmet), greeting: RefCell::new(String::new()) });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    pub(crate) fn set(&self, icon: &Icon, greeting: &str) {
        *self.ivars().icon.borrow_mut() = icon.clone();
        *self.ivars().greeting.borrow_mut() = greeting.into();
        self.setNeedsDisplay(true);
    }

    pub(crate) fn greeting(&self) -> String {
        self.ivars().greeting.borrow().clone()
    }

    fn draw(&self) {
        let b = self.bounds();
        let card = rounded(b, 12.0);
        NSGraphicsContext::saveGraphicsState_class();
        card.addClip();
        // A dusk desktop: warm at the horizon, deep blue above (the prototype's wallpaper, as colour only).
        let colors = [hex(0x2B3A5C, 1.0), hex(0x6B5A7A, 1.0), hex(0xC98A6B, 1.0)];
        if let Some(g) = NSGradient::initWithColors(NSGradient::alloc(), &objc2_foundation::NSArray::from_retained_slice(&colors)) {
            g.drawInRect_angle(b, 90.0);
        }
        // The menu bar.
        hex(0x121216, 0.55).setFill();
        objc2_app_kit::NSRectFillUsingOperation(rect(0.0, 0.0, b.size.width, 16.0), NSCompositingOperation::SourceOver);
        let greeting = self.ivars().greeting.borrow().clone();
        let font = medium(12.5);
        let text_w = attributed(&greeting, &font, &t1()).size().width.ceil();
        let (mark, wave, gap, pad) = (14.0, 22.0, 12.0, 16.0);
        let w = (pad + mark + gap + text_w + gap + wave + pad).min(b.size.width - 24.0);
        let island = rect(((b.size.width - w) / 2.0).round(), 0.0, w, 46.0);
        let shape = NSBezierPath::bezierPath();
        let (x0, x1, h, r) = (island.origin.x, island.origin.x + w, 46.0, 18.0);
        shape.moveToPoint(NSPoint::new(x0, 0.0));
        shape.lineToPoint(NSPoint::new(x1, 0.0));
        shape.lineToPoint(NSPoint::new(x1, h - r));
        shape.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(NSPoint::new(x1 - r, h - r), r, 0.0, 90.0, false);
        shape.lineToPoint(NSPoint::new(x0 + r, h));
        shape.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(NSPoint::new(x0 + r, h - r), r, 90.0, 180.0, false);
        shape.closePath();
        NSColor::blackColor().setFill();
        shape.fill();
        let mut x = x0 + pad;
        super::super::helmet::draw_icon(&self.ivars().icon.borrow(), rect(x, (h - mark) / 2.0, mark, mark), false, &NSColor::whiteColor());
        x += mark + gap;
        let lh = line_height(&font);
        attributed(&greeting, &font, &NSColor::whiteColor()).drawInRect(rect(x, ((h - lh) / 2.0).round(), text_w + 1.0, lh));
        x += text_w + gap;
        // The voice's level as five still bars (it talks on the island; here it holds still).
        NSColor::whiteColor().setFill();
        for (i, bar) in [5.0, 11.0, 16.0, 9.0, 6.0].iter().enumerate() {
            let bx = x + i as f64 * 5.0;
            rounded(rect(bx, (h - bar) / 2.0, 3.0, *bar), 1.5).fill();
        }
        NSGraphicsContext::restoreGraphicsState_class();
        ring(b, 12.0, &white(0.10), 1.0);
    }
}

/// A one-line editable field in its well (`.field.big`, `.namebig`): no bezel, the text centred, a blue focus ring
/// drawn by the well while `focused`.
pub(crate) fn big_field(parent: &NSView, frame: NSRect, size: f64, w: f64, placeholder: &str, mtm: MainThreadMarker) -> (Retained<Plate>, Retained<NSTextField>) {
    let well = Plate::new(frame, 10.0, mtm);
    well.set_fill(Some(NSColor::colorWithWhite_alpha(0.0, 0.25)));
    well.set_ring(Some((white(0.12), 1.0)));
    let font = weight(size, w);
    let field = NSTextField::new(mtm);
    field.setBezeled(false);
    field.setBordered(false);
    field.setDrawsBackground(false);
    field.setEditable(true);
    field.setSelectable(true);
    field.setFocusRingType(NSFocusRingType::None);
    field.setAlignment(NSTextAlignment::Center);
    field.setFont(Some(&font));
    field.setTextColor(Some(&NSColor::whiteColor()));
    field.setPlaceholderString(Some(&ns(placeholder)));
    if let Some(cell) = field.cell() {
        cell.setUsesSingleLineMode(true);
        cell.setScrollable(true);
    }
    let h = line_height(&font) + 2.0;
    field.setFrame(rect(10.0, ((frame.size.height - h) / 2.0).round() + 1.0, frame.size.width - 20.0, h));
    field.setAutoresizingMask(Mask::ViewWidthSizable);
    well.addSubview(&field);
    parent.addSubview(&well);
    (well, field)
}

/// The well's focused look (`.field:focus`): a 1 pt blue ring with a 3 pt glow at 45%.
pub(crate) fn focus_well(well: &Plate, on: bool) {
    well.set_ring(Some(if on { (blue(), 1.5) } else { (white(0.12), 1.0) }));
}
