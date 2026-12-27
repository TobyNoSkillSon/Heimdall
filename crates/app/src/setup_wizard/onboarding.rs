//! Public Setup only. The catalog is the receipt for a sign-in. Terminal owns all CLI I/O.
use super::*;
use t3::setup::SetupOrchestrator;

#[derive(Default)]
struct Recovery {
    generation: u64,
    checkpoint: Option<u64>,
    busy: bool,
    reply: Option<String>,
    link: Option<String>,
    login: Option<String>,
}
static RECOVERY: std::sync::LazyLock<Mutex<Recovery>> = std::sync::LazyLock::new(Default::default);
static UPDATE: Mutex<Option<(String, String)>> = Mutex::new(None);

pub(super) fn reset() {
    let mut r = RECOVERY.lock().unwrap();
    *r = Recovery {
        generation: r.generation.wrapping_add(1),
        ..Default::default()
    };
}

pub(super) fn retry(catalog: &crate::relay_catalog::RelayCatalog) {
    let mut r = RECOVERY.lock().unwrap();
    r.checkpoint = Some(catalog.setup_checkpoint());
}

pub(super) fn check_update() {
    let Some(app) = detect_t3().best().cloned() else {
        return;
    };
    let version = app.version;
    let mut cache = UPDATE.lock().unwrap();
    if cache.as_ref().is_some_and(|(v, _)| v == &version) {
        return;
    }
    *cache = Some((version.clone(), "Checking…".into()));
    if std::thread::Builder::new()
        .name("setup-t3-update".into())
        .spawn(move || {
            let line = match t3::install::available_update(&version) {
                Ok(Some(v)) => format!("{v} available"),
                Ok(None) => "Up to date".into(),
                Err(_) => "Check unavailable".into(),
            };
            let mut current = UPDATE.lock().unwrap();
            if current.as_ref().is_some_and(|(v, _)| v == &version) {
                *current = Some((version, line));
            }
        })
        .is_err()
    {
        *cache = None;
    }
}

pub(super) fn populate(state: &mut ui::T3Setup, source: &RelaySource) {
    if let Some(app) = &state.found {
        state.onboarding.update = UPDATE
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(v, _)| v == &app.version)
            .map(|(_, s)| s.clone());
    }
    if !state.connected() {
        return;
    }
    let o = &mut state.onboarding;
    o.routes = source.catalog.setup_routes();
    o.main = o
        .routes
        .iter()
        .find(|(a, m, _)| source.account.as_ref() == Some(a) && source.model.as_ref() == Some(m))
        .map(|r| r.2.clone());
    o.background = o
        .routes
        .iter()
        .find(|(a, m, _)| {
            ui::t3_instance(&source.background.0) == Some(a.as_str()) && &source.background.1 == m
        })
        .map(|r| r.2.clone());
    let mut r = RECOVERY.lock().unwrap();
    if r.login.as_ref().is_some_and(|id| {
        o.routes
            .iter()
            .any(|(a, _, _)| a.to_ascii_lowercase().starts_with(id.as_str()))
    }) {
        r.login = None;
        r.reply = None;
    }
    o.rechecked = r
        .checkpoint
        .is_some_and(|c| source.catalog.answered_after(c));
    o.busy = r.busy;
    o.reply = r.reply.clone();
    o.link = r.link.clone();
    o.login = r.login.clone();
}

mod handoff;
pub(super) fn login(id: &str, state: &ui::T3Setup) {
    if state
        .onboarding
        .routes
        .iter()
        .any(|(a, _, _)| a.to_ascii_lowercase().starts_with(id))
    {
        return;
    }
    let Some(script) = handoff::script(id) else {
        return;
    };
    reset();
    let mut r = RECOVERY.lock().unwrap();
    match handoff::open(script) {
        Ok(()) => {
            r.login = Some(id.into());
            r.reply =
                Some("Finish sign-in in Terminal. If needed, add the provider in T3 Code.".into());
        }
        Err(_) => r.reply = Some("Could not open Terminal. Sign in through T3 Code.".into()),
    }
}

pub(super) fn help(
    state: &ui::T3Setup,
    catalog: &crate::relay_catalog::RelayCatalog,
    instance: String,
    model: String,
) {
    if state.repaired() || state.onboarding.busy {
        return;
    }
    let Some((client, runtime)) = catalog.setup_source() else {
        return;
    };
    if !state
        .onboarding
        .routes
        .iter()
        .any(|r| r.0 == instance && r.1 == model)
    {
        return;
    }
    let root = heimdall_home::data_dir().join("setup-help");
    reset();
    let generation = {
        let mut r = RECOVERY.lock().unwrap();
        r.checkpoint = Some(catalog.setup_checkpoint());
        r.busy = true;
        r.generation
    };
    runtime.spawn(async move {
        let result = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            let (thread, link) = client.diagnose(&root, &instance, &model).await.ok()?;
            {
                let mut r = RECOVERY.lock().unwrap();
                if r.generation != generation {
                    return None;
                }
                r.link = link;
            }
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                if !T3_SHOWN.load(Ordering::Acquire)
                    || RECOVERY.lock().unwrap().generation != generation
                {
                    return None;
                }
                if let Ok(Some(reply)) = client.answer(&thread).await {
                    return Some(reply);
                }
            }
        })
        .await
        .ok()
        .flatten();
        let mut r = RECOVERY.lock().unwrap();
        if r.generation == generation {
            r.busy = false;
            r.reply = Some(
                result.unwrap_or_else(|| "No answer yet. Open T3 Code or retry the check.".into()),
            );
        }
    });
}
