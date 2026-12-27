//! The files a drag promised, put back in the order it promised them (`Target::receive_promises`).
//!
//! macOS calls back once per promised file, on the promise queue, in whatever order the files finish. The drop's
//! files must keep the drag's order: receiver by receiver, and within a receiver by the names it promised. A file
//! written under another name than promised (macOS renames on a clash) takes the receiver's first slot no exact name
//! claimed, in arrival order. A failed file still fills its slot, so the drop completes, but brings no file. A second
//! callback for the same written path, or more callbacks than a receiver promised, is ignored: each file is taken once.
//! Nothing here waits: each callback records and returns, and the one that completes the set gets the ordered files.

use std::path::PathBuf;

/// One callback's outcome: where the file was to be written, and whether it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Arrival {
    /// The URL macOS handed with the callback, written or not.
    pub(crate) at: PathBuf,
    /// False when the callback carried an error.
    pub(crate) ok: bool,
}

#[derive(Debug, Default)]
pub(crate) struct PromiseOrder {
    /// Per receiver, in drag order: the names it promised (`None` when it named none: one unnamed slot).
    promised: Vec<Vec<Option<String>>>,
    /// Per receiver, what arrived, in arrival order.
    arrived: Vec<Vec<Arrival>>,
    done: bool,
}

impl PromiseOrder {
    /// `names[i]` is receiver `i`'s `fileNames`, in its order. A receiver that names none still gets one slot.
    pub(crate) fn new(names: Vec<Vec<String>>) -> PromiseOrder {
        let promised: Vec<Vec<Option<String>>> =
            names.into_iter().map(|n| if n.is_empty() { vec![None] } else { n.into_iter().map(Some).collect() }).collect();
        let arrived = vec![Vec::new(); promised.len()];
        PromiseOrder { promised, arrived, done: false }
    }

    /// Every file of every receiver, the number of callbacks that completes the drop.
    pub(crate) fn total(&self) -> usize {
        self.promised.iter().map(Vec::len).sum()
    }

    /// Record receiver `receiver`'s callback. Returns the written files in promised order, once: on the callback that
    /// completes the set. A duplicate, an extra or an unknown receiver changes nothing and returns `None`.
    pub(crate) fn arrive(&mut self, receiver: usize, arrival: Arrival) -> Option<Vec<PathBuf>> {
        if self.done {
            return None;
        }
        let (Some(slots), Some(got)) = (self.promised.get(receiver), self.arrived.get_mut(receiver)) else {
            return None;
        };
        // A callback with no path to tell it by (never seen) is counted, so the drop still completes.
        let repeat = !arrival.at.as_os_str().is_empty() && got.iter().any(|a| a.at == arrival.at);
        if got.len() >= slots.len() || repeat {
            return None;
        }
        got.push(arrival);
        if self.arrived.iter().map(Vec::len).sum::<usize>() < self.total() {
            return None;
        }
        self.done = true;
        Some(self.ordered())
    }

