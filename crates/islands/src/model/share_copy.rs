//! What a click on the viewer's drag handle puts on the clipboard (`mac/share.rs`), with the clipboard behind a trait so
//! a test hands it a fake one.
//!
//! Bug note 2026-12-02T11-09-23 (the island's copy button did nothing): a click whose build answered nothing, or whose build was lost, left the clipboard as it was, with no line in
//! the log. The rule (21 Nov): the button puts the whole report on the clipboard, ready to paste into a chat. Now the
//! self-contained copy goes when it was made, the file itself when the copy could not be made, and nothing only when
//! the file may not be shared, or when the user copied something else while the copy was made; every click says which.

use std::path::{Path, PathBuf};

/// The clipboard a click writes to: the general pasteboard in the app, a fake in tests.
pub trait Clipboard {
    /// Bumped by every write, his own included.
    fn change_count(&self) -> isize;
    /// The file alone on the clipboard, as Finder's Copy puts it there.
    fn put_file(&self, path: &Path);
}

/// What the copy's build answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// The copy to hand over (the self-contained page, or the file as it is).
    Made(PathBuf),
    /// The file may not be shared (`share::shareable_at`'s `PermissionDenied`): nothing goes.
    Refused,
    /// The build ended without an answer (its thread died).
    Lost,
}

/// What the click did.
#[derive(Debug, Clone, PartialEq)]
pub enum Copied {
    Put(PathBuf),
    Refused,
    /// He put something else on the clipboard while the copy was made: his copy stays.
    HisOwnSince,
}

/// Puts the answer on `cb`. `asked_at` is the clipboard's change count when the click waited for a build (`None`: the
/// answer was there at the click).
pub fn deliver(cb: &dyn Clipboard, answer: Answer, original: &Path, asked_at: Option<isize>) -> Copied {
    if asked_at.is_some_and(|before| cb.change_count() != before) {
        return Copied::HisOwnSince;
    }
    let path = match answer {
        Answer::Made(p) if p.exists() => p,
        // A copy swept away meanwhile, or no answer: the file itself, which is what the button promises.
        Answer::Made(_) | Answer::Lost => original.to_path_buf(),
        Answer::Refused => return Copied::Refused,
    };
    cb.put_file(&path);
    Copied::Put(path)
}

/// The log line for a click (`share:` lines, so the next "it doesn't work" can be read back).
pub fn line(original: &Path, c: &Copied) -> String {
    match c {
        Copied::Put(p) if p == original => format!("share: copied {} as it is", original.display()),
        Copied::Put(p) => format!("share: copied {} as {}", original.display(), p.display()),
        Copied::Refused => format!("share: {} may not be shared; the clipboard is left as it was", original.display()),
        Copied::HisOwnSince => format!("share: {}: something else was copied while its copy was made; that stays", original.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Fake {
        count: Cell<isize>,
        files: RefCell<Vec<PathBuf>>,
    }
    impl Clipboard for Fake {
        fn change_count(&self) -> isize {
            self.count.get()
        }
        fn put_file(&self, path: &Path) {
            self.count.set(self.count.get() + 1);
            *self.files.borrow_mut() = vec![path.to_path_buf()];
        }
    }

    /// Bug note 2026-12-02T11-09-23: the button always puts the report on the clipboard: its self-contained copy when
    /// made, the file itself when the copy was lost or swept; nothing only for a file that may not be shared, or
    /// when he copied something else meanwhile.
    #[test]
    fn a_click_always_puts_the_report_on_the_clipboard() {
        let d = std::env::temp_dir().join(format!("share-copy-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let original = d.join("training-v4.html");
        let copy = d.join("Passport reader training.html");
        std::fs::write(&original, "<p>report</p>").unwrap();
        std::fs::write(&copy, "<p>report, whole</p>").unwrap();
        let cb = Fake::default();

        assert_eq!(deliver(&cb, Answer::Made(copy.clone()), &original, None), Copied::Put(copy.clone()));
        assert_eq!(*cb.files.borrow(), vec![copy.clone()]);
        // Waited for: the build lost its answer (the old code did nothing here).
        let before = cb.change_count();
        assert_eq!(deliver(&cb, Answer::Lost, &original, Some(before)), Copied::Put(original.clone()));
        assert_eq!(*cb.files.borrow(), vec![original.clone()]);
        // A copy swept away before the click: the file itself.
        assert_eq!(deliver(&cb, Answer::Made(d.join("gone.html")), &original, None), Copied::Put(original.clone()));
        // Refused: the clipboard is left alone.
        let n = cb.change_count();
        assert_eq!(deliver(&cb, Answer::Refused, &original, None), Copied::Refused);
        assert_eq!(cb.change_count(), n);
        // He copied something else while the copy was made: his stays.
        let before = cb.change_count();
        cb.put_file(Path::new("/his/own.txt"));
        assert_eq!(deliver(&cb, Answer::Made(copy.clone()), &original, Some(before)), Copied::HisOwnSince);
        assert_eq!(*cb.files.borrow(), vec![PathBuf::from("/his/own.txt")]);
        assert!(line(&original, &Copied::Put(copy.clone())).starts_with("share: copied "));
        let _ = std::fs::remove_dir_all(&d);
    }
}
