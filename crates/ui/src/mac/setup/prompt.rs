//! Dynamic Copy Agent Setup Prompt builder (Toby, 24 Dec 2026 01:51–01:55):
//! - Welcome Hero path: one click copies a smart, strict 2-phase AI Agent Setup Prompt
//!   (Phase 1: read-only inspect -> Phase 2: present "Already have vs Will install" checklist, ask ONLY the few
//!   required user choices, and STOP & WAIT for the user's reply -> Phase 3: apply ONLY after the user answers).
//! - Local Model path: copies a focused 2-phase local-model prompt that inspects chip/RAM/disk/runners first,
//!   recommends the best option (Splash / Ollama / LM Studio) for this Mac's memory, asks & waits before
//!   downloading any weights, and configures Heimdall only after confirmation.

use std::path::Path;

use super::kit::{BLUE, GREEN};

/// Violet/indigo accent for the local AI model section.
pub(crate) const VIOLET: u32 = 0x5E5CE6;
/// Teal accent for the Pokka voice & listening section.
pub(crate) const TEAL: u32 = 0x30B0C7;

/// Public setup documentation URL referenced in copied agent prompts and Welcome.
pub(crate) const SETUP_DOCS_URL: &str = "https://tobynoskillson.com/heimdall/setup";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptSection {
    CoreAndT3,
    LocalGlimmerSplash,
    VoicePokka,
    VerifyAndConfirm,
}

impl PromptSection {
    pub(crate) const ALL: [PromptSection; 4] = [
        PromptSection::CoreAndT3,
        PromptSection::LocalGlimmerSplash,
        PromptSection::VoicePokka,
        PromptSection::VerifyAndConfirm,
    ];

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub(crate) fn from_index(i: usize) -> Option<Self> {
        Self::ALL.get(i).copied()
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::CoreAndT3 => "Heimdall & T3 Code",
            Self::LocalGlimmerSplash => "Local Model Option (Optional)",
            Self::VoicePokka => "Voice & On-Device Listening",
            Self::VerifyAndConfirm => "Validate & Confirm Done",
        }
    }

    pub(crate) fn summary(self) -> &'static str {
        match self {
            Self::CoreAndT3 => "Detect installed harnesses, ask preferences, then connect T3 Code.",
            Self::LocalGlimmerSplash => "Optional local model (Splash, Ollama, or LM Studio) if the user prefers local.",
            Self::VoicePokka => "Configure Listening & Wake plus chosen voice, custom TTS, or silent mode.",
            Self::VerifyAndConfirm => "Verify end-to-end and leave only macOS permission clicks for the user.",
        }
    }

    pub(crate) fn symbol_and_tint(self) -> (&'static str, u32) {
        match self {
            Self::CoreAndT3 => ("point.3.connected.trianglepath.dotted", BLUE),
            Self::LocalGlimmerSplash => ("cpu.fill", VIOLET),
            Self::VoicePokka => ("waveform.circle.fill", TEAL),
            Self::VerifyAndConfirm => ("checkmark.seal.fill", GREEN),
        }
    }
}

/// Interactive state of the Dynamic Copy Agent Setup Prompt builder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PromptBuilder {
    pub checked: [bool; 4],
    pub pokka_full: bool,
    pub copied: bool,
    pub local_copied: bool,
}

impl Default for PromptBuilder {
    fn default() -> Self {
        Self {
            checked: [true, true, true, true],
            pokka_full: false,
            copied: false,
            local_copied: false,
        }
    }
}

impl PromptBuilder {
    pub(crate) fn is_checked(&self, section: PromptSection) -> bool {
        self.checked[section.index()]
    }

    pub(crate) fn toggle(&mut self, section: PromptSection) {
        let i = section.index();
        self.checked[i] = !self.checked[i];
        if !self.checked.iter().any(|&b| b) {
            self.checked[0] = true;
        }
        self.copied = false;
    }

    pub(crate) fn selected_count(&self) -> usize {
        self.checked.iter().filter(|&&b| b).count()
    }

