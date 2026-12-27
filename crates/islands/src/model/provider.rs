//! Who runs a job and what its steps are called (islands redesign, 22 Nov; `lab/islands-redesign/reference.md`).
//!
//! A thread-bound job island carries `provider` (T3's `providerInstanceId`, e.g. `claudeAgent`, `codex`,
//! `antigravity`, `grok`) and `model` (T3's model id, e.g. `claude-opus-5-5`), written by Heimdall's binding. The
//! helper draws the provider's own mark in the header and the model on the meta row; the stage band's segments become
//! a step list with a glyph, a past-tense word for finished stages and a duration. Pure, so it is tested here.

/// The agent behind a job, as far as its mark goes. `Other` draws the neutral mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
    Antigravity,
    Muse,
    Other,
}

impl Provider {
    /// The provider from T3's instance id, else from the model id; `None` when neither says anything (an island that
    /// follows no thread keeps its own icon).
    pub fn of(instance: Option<&str>, model: Option<&str>) -> Option<Provider> {
        let by = |s: &str| {
            let s = s.to_ascii_lowercase();
            if s.contains("claude") || s.contains("anthropic") || s.starts_with("opus") || s.starts_with("sonnet") || s.starts_with("haiku") {
                Some(Provider::Claude)
            } else if s.contains("codex") || s.contains("openai") || s.contains("chatgpt") || s.starts_with("gpt") || s.starts_with("o3") || s.starts_with("o4") {
                Some(Provider::Codex)
            } else if s.contains("antigravity") || s.contains("gemini") {
                Some(Provider::Antigravity)
            } else if s.contains("muse") || s.contains("glimmer") || s.contains("meta-models") {
                Some(Provider::Muse)
            } else {
                None
            }
        };
        let inst = instance.map(str::trim).filter(|s| !s.is_empty());
        let model = model.map(str::trim).filter(|s| !s.is_empty());
        inst.and_then(by).or_else(|| model.and_then(by)).or_else(|| (inst.is_some() || model.is_some()).then_some(Provider::Other))
    }

    /// The file stem of its mark in the providers folder (`assets/personal/providers`); `None` for the neutral mark.
    pub fn asset(self) -> Option<&'static str> {
        match self {
            Provider::Claude => Some("claude"),
            Provider::Codex => Some("codex"),
            Provider::Antigravity => Some("antigravity"),
            Provider::Muse => Some("muse"),
            Provider::Other => None,
        }
    }

    /// Its name, for the meta row when the model is unknown.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "Claude",
            Provider::Codex => "Codex",
            Provider::Antigravity => "Antigravity",
            Provider::Muse => "Muse Code",
            Provider::Other => "",
        }
    }
}

/// A model id as people say it: `claude-opus-5-5` → "Opus 5.5", `gpt-5.5-codex` → "GPT-5.5 Codex",
/// `gemini-3-pro` → "Gemini 3 Pro", `grok-5` → "Grok 5". The vendor word goes when the mark already says it (Claude).
/// `None` for an empty id or T3's placeholder defaults.
pub fn model_label(model: &str) -> Option<String> {
    let m = model.trim();
    if m.is_empty() || m.ends_with("-default") || m == "default" {
        return None;
    }
    let m = m.rsplit('/').next().unwrap_or(m);
    // A dated snapshot suffix (`-20251001`) says nothing to the eye.
    let parts: Vec<&str> = m.split(['-', '_', ' ']).filter(|p| !p.is_empty() && !(p.len() >= 8 && p.chars().all(|c| c.is_ascii_digit()))).collect();
    let mut words: Vec<String> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let p = parts[i];
        let lower = p.to_ascii_lowercase();
        if i == 0 && lower == "claude" {
            i += 1;
            continue;
        }
        if lower == "gpt" && i + 1 < parts.len() {
            words.push(format!("GPT-{}", parts[i + 1]));
            i += 2;
            continue;
        }
        // Version numbers split by dashes join with dots: 5-5 → 5.5.
        if p.chars().all(|c| c.is_ascii_digit()) {
            let mut v = p.to_owned();
            while i + 1 < parts.len() && parts[i + 1].chars().all(|c| c.is_ascii_digit()) && parts[i + 1].len() <= 2 {
                v.push('.');
                v.push_str(parts[i + 1]);
                i += 1;
            }
            words.push(v);
            i += 1;
            continue;
        }
        let mut c = p.chars();
        let w = if p.len() <= 2 && p.chars().any(|c| c.is_ascii_digit()) {
            p.to_ascii_lowercase()
        } else {
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        };
        words.push(w);
        i += 1;
    }
    let s = words.join(" ");
    (!s.is_empty()).then_some(s)
}

/// What the meta row says for a job: the model's label, else the provider's name, else nothing.
pub fn meta_label(instance: Option<&str>, model: Option<&str>) -> Option<String> {
    model.and_then(model_label).or_else(|| Provider::of(instance, None).map(|p| p.name().to_owned()).filter(|n| !n.is_empty()))
}