    fn ordered(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for (slots, got) in self.promised.iter().zip(&self.arrived) {
            let mut filled: Vec<Option<&Arrival>> = vec![None; slots.len()];
            let mut used = vec![false; got.len()];
            // Exact names first, each to the first open slot that promised it.
            for (j, a) in got.iter().enumerate() {
                let name = a.at.file_name().map(|n| n.to_string_lossy().into_owned());
                if let Some(k) = (0..slots.len()).find(|&k| filled[k].is_none() && name.is_some() && slots[k] == name) {
                    filled[k] = Some(a);
                    used[j] = true;
                }
            }
            // The rest, renamed or unnamed, to the open slots in arrival order.
            let mut rest = got.iter().zip(&used).filter(|(_, u)| !**u).map(|(a, _)| a);
            for slot in filled.iter_mut().filter(|s| s.is_none()) {
                *slot = rest.next();
            }
            out.extend(filled.into_iter().flatten().filter(|a| a.ok).map(|a| a.at.clone()));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(p: &str) -> Arrival {
        Arrival { at: PathBuf::from(p), ok: true }
    }
    fn failed(p: &str) -> Arrival {
        Arrival { at: PathBuf::from(p), ok: false }
    }
    fn names(n: &[&[&str]]) -> Vec<Vec<String>> {
        n.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect()
    }
    fn paths(p: &[&str]) -> Option<Vec<PathBuf>> {
        Some(p.iter().map(PathBuf::from).collect())
    }

    #[test]
    fn receivers_finishing_out_of_order_keep_the_drags_order() {
        let mut o = PromiseOrder::new(names(&[&["a.jpg"], &["b.jpg"], &["c.jpg"]]));
        assert_eq!(o.arrive(2, ok("/d/c.jpg")), None);
        assert_eq!(o.arrive(0, ok("/d/a.jpg")), None);
        assert_eq!(o.arrive(1, ok("/d/b.jpg")), paths(&["/d/a.jpg", "/d/b.jpg", "/d/c.jpg"]));
    }

    #[test]
    fn one_receivers_files_keep_their_promised_names_order() {
        let mut o = PromiseOrder::new(names(&[&["one.eml", "two.eml", "three.eml"], &["x.png"]]));
        assert_eq!(o.total(), 4);
        assert_eq!(o.arrive(0, ok("/d/three.eml")), None);
        assert_eq!(o.arrive(1, ok("/d/x.png")), None);
        assert_eq!(o.arrive(0, ok("/d/one.eml")), None);
        assert_eq!(o.arrive(0, ok("/d/two.eml")), paths(&["/d/one.eml", "/d/two.eml", "/d/three.eml", "/d/x.png"]));
    }

    #[test]
    fn a_renamed_file_takes_the_slot_no_exact_name_claimed() {
        // Two promised "IMG.jpg": macOS writes the second as "IMG 2.jpg", and it may land first.
        let mut o = PromiseOrder::new(names(&[&["IMG.jpg", "IMG.jpg", "z.jpg"]]));
        assert_eq!(o.arrive(0, ok("/d/IMG 2.jpg")), None);
        assert_eq!(o.arrive(0, ok("/d/z.jpg")), None);
        assert_eq!(o.arrive(0, ok("/d/IMG.jpg")), paths(&["/d/IMG.jpg", "/d/IMG 2.jpg", "/d/z.jpg"]));
    }

    #[test]
    fn unnamed_slots_fill_in_arrival_order() {
        let mut o = PromiseOrder::new(names(&[&[], &["b"]]));
        assert_eq!(o.total(), 2);
        assert_eq!(o.arrive(1, ok("/d/b")), None);
        assert_eq!(o.arrive(0, ok("/d/whatever.pdf")), paths(&["/d/whatever.pdf", "/d/b"]));
    }

    #[test]
    fn a_failed_file_completes_the_drop_without_a_file() {
        let mut o = PromiseOrder::new(names(&[&["a", "b"], &["c"]]));
        assert_eq!(o.arrive(0, failed("/d/a")), None);
        assert_eq!(o.arrive(1, ok("/d/c")), None);
        assert_eq!(o.arrive(0, ok("/d/b")), paths(&["/d/b", "/d/c"]));
    }

    #[test]
    fn all_failed_completes_once_with_nothing() {
        let mut o = PromiseOrder::new(names(&[&["a"], &["b"]]));
        assert_eq!(o.arrive(1, failed("/d/b")), None);
        assert_eq!(o.arrive(0, failed("/d/a")), Some(vec![]));
        assert_eq!(o.arrive(0, ok("/d/a")), None);
    }

    #[test]
    fn duplicates_extras_and_unknown_receivers_are_taken_once_or_not_at_all() {
        let mut o = PromiseOrder::new(names(&[&["a"], &["b", "c"]]));
        assert_eq!(o.arrive(1, ok("/d/b")), None);
        // The same file again does not stand in for "c".
        assert_eq!(o.arrive(1, ok("/d/b")), None);
        assert_eq!(o.arrive(1, failed("/d/b")), None);
        assert_eq!(o.arrive(7, ok("/d/zz")), None);
        assert_eq!(o.arrive(0, ok("/d/a")), None);
        // More than receiver 0 promised: ignored, not counted towards "c".
        assert_eq!(o.arrive(0, ok("/d/a2")), None);
        assert_eq!(o.arrive(1, ok("/d/c")), paths(&["/d/a", "/d/b", "/d/c"]));
        // Complete: nothing after it fires again.
        assert_eq!(o.arrive(1, ok("/d/d")), None);
    }

    #[test]
    fn failures_without_a_path_each_count() {
        let mut o = PromiseOrder::new(names(&[&["a", "b"]]));
        assert_eq!(o.arrive(0, failed("")), None);
        assert_eq!(o.arrive(0, failed("")), Some(vec![]));
    }

    #[test]
    fn no_receivers_never_completes() {
        let mut o = PromiseOrder::new(vec![]);
        assert_eq!(o.total(), 0);
        assert_eq!(o.arrive(0, ok("/d/a")), None);
    }
}
