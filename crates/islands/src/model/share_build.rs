//! The handle's copy is made off the caller's thread (review 22 Nov, S11: a click or a drag before the hover's copy was
//! done built it on the main thread and hung the islands). One build at a time per handle; whoever asks meanwhile waits
//! for that one.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::share::{self, Stamp};

/// A copy and what it was made from.
#[derive(Debug, Clone)]
pub struct Made {
    pub stamps: Vec<Stamp>,
    pub path: PathBuf,
}

/// What a build hands back: `None` when nothing may or could be handed over.
pub type Done = Box<dyn FnOnce(Option<PathBuf>) + Send>;

#[derive(Default)]
struct State {
    made: Option<Made>,
    building: bool,
    waiting: Vec<Done>,
}

#[derive(Clone, Default)]
pub struct Builds(Arc<Mutex<State>>);

impl Builds {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The copy, while what it was made from is unchanged and it is still there. A few stats, never a build.
    pub fn current(&self) -> Option<PathBuf> {
        let made = self.state().made.clone()?;
        let paths: Vec<PathBuf> = made.stamps.iter().map(|s| s.0.clone()).collect();
        (share::fingerprint(&paths) == made.stamps && made.path.exists()).then_some(made.path)
    }

    /// Runs `make` on a thread of its own, or joins the build already running. Returns at once; `done` is called on
    /// the build's thread.
    pub fn start(&self, make: impl FnOnce() -> Option<Made> + Send + 'static, done: Done) {
        {
            let mut st = self.state();
            st.waiting.push(done);
            if st.building {
                return;
            }
            st.building = true;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new().name("share-copy".into()).spawn(move || {
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).ok().flatten();
            me.finish(made);
        });
        if spawned.is_err() {
            self.finish(None);
        }
    }

    fn finish(&self, made: Option<Made>) {
        let path = made.as_ref().map(|m| m.path.clone());
        let waiting = {
            let mut st = self.state();
            st.building = false;
            if made.is_some() {
                st.made = made;
            }
            std::mem::take(&mut st.waiting)
        };
        for done in waiting {
            done(path.clone());
        }
    }
}

/// How long a click or a drag's first move may wait for a build: an ordinary report is done within it, and no wait
/// the eye sees follows for a large one.
pub const SHORT_WAIT: Duration = Duration::from_millis(120);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    /// Review S11: asking for a copy never builds it on the asking (main) thread, and a second ask waits for the
    /// first one's build.
    #[test]
    fn asking_returns_at_once_and_one_build_answers_everyone() {
        let builds = Builds::default();
        let (release, gate) = mpsc::channel::<()>();
        let (built_on, on) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        let count = Arc::new(AtomicUsize::new(0));
        let caller = std::thread::current().id();
        let n = count.clone();
        let a = answer.clone();
        builds.start(
            move || {
                n.fetch_add(1, Ordering::SeqCst);
                built_on.send(std::thread::current().id()).unwrap();
                gate.recv().unwrap();
                Some(Made { stamps: vec![], path: PathBuf::from("/") })
            },
            Box::new(move |p| a.send(p).unwrap()),
        );
        assert_ne!(on.recv().unwrap(), caller);
        let n = count.clone();
        builds.start(
            move || {
                n.fetch_add(1, Ordering::SeqCst);
                None
            },
            Box::new(move |p| answer.send(p).unwrap()),
        );
        assert!(builds.current().is_none(), "the caller is free while the build waits");
        release.send(()).unwrap();
        for _ in 0..2 {
            assert_eq!(answers.recv().unwrap(), Some(PathBuf::from("/")));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(builds.current(), Some(PathBuf::from("/")));
    }
}