/// A stage as a finished step reads: "Reading" → "Read", "Building" → "Built". A word it does not know stays.
pub fn past(stage: &str) -> String {
    let s = match stage {
        "Reading" => "Read",
        "Researching" => "Researched",
        "Editing" => "Edited",
        "Writing" => "Wrote",
        "Drafting" => "Drafted",
        "Downloading" => "Downloaded",
        "Labelling" => "Labelled",
        "Reviewing" => "Reviewed",
        "Checking" => "Checked",
        "Testing" => "Tested",
        "Building" => "Built",
        "Committing" => "Committed",
        "Preparing" => "Prepared",
        "Training" => "Trained",
        "Starting" => "Started",
        "Working" => "Worked",
        "Your answer" => "Answered",
        "Needs approval" | "Needs you" => "Approved",
        _ => stage,
    };
    s.to_owned()
}

/// The SF Symbol drawn beside a step (the reference's small action glyphs).
pub fn glyph(stage: &str) -> &'static str {
    match stage {
        "Reading" | "Starting" => "doc.text",
        "Researching" => "globe",
        "Editing" => "pencil",
        "Writing" | "Drafting" => "square.and.pencil",
        "Downloading" => "arrow.down.circle",
        "Labelling" => "tag",
        "Reviewing" => "eye",
        "Checking" => "checkmark.seal",
        "Testing" | "Tests" => "testtube.2",
        "Building" => "hammer",
        "Committing" => "arrow.triangle.branch",
        "Preparing" => "shippingbox",
        "Training" => "chart.line.uptrend.xyaxis",
        "Sub-agents" => "person.2",
        "Background" => "clock",
        "Your answer" | "Needs approval" | "Needs you" => "bell",
        "Paused" => "pause",
        "Failed" | "Stopped" => "xmark",
        "Done" => "checkmark",
        _ => "circle.dotted",
    }
}

/// A step's length on its row: "12 s", "4 min", "1 h 05".
pub fn step_len(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{} h {:02}", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_comes_from_the_instance_then_the_model() {
        assert_eq!(Provider::of(Some("claudeAgent"), None), Some(Provider::Claude));
        assert_eq!(Provider::of(Some("claudeAgent2"), Some("claude-opus-5-5")), Some(Provider::Claude));
        assert_eq!(Provider::of(Some("codex"), Some("gpt-5.5-codex")), Some(Provider::Codex));
        assert_eq!(Provider::of(Some("antigravity"), Some("antigravity-default")), Some(Provider::Antigravity));
        // A custom instance id says nothing; the model does.
        assert_eq!(Provider::of(Some("work"), Some("gemini-3-pro")), Some(Provider::Antigravity));
        assert_eq!(Provider::of(Some("muse"), None), Some(Provider::Muse));
        assert_eq!(Provider::of(Some("t3:muse"), Some("meta-models/Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K")), Some(Provider::Muse));
        assert_eq!(Provider::of(Some("muse-code"), None), Some(Provider::Muse));
        assert_eq!(Provider::of(Some("Muse"), None), Some(Provider::Muse));
        assert_eq!(Provider::of(Some("local"), Some("Glimmer 1.5")), Some(Provider::Muse));
        assert_eq!(Provider::Muse.asset(), Some("muse"));
        assert_eq!(Provider::Muse.name(), "Muse Code");
        assert_eq!(Provider::of(Some("grok"), Some("grok-5")), Some(Provider::Other));
        assert_eq!(Provider::of(Some("cursor"), None), Some(Provider::Other));
        assert_eq!(Provider::of(None, None), None);
        assert_eq!(Provider::of(Some(" "), Some("")), None);
    }

    #[test]
    fn models_read_as_people_say_them() {
        assert_eq!(model_label("claude-opus-5-5").as_deref(), Some("Opus 5.5"));
        assert_eq!(model_label("claude-sonnet-4-5-20250929").as_deref(), Some("Sonnet 4.5"));
        assert_eq!(model_label("claude-haiku-5-5").as_deref(), Some("Haiku 5.5"));
        assert_eq!(model_label("gpt-5.5-codex").as_deref(), Some("GPT-5.5 Codex"));
        assert_eq!(model_label("gemini-3-pro").as_deref(), Some("Gemini 3 Pro"));
        assert_eq!(model_label("grok-5").as_deref(), Some("Grok 5"));
        assert_eq!(model_label("antigravity-default"), None);
        assert_eq!(model_label(""), None);
        assert_eq!(meta_label(Some("antigravity"), Some("antigravity-default")).as_deref(), Some("Antigravity"));
        assert_eq!(meta_label(Some("grok"), None), None);
    }

    #[test]
    fn finished_stages_read_in_the_past_and_have_a_glyph() {
        assert_eq!(past("Reading"), "Read");
        assert_eq!(past("Building"), "Built");
        assert_eq!(past("Sub-agents"), "Sub-agents");
        assert_eq!(glyph("Testing"), "testtube.2");
        assert_eq!(glyph("Something new"), "circle.dotted");
        assert_eq!(step_len(42.4), "42 s");
        assert_eq!(step_len(61.0), "1 min");
        assert_eq!(step_len(3900.0), "1 h 05");
    }
}
