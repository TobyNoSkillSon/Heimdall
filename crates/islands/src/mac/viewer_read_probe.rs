//! Offscreen check of what a local page may read (bug note 2026-11-19T13-05-15: a listening page's players stayed
//! empty, its clips sitting in sibling folders of the Vault). The page opens in the viewer's real web view, in an island
//! panel that is never ordered in; the page sets `window.probe` to a JSON string of its own results, which is printed:
//!   FLOATING_ISLANDS_READ_ROOT=<root> FLOATING_ISLANDS_DIR=<lab dir> FloatingIslands --viewer-read-probe <page.html>
//! Exit 0 once the page answered (whatever it found), 1 if it never did within 15 s.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadMarker};
use objc2_app_kit::NSView;

use super::look::{cgr, ns};
use super::panel::IslandPanel;
use super::sys;
use super::viewer::{viewer_read_scope, FileViewer, FlippedView};
use crate::model::geometry::{Rect, Size};

pub fn run(page: &str) -> ! {
    let mtm = MainThreadMarker::new().expect("main thread");
    let panel = IslandPanel::make(mtm);
    panel.setFrame_display(cgr(Rect::new(0.0, 0.0, 900.0, 700.0)), false);
    let host = FlippedView::new(cgr(Rect::new(0.0, 0.0, 900.0, 700.0)));
    panel.setContentView(Some(&host));
    let page = page.to_owned();
    println!("scope {}", viewer_read_scope(std::path::Path::new(&page)).display());
    sys::soon(move || {
        let v = FileViewer::new(&page, vec![]);
        let size = v.island_size(Size::new(1728.0, 1117.0));
        let body = FileViewer::body_rect(size);
        let root = v.make_view(body.size());
        root.setFrame(cgr(Rect::new(8.0, 8.0, body.w, body.h)));
        host.addSubview(&root);
        root.layoutSubtreeIfNeeded();
        v.layout(body.size());
        let tries = Rc::new(Cell::new(0u32));
        let keep = Rc::new(RefCell::new(Some((panel, host, v.clone()))));
        poll(v, tries, keep);
    });
    objc2_app_kit::NSApplication::sharedApplication(mtm).run();
    std::process::exit(1)
}

type Keep = Rc<RefCell<Option<(Retained<IslandPanel>, Retained<FlippedView>, Rc<FileViewer>)>>>;

fn poll(v: Rc<FileViewer>, tries: Rc<Cell<u32>>, keep: Keep) {
    sys::after(0.5, move || {
        tries.set(tries.get() + 1);
        if tries.get() > 30 {
            println!("FAIL the page never answered");
            std::process::exit(1);
        }
        let Some(web) = v.web_view() else { return poll(v, tries, keep) };
        let (v2, t2, k2) = (v.clone(), tries.clone(), keep.clone());
        eval_string(&web, "window.probe || ''", move |s| {
            if s.is_empty() {
                return poll(v2.clone(), t2.clone(), k2.clone());
            }
            println!("probe {s}");
            std::process::exit(0);
        });
    });
}

fn eval_string(w: &NSView, js: &str, done: impl Fn(String) + 'static) {
    let block = block2::RcBlock::new(move |v: *mut AnyObject, _e: *mut AnyObject| {
        let s = if v.is_null() {
            String::new()
        } else {
            unsafe {
                let is_str: bool = msg_send![&*v, isKindOfClass: objc2::class!(NSString)];
                if is_str { (*(v as *const objc2_foundation::NSString)).to_string() } else { String::new() }
            }
        };
        done(s);
    });
    unsafe {
        let _: () = msg_send![w, evaluateJavaScript: &*ns(js), completionHandler: &*block];
    }
}