    /// Assembles the strict 2-phase AI Agent Setup Prompt for Welcome:
    /// Phase 1 (read-only inspection) -> Phase 2 (checklist + questions + STOP & WAIT) -> Phase 3 (apply only after reply).
    pub(crate) fn assemble(&self, exe: &Path) -> String {
        let mut out = String::new();
        out.push_str("# Heimdall macOS AI Agent Setup Prompt\n\n");
        out.push_str("You are helping the user set up **Heimdall** (a local-first macOS voice & agent assistant) on this Mac.\n");
        out.push_str("Works from any coding agent the user already uses: Claude Code, Codex, Antigravity, Grok, OpenCode, or Muse Code.\n\n");
        out.push_str(&format!("Heimdall CLI binary: \"{}\"\n", exe.display()));
        out.push_str(&format!("Setup documentation: {SETUP_DOCS_URL}\n"));
        out.push_str(&format!("First read-only check: \"{}\" setup --help\n\n", exe.display()));

        out.push_str("## STRICT RULE: Inspect First, Ask the User, and DO NOT Install or Change Anything Until They Reply\n");
        out.push_str("- **Never** install apps, download models, write config files, or modify settings before the user answers Phase 2.\n");
        out.push_str("- Never collect or proxy provider OAuth tokens; reuse existing logins or launch official CLI sign-in flows.\n\n");

        out.push_str("## Phase 1 — Read-Only Inspection (Change NOTHING Yet)\n");
        out.push_str("Silently check what is already installed and signed in on this Mac:\n");
        out.push_str("1. **AI coding harnesses:** Claude Code (`claude`), Codex (`codex`), Antigravity (`antigravity`), Grok (`grok`), OpenCode (`opencode`), and Muse Code (`muse`). Note which ones are installed and already logged in.\n");
        out.push_str("2. **T3 Code:** Check `/Applications/T3 Code.app`, `/Applications/T3 Code (Beta).app`, and `~/Applications/` (version `>= 0.1.0`).\n");
        out.push_str("3. **Optional companion apps & tools:** Homebrew (`brew`), **Arsenal** (on-device tool models), **Vella** (system-wide dictation), and any local model runners (Inco Splash, Ollama, LM Studio).\n");
        out.push_str("4. **Existing folders & permissions:** Check existing Heimdall data/archive folder and run read-only `setup --check`.\n\n");

        out.push_str("## Phase 2 — Show Checklist, Ask Only These Questions, Then STOP and WAIT\n");
        out.push_str("Present a short, clear **\"Already have (will reuse) vs. Will install / download\"** checklist of what you found in Phase 1.\n");
        out.push_str("Then ask ONLY these concise questions and **STOP — wait for the user's reply before installing or changing anything**:\n");
        out.push_str("1. **Your name:** What should Heimdall call you?\n");
        out.push_str("2. **Files & archive folder:** Where should Heimdall keep its notes, memory, and archive folder? (Suggest a sensible default.)\n");
        out.push_str("3. **AI backend:** Should Heimdall reuse your detected cloud harness(es) through T3 Code, or would you prefer a local model?\n");
        out.push_str("4. **Voice & language:** Would you like a built-in on-device voice (Pokka Mini · 15 languages, or Pokka Full · 25 languages — and which language/speaker), a custom cloud/local TTS provider, or silent / set up later?\n");
        out.push_str("5. **Optional apps:** Do you want **Arsenal** (100+ local tool models) and/or **Vella** (dictation sharing Heimdall's speech model)?\n\n");

        out.push_str("## Phase 3 — Apply Approved Setup (ONLY After the User Replies)\n");
        let mut step = 1usize;

        if self.is_checked(PromptSection::CoreAndT3) {
            out.push_str(&format!("{step}. **T3 Code & Harnesses:** If the user chose cloud harnesses, install T3 Code if missing (official release or `brew install --cask t3-code`, never repackaged), connect Heimdall to T3 Code so it automatically recognizes all detected harness logins, and register Heimdall's MCP server cleanly.\n"));
            step += 1;
        }

        if self.is_checked(PromptSection::LocalGlimmerSplash) {
            out.push_str(&format!("{step}. **Local Model (only if the user asked for local):** Match the runner and model to this Mac's RAM — Inco Splash (`Muse Glimmer 1.5` INT4 on Apple Silicon with ample RAM), Ollama, or LM Studio — confirm weight size before downloading, and wire the OpenAI-compatible endpoint into Heimdall.\n"));
            step += 1;
        }

        if self.is_checked(PromptSection::VoicePokka) {
            let pack = if self.pokka_full {
                "Pokka Full (497 MB, 25 languages, 40 voices)"
            } else {
                "Pokka Mini (162 MB, 15 languages, 30 voices)"
            };
            out.push_str(&format!("{step}. **Listening & Voice:** Download Heimdall's unified on-device Listening & Wake package (Parakeet Ultra + smart wake decider), configure the user's chosen voice ({pack}, custom TTS provider, or silent mode), and set their name and archive folder.\n"));
            step += 1;
        }

        out.push_str(&format!("{step}. **Optional Companion Apps:** Install Arsenal and/or Vella ONLY if the user said yes in Phase 2.\n"));
        step += 1;

        if self.is_checked(PromptSection::VerifyAndConfirm) {
            out.push_str(&format!("{step}. **Verify & Hand Over System Permissions:** Run `\"{}\" setup --check` and `\"{}\" setup --verify --ask`. Leave ONLY macOS system permission clicks (Microphone required; System Audio, Screen Recording, and Accessibility optional) for the user, and summarize what is ready.\n", exe.display(), exe.display()));
        }

        out
    }

