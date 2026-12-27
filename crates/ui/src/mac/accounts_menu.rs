//! ---- night1130 accounts-routing ---- Two menu controls from the 30 Nov fix round.
//!
//! - Agent ▸ Allowed Accounts: a checkbox per T3 account (provider instance). Toby, 30 Nov 10:05: "only this, that and
//!   that sub is available to you, and that will be enforced unless I tell you to change it". All checked is the empty
//!   list (every account, also one T3 adds later); unchecking one keeps the others. `UiAction::SetAllowedAccounts`.
//! - Background Tasks ▸ All Background Tasks: one switch for every recurring background job (bug note
//!   2026-11-30T07-13-55). Each job keeps its own switch; while this is off they show dimmed. `UiAction::SetBackgroundAll`.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{NSMenu, NSMenuItem};
use objc2_foundation::MainThreadMarker;

use super::controls;
use super::menu::{control_row, submenu_item, MIN_SUBMENU};
use super::util::*;
use super::State;
use crate::model::RelayAccount;

pub(crate) const ALLOWED_TITLE: &str = "Allowed Accounts";
pub(crate) const ALLOWED_ICON: &str = "checkmark.shield";
pub(crate) const ALL_BACKGROUND_TITLE: &str = "All Background Tasks";
pub(crate) const ALL_BACKGROUND_ICON: &str = "power";
/// `check_row_clicked` index of All Background Tasks (past Camera's 41-44).
pub const ALL_BACKGROUND_ROW: usize = 50;

/// Whether `id` is checked: on the list, or the list is empty (every account).
pub(crate) fn checked(list: &[String], id: &str) -> bool { list.is_empty() || list.iter().any(|a| a == id) }

/// The list after a click on `id`, with `all` the accounts the menu lists: from every account, all but `id`; checking
/// the last unchecked one is every account again (the empty list, so an account T3 adds later is allowed too); never
/// none (the last checked one stays: Heimdall needs one account).
pub(crate) fn toggled(list: &[String], all: &[String], id: &str) -> Vec<String> {
    let mut now: Vec<String> = if list.is_empty() { all.to_vec() } else { list.to_vec() };
    if now.iter().any(|a| a == id) {
        if now.len() == 1 { return list.to_vec(); }
        now.retain(|a| a != id);
    } else {
        now.push(id.to_owned());
    }
    if all.iter().all(|a| now.contains(a)) && now.iter().all(|a| all.contains(a)) { return vec![]; }
    // T3's order.
    now.sort_by_key(|a| all.iter().position(|x| x == a).unwrap_or(usize::MAX));
    now
}

fn width(accounts: &[RelayAccount]) -> f64 {
    let font = menu_font();
    accounts.iter().map(|a| text_width(&a.name, &font) + 12.0 + 20.0 + 24.0).fold(MIN_SUBMENU.max(220.0), f64::max).ceil()
}

/// Agent ▸ Allowed Accounts, into `menu` (hidden until T3 lists its accounts).
pub(crate) fn add(state: &mut State, menu: &NSMenu, target: Option<&AnyObject>, mtm: MainThreadMarker) {
    let sub = NSMenu::new(mtm);
    sub.setAutoenablesItems(false);
    let item = submenu_item(ALLOWED_TITLE, Some(ALLOWED_ICON), &sub, mtm);
    menu.addItem(&item);
    state.allowed_menu = Some((item, sub));
    fill(state, target, mtm);
}

/// The rows laid again (T3's accounts changed).
pub(crate) fn relay(state: &mut State) {
    let (target, mtm) = (state.target(), state.mtm);
    fill(state, Some(&*target), mtm);
}

fn fill(state: &mut State, target: Option<&AnyObject>, mtm: MainThreadMarker) {
    let Some((item, sub)) = state.allowed_menu.clone() else { return };
    sub.removeAllItems();
    let w = width(&state.relay_accounts);
    let mut rows = vec![];
    for (n, a) in state.relay_accounts.iter().enumerate() {
        let (row, button) = control_row(&a.name, sel!(toggleAllowedAccount:), checked(&state.settings_value.allowed_accounts, &a.id), true, w, n as isize, target, mtm);
        sub.addItem(&row);
        rows.push((button, a.id.clone()));
    }
    item.setHidden(rows.is_empty());
    state.allowed_account_rows = rows;
}

/// The checkboxes and the All Background Tasks switch follow the settings in place.
pub(crate) fn sync(state: &State) {
    for (button, id) in &state.allowed_account_rows {
        button.setState(if checked(&state.settings_value.allowed_accounts, id) { 1 } else { 0 });
    }
    let all_off = state.settings_value.background_all_off;
    if let Some(row) = &state.all_background_row { row.set_on(!all_off); }
    // Heimdall T3 only: elsewhere emergency mode's pause dims these rows (`background_paused`), and it owns them.
    if crate::RELAY_ONLY { for (_, row) in &state.background_task_rows { row.set_dimmed(all_off); } }
}

/// Background Tasks ▸ All Background Tasks, in place like Wake Sound; Return on it runs `toggleBackgroundAll:`.
pub(crate) fn all_background_item(on: bool, target: Option<&AnyObject>, mtm: MainThreadMarker) -> (Retained<NSMenuItem>, Retained<controls::CheckRow>) {
    let item = menu_item(ALL_BACKGROUND_TITLE, Some(ALL_BACKGROUND_ICON), Some(sel!(toggleBackgroundAll:)), "", target, mtm);
    item.setTag(ALL_BACKGROUND_ROW as isize);
    let row = controls::CheckRow::new(ALL_BACKGROUND_ROW, ALL_BACKGROUND_TITLE, Some(ALL_BACKGROUND_ICON), on, mtm);
    item.setView(Some(&row));
    (item, row)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ids(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

    /// Unchecking from "every account" keeps the others; checking the last one back is every account again; the last
    /// checked one cannot be unchecked.
    #[test]
    fn a_click_changes_one_account_and_all_checked_is_every_account() {
        let all = ids(&["claudeAgent", "claudeAgent_claude_code_2", "codex"]);
        assert!(checked(&[], "codex"), "no list: every account");
        let one_off = toggled(&[], &all, "claudeAgent_claude_code_2");
        assert_eq!(one_off, ids(&["claudeAgent", "codex"]));
        assert!(!checked(&one_off, "claudeAgent_claude_code_2"));
        assert_eq!(toggled(&one_off, &all, "claudeAgent_claude_code_2"), Vec::<String>::new(), "all checked again: every account");
        let only = ids(&["claudeAgent"]);
        assert_eq!(toggled(&only, &all, "claudeAgent"), only, "never none");
        assert_eq!(toggled(&only, &all, "codex"), ids(&["claudeAgent", "codex"]));
        assert_ne!(ALL_BACKGROUND_ROW, super::super::menu::COMPUTER_CONTROL_ROW);
    }
}
