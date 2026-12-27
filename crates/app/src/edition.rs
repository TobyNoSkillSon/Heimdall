//! The build's edition (docs/editions.md). `public` is the clean build for other people: Phonon S is the only built-in
//! voice, and Drama 3, Jarvis and the owner's tuned Smart Turn stay out of the bundle. `personal` is the
//! owner's install and the night pass, unchanged. `t3` (the `t3native` feature) is Heimdall T3: the personal edition's
//! voice and data rules, no built-in agent loop, engine or provider settings, the agent always the T3 relay thread.
//! Chosen at build time by the `public` / `t3native` features (`scripts/bundle.sh --edition`). From 0.2 the public
//! edition also takes `relay-only`, Heimdall T3's agent part: its agent is the T3 relay thread too.

// ---- public-t3 (t3pub/edition, 28 Nov) ---- The parts of t3native (docs/editions.md): (a) `relay-only`, (b)
// `t3-identity`, (c) `t3-coexist`. The public edition takes (a) only and keeps Heimdall Alpha's own identity; (b) and
// (c) come only as Heimdall T3's whole.
#[cfg(all(feature = "public", any(feature = "t3native", feature = "t3-identity", feature = "t3-coexist")))]
compile_error!("the public edition takes only `relay-only` from Heimdall T3: never `t3native`, `t3-identity` or `t3-coexist`");
#[cfg(all(any(feature = "t3-identity", feature = "t3-coexist"), not(feature = "t3native")))]
compile_error!("`t3-identity` and `t3-coexist` are parts of Heimdall T3: build them through `t3native`");

pub const PUBLIC: bool = cfg!(feature = "public");
/// (a) The relay-only agent: the T3 relay thread is the agent, always; no Pi, local engine or API providers; the
/// journal is the conversation record. Heimdall T3 and the public edition from 0.2 (`public` + `relay-only`).
pub const RELAY_ONLY: bool = cfg!(feature = "relay-only");
/// (b) Heimdall T3's side-by-side identity: its own name, app ID, folder, Keychain names and MCP name.
pub const T3_IDENTITY: bool = cfg!(feature = "t3-identity");
/// (c) Heimdall T3 beside another Heimdall on the Mac (one listener, the daily owner, the switchover).
pub const COEXIST: bool = cfg!(feature = "t3-coexist");
/// Heimdall T3 as a whole (personal + a + b + c, and its own personal features such as hand motions).
pub const T3_EDITION: bool = cfg!(feature = "t3native");
// ---- end public-t3 ----
// ---- t3native ----
/// The app's name as macOS shows it (Info.plist `CFBundleName`, `scripts/bundle.sh`). Heimdall T3 (`t3-identity`) is
/// plain "Heimdall" since 4 Dec (Toby, 09:58: "It should be just Heimdall… the application name"): its bundle is
/// `Heimdall.app`, its app ID stays `dev.heimdall.t3app` (docs/editions.md).
pub const APP_NAME: &str = if PUBLIC { "Heimdall Alpha" } else { "Heimdall" };
/// Whether this build can drive Toby's phone (HeimdallRemote's bridge, its microphone and presence): the personal
/// edition and Heimdall T3. Heimdall T3 takes the phone only while no other Heimdall runs (parity gap 1, 21 Nov:
/// `t3native_daily::when_daily`), so the phone's one bridge has one owner.
pub const PHONE: bool = !PUBLIC;
// ---- end t3native ----
pub const NAME: &str = if T3_IDENTITY { "t3" } else if PUBLIC { "public" } else { "personal" };
/// The app's ID, as `scripts/bundle.sh` writes it into Info.plist.
pub const BUNDLE_ID: &str = if T3_IDENTITY { heimdall_home::T3_ID } else if PUBLIC { heimdall_home::PUBLIC_ID } else { heimdall_home::PERSONAL_ID };
/// One version for both editions: the workspace's.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");


#[cfg(test)]
#[path = "edition_tests.rs"]
mod tests;