    /// Assembles the focused 2-phase Local Model Agent Prompt (Toby, 24 Dec 01:55):
    /// Inspects chip/RAM/disk/runners first, recommends the best fit (Splash / Ollama / LM Studio),
    /// STOPS and asks the user to confirm before downloading any weights, then configures Heimdall.
    pub(crate) fn assemble_local(&self, exe: &Path) -> String {
        let mut out = String::new();
        out.push_str("# Heimdall Local Model Setup Prompt\n\n");
        out.push_str("By the way, the user wants to run **Heimdall** with a **local AI model** on this Mac.\n\n");
        out.push_str(&format!("Heimdall CLI binary: \"{}\"\n", exe.display()));
        out.push_str(&format!("Setup documentation: {SETUP_DOCS_URL}\n\n"));

        out.push_str("## Phase 1 — Inspect This Mac First (Install or Download NOTHING Yet)\n");
        out.push_str("- Check the Apple Silicon chip, unified memory (RAM), and free disk space (`sysctl hw.memsize`, `df -h /`).\n");
        out.push_str("- Check which local runners and models are already installed: **Inco Splash** (`http://127.0.0.1:8127/v1`), **Ollama**, **LM Studio**, and **Arsenal**.\n\n");

        out.push_str("## Phase 2 — Recommend, Ask, and STOP Before Downloading Any Weights\n");
        out.push_str("- Based on this Mac's memory and what is already installed, recommend the best option:\n");
        out.push_str("  - **32 GB+ unified memory:** Inco Splash with `Muse Glimmer 1.5` (30B, INT4 Q4_K, RAM-first KV cache) is recommended for fast agent turns.\n");
        out.push_str("  - **16–24 GB unified memory:** Recommend a lighter local model via Ollama or LM Studio that leaves comfortable headroom for macOS and Heimdall's on-device listening.\n");
        out.push_str("- Show a clear **\"Already installed vs. Will install / download (with exact GB size)\"** summary.\n");
        out.push_str("- **STOP and ask the user to confirm** before installing any runner or downloading any model weights.\n\n");

        out.push_str("## Phase 3 — Apply Only After Confirmation\n");
        out.push_str("- Install or start the confirmed local server, pull the approved model, connect Heimdall to its OpenAI-compatible endpoint, and verify with a quick test turn.\n");
        out.push_str(&format!("- Run `\"{}\" setup --check` to confirm the local backend is healthy and report back clearly.\n", exe.display()));
        out
    }
}

/// Copies `text` to the macOS general pasteboard; returns whether the pasteboard accepted the string.
pub(crate) fn copy_to_clipboard(text: &str) -> bool {
    let board = objc2_app_kit::NSPasteboard::generalPasteboard();
    board.clearContents();
    unsafe { board.setString_forType(&super::super::util::ns(text), objc2_app_kit::NSPasteboardTypeString) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_builder_enforces_two_phase_gate_and_covers_all_harnesses() {
        for s in PromptSection::ALL {
            assert!(s.summary().len() <= 105, "{s:?} summary too long for UI");
        }
        let exe = Path::new("/Applications/Heimdall.app/Contents/MacOS/Heimdall");
        let mut b = PromptBuilder::default();
        let full = b.assemble(exe);
        assert!(full.contains("Phase 1"));
        assert!(full.contains("Phase 2"));
        assert!(full.contains("Phase 3"));
        assert!(full.contains("DO NOT Install or Change Anything Until They Reply"));
        assert!(full.contains("Already have (will reuse) vs. Will install / download"));
        assert!(full.contains("Claude Code"));
        assert!(full.contains("Codex"));
        assert!(full.contains("Antigravity"));
        assert!(full.contains("Grok"));
        assert!(full.contains("OpenCode"));
        assert!(full.contains("Muse Code"));
        assert!(full.contains("T3 Code"));
        assert!(full.contains("Arsenal"));
        assert!(full.contains("Vella"));
        assert!(full.contains("Pokka Mini"));
        assert!(full.contains(SETUP_DOCS_URL));
        // Zero private leaks in public prompt.
        assert!(!full.contains("Toby"));
        assert!(!full.contains("Vault"));
        assert!(!full.contains("Drama"));

        // Local model prompt enforces 2-phase hardware check + confirm before download.
        let local = b.assemble_local(exe);
        assert!(local.contains("local AI model"));
        assert!(local.contains("Splash"));
        assert!(local.contains("Ollama"));
        assert!(local.contains("LM Studio"));
        assert!(local.contains("STOP and ask the user to confirm"));

        // Switching to Pokka Full updates the voice section dynamically.
        b.pokka_full = true;
        let with_full = b.assemble(exe);
        assert!(with_full.contains("Pokka Full"));
        assert!(with_full.contains("25 languages"));
    }
}
