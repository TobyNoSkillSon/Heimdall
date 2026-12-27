//! Shared list-store helpers (`ops`, `proof`, `settled`) kept for the live Schedule / Today islands
//! (`wake_items`, `assistant_work`, `guarantee`, `kept_promises`, `kept_report`, `plan`).
//! The periodic Goals shadow engine and its `goals/cursor.json` writer were retired.

pub mod ops;
pub mod proof;
pub mod settled;
