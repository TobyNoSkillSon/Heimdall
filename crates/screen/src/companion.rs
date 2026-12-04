//! Something that lives only while Seeing records and stops before anything else when Seeing stops: the personal
//! edition's camera (`gaze::Camera`, attached by the app). Seeing off always cuts the camera because the capture owns
//! it and drops it first (`ScreenCapture`'s drop), whichever path turned Seeing off.
use std::any::Any;
use std::sync::Mutex;

/// The capture's companion slot (behind a lock, so the capture stays `Sync` whatever the companion is).
#[derive(Default)]
pub struct Companion(Mutex<Option<Box<dyn Any + Send>>>);
impl Companion {
    /// Puts `next` in the slot and hands back what was there (the caller stops it with its own reason).
    pub fn replace(&mut self, next: Option<Box<dyn Any + Send>>) -> Option<Box<dyn Any + Send>> {
        std::mem::replace(self.0.get_mut().unwrap_or_else(|e| e.into_inner()), next)
    }
    /// Reads the companion (the app downcasts it to its camera).
    pub fn with<R>(&self, f: impl FnOnce(Option<&(dyn Any + Send)>) -> R) -> R {
        let slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f(slot.as_deref())
    }
    pub fn is_some(&self) -> bool {
        self.with(|c| c.is_some())
    }
    /// Drops the companion now (the capture's first step when it stops).
    pub fn stop(&mut self) {
        drop(self.replace(None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Flag(Arc<Mutex<Vec<&'static str>>>, &'static str);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.lock().unwrap().push(self.1);
        }
    }

    #[test]
    fn the_companion_stops_first_and_a_replaced_one_is_handed_back() {
        let log = Arc::new(Mutex::new(vec![]));
        let mut slot = Companion::default();
        assert!(slot.replace(Some(Box::new(Flag(log.clone(), "camera")))).is_none());
        let back = slot.replace(Some(Box::new(Flag(log.clone(), "camera 2")))).unwrap();
        assert!(back.downcast_ref::<Flag>().is_some(), "the caller gets its camera back to stop it");
        drop(back);
        assert_eq!(*log.lock().unwrap(), vec!["camera"]);
        // The capture's drop order: companion first, then the journal, then the stream.
        slot.stop();
        log.lock().unwrap().push("journal");
        assert_eq!(*log.lock().unwrap(), vec!["camera", "camera 2", "journal"]);
        assert!(!slot.is_some());
    }
}
