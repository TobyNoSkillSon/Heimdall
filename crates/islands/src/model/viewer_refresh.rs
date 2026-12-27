//! What a viewer does when its file changes (Toby, 1 Dec 12:45, bug note 2026-12-01T12-45-20: "I want the islands to be
//! by default automatically reloaded. I don't want to click a button to reload an island."; this replaces night 1116's
//! "updated" mark). The decisions only; the viewer island acts on them (`mac/island.rs`).
//!
//! - The file changes (a worker rewrites the report, Heimdall shows the same path again): an open viewer reads it at
//!   once, keeping the scroll position where the new page still reaches it; one that is not open (minimised, not placed
//!   yet) drops the old content and reads the file when it next opens. Nothing to click.
//! - A page in the viewer may still not reload itself once it has loaded (`location.reload()`, a meta refresh, a
//!   navigation to its own address): its file changing reloads it, and a link he clicks moves it.

/// What the viewer does when its file changed, or the same path was shown again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnChange {
    /// Read the file again: open, now (scroll kept); not open, when it next opens.
    Reload,
    /// The file is as shown: nothing.
    Nothing,
}

/// `stale`: the file differs from what the viewer loaded. Open or not, a change is read (no mark to click).
pub fn on_change(stale: bool) -> OnChange {
    if stale { OnChange::Reload } else { OnChange::Nothing }
}

/// WebKit's `WKNavigationType` values the viewer sees.
pub const NAV_LINK: isize = 0;
pub const NAV_RELOAD: isize = 3;
pub const NAV_OTHER: isize = -1;

/// A navigation a page in the viewer starts after it has `loaded` (its first load finished) is allowed unless it would
/// reload the page by itself: a reload, or a navigation not from a click to the page's own address with no fragment
/// (a meta refresh, `location.href = location.href`). Links he clicks, fragments (`#section`) and the first load go.
/// `url` and `page` are absolute URLs. (`web_navigation_allowed` still decides which addresses may load at all.)
pub fn self_navigation_allowed(kind: isize, url: &str, page: &str, loaded: bool) -> bool {
    if !loaded || kind == NAV_LINK {
        return true;
    }
    if kind == NAV_RELOAD {
        return false;
    }
    let base = |u: &str| u.split('#').next().unwrap_or("").to_owned();
    !(kind == NAV_OTHER && !url.contains('#') && !page.is_empty() && base(url) == base(page))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug note 2026-12-01T12-45-20: a changed file is read without a click; the same bytes change nothing.
    #[test]
    fn a_changed_file_reloads_the_viewer_without_a_click() {
        assert_eq!(on_change(true), OnChange::Reload);
        assert_eq!(on_change(false), OnChange::Nothing, "a sibling's write or the same bytes: nothing");
    }

    #[test]
    fn a_loaded_page_cannot_reload_itself_but_his_links_and_fragments_go() {
        let page = "file:///Users/u/Reports/hub.html";
        assert!(self_navigation_allowed(NAV_OTHER, page, "", false), "the first load");
        assert!(!self_navigation_allowed(NAV_RELOAD, page, page, true), "location.reload()");
        assert!(!self_navigation_allowed(NAV_OTHER, page, page, true), "a meta refresh to itself");
        assert!(!self_navigation_allowed(NAV_OTHER, page, &format!("{page}#top"), true), "back to itself from a fragment");
        assert!(self_navigation_allowed(NAV_OTHER, &format!("{page}#results"), page, true), "a fragment: same page, no reload");
        assert!(self_navigation_allowed(NAV_LINK, page, page, true), "his click on a link to it");
        assert!(self_navigation_allowed(NAV_LINK, "file:///Users/u/Reports/other.html", page, true));
        assert!(self_navigation_allowed(NAV_OTHER, "file:///Users/u/Reports/other.html", page, true), "the page's own move elsewhere: the address rules decide");
        assert!(self_navigation_allowed(NAV_OTHER, "about:blank", page, true));
    }
}
