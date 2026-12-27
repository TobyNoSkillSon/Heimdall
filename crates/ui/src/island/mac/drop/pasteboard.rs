//! A drag's pasteboard read once, at the drop, into `island::drop::Snapshot` (files, links, text, image data), and
//! its file promises (Photos, Mail attachments) received into the drops folder.

use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::ClassType;
use objc2_app_kit::{
    NSFilePromiseReceiver, NSPasteboard, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF,
    NSPasteboardTypeURL, NSPasteboardURLReadingFileURLsOnlyKey,
};
use objc2_foundation::{NSArray, NSCopying, NSDictionary, NSNumber, NSString, NSURL};

use crate::island::drop::{ImageData, Snapshot};

/// Several links in one drag, as browsers write them: `[[urls], [titles]]`.
pub(crate) const URL_LIST: &str = "WebURLsWithTitlesPboardType";

/// The types the drop target registers for (file promises too).
pub(crate) fn types() -> Retained<NSArray<NSPasteboardType>> {
    let mut all: Vec<Retained<NSString>> = unsafe {
        vec![NSPasteboardTypeFileURL.copy(), NSPasteboardTypeURL.copy(), NSPasteboardTypeString.copy(), NSPasteboardTypePNG.copy(), NSPasteboardTypeTIFF.copy()]
    };
    all.extend(NSFilePromiseReceiver::readableDraggedTypes().iter());
    for t in ["public.jpeg", "public.heic", "public.utf8-plain-text", "public.url", URL_LIST] {
        all.push(NSString::from_str(t));
    }
    NSArray::from_retained_slice(&all)
}

fn path_of(url: &str) -> Option<PathBuf> {
    let u = NSURL::URLWithString(&NSString::from_str(url))?;
    // Finder hands file reference URLs (file:///.file/id=…): resolved to a path.
    let u = u.filePathURL().unwrap_or(u);
    if !u.isFileURL() {
        return None;
    }
    u.path().map(|p| PathBuf::from(p.to_string()))
}

/// The drag's file URLs read as URL objects, with access started on each, held while the drop copies them.
///
/// A screenshot's floating thumbnail hands a file in `TemporaryItems/NSIRD_screencaptureui_…` that only the drop
/// target may read, and only once AppKit has read the URL object off the drag pasteboard (that read carries the
/// grant); the bare file-URL string gave a path that failed with EPERM (bug note 2026-11-18T23-51-26). Take this
/// before `snapshot` and keep it until `classify` has copied the files.
pub(crate) struct FileAccess {
    urls: Vec<(Retained<NSURL>, bool)>,
}

impl FileAccess {
    /// The paths the URL objects name, in order.
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        self.urls.iter().filter_map(|(u, _)| u.path().map(|p| PathBuf::from(p.to_string()))).collect()
    }
}

impl Drop for FileAccess {
    fn drop(&mut self) {
        for (u, started) in &self.urls {
            if *started {
                unsafe { u.stopAccessingSecurityScopedResource() };
            }
        }
    }
}

pub(crate) fn file_access(pb: &NSPasteboard) -> FileAccess {
    let classes: Retained<NSArray<AnyClass>> = NSArray::from_slice(&[NSURL::class()]);
    let key = unsafe { NSPasteboardURLReadingFileURLsOnlyKey };
    let yes = NSNumber::numberWithBool(true);
    let yes: &AnyObject = &yes;
    let options = NSDictionary::<NSString, AnyObject>::from_slices(&[key], &[yes]);
    let objects = unsafe { pb.readObjectsForClasses_options(&classes, Some(&options)) };
    let urls = objects
        .map(|a| a.iter().filter_map(|o| o.downcast::<NSURL>().ok()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|u| {
            let started = unsafe { u.startAccessingSecurityScopedResource() };
            (u, started)
        })
        .collect();
    FileAccess { urls }
}

/// Everything usable on `pb`, item by item; files the string types missed come from `access` (the URL objects).
pub(crate) fn snapshot_with(pb: &NSPasteboard, access: &FileAccess) -> Snapshot {
    let mut s = snapshot(pb);
    if s.files.is_empty() {
        s.files = access.paths();
        if !s.files.is_empty() {
            // Finder also puts names as text and the thumbnail its picture as data: files win, as in `classify`.
            s.urls.clear();
        }
    }
    s
}

/// Everything usable on `pb`, item by item.
pub(crate) fn snapshot(pb: &NSPasteboard) -> Snapshot {
    let mut s = Snapshot::default();
    let items = pb.pasteboardItems().map(|a| a.to_vec()).unwrap_or_default();
    let (file_t, url_t, string_t) = unsafe { (NSPasteboardTypeFileURL, NSPasteboardTypeURL, NSPasteboardTypeString) };
    for item in &items {
        let mut file = false;
        if let Some(f) = item.stringForType(file_t) {
            if let Some(p) = path_of(&f.to_string()) {
                s.files.push(p);
                file = true;
            }
        }
        if file {
            // A file item's own picture (a screenshot thumbnail may carry it as data too): kept for when the file
            // itself cannot be read.
            if s.image.is_none() {
                s.image = image_of(item);
            }
            continue;
        }
        if let Some(u) = item.stringForType(url_t) {
            let u = u.to_string();
            if u.starts_with("file:") {
                if let Some(p) = path_of(&u) {
                    s.files.push(p);
                }
            } else if !u.trim().is_empty() {
                s.urls.push(u);
            }
        }
        if let Some(t) = item.stringForType(string_t) {
            let t = t.to_string();
            // Several items may each be a link as text alone.
            if item.stringForType(url_t).is_none() {
                s.urls.extend(crate::island::drop::as_link(&t));
            }
            s.text.get_or_insert(t);
        }
        if s.image.is_none() {
            s.image = image_of(item);
        }
    }
    if s.files.is_empty() {
        let listed = url_list(pb);
        if listed.len() > s.urls.len() {
            s.urls = listed;
        }
    }
    if s.image.is_none() {
        let (png_t, tiff_t) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
        s.image = [(png_t, "png"), (tiff_t, "tiff")]
            .into_iter()
            .find_map(|(t, ext)| pb.dataForType(t).map(|d| ImageData { bytes: d.to_vec(), ext }));
    }
    s.files.dedup();
    s.urls.dedup();
    s
}

/// The links of a `URL_LIST`, when the drag has one (its first array; the second is their titles).
fn url_list(pb: &NSPasteboard) -> Vec<String> {
    let Some(list) = pb.propertyListForType(&NSString::from_str(URL_LIST)) else { return vec![] };
    let Some(urls) = list.downcast::<NSArray>().ok().and_then(|a| a.firstObject()).and_then(|o| o.downcast::<NSArray>().ok()) else {
        return vec![];
    };
    urls.iter()
        .filter_map(|o| o.downcast::<NSString>().ok())
        .map(|u| u.to_string())
        .filter(|u| !u.trim().is_empty() && !u.starts_with("file:"))
        .collect()
}

/// An item's picture as data (PNG, TIFF, JPEG, HEIC: the first it has).
fn image_of(item: &objc2_app_kit::NSPasteboardItem) -> Option<ImageData> {
    let (png_t, tiff_t) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
    [(png_t, "png"), (tiff_t, "tiff")]
        .into_iter()
        .map(|(t, ext)| (item.dataForType(t), ext))
        .chain([("public.jpeg", "jpg"), ("public.heic", "heic")].into_iter().map(|(t, ext)| (item.dataForType(&NSString::from_str(t)), ext)))
        .find_map(|(d, ext)| d.map(|d| ImageData { bytes: d.to_vec(), ext }))
}

/// The drag's file promises (a photo out of Photos, a mail attachment), when it holds no file of its own.
pub(crate) fn promises(pb: &NSPasteboard) -> Vec<Retained<NSFilePromiseReceiver>> {
    let classes: Retained<NSArray<AnyClass>> = NSArray::from_slice(&[NSFilePromiseReceiver::class()]);
    let objects = unsafe { pb.readObjectsForClasses_options(&classes, None) };
    objects
        .map(|a| a.iter().filter_map(|o| o.downcast::<NSFilePromiseReceiver>().ok()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_file_reference_url_is_a_path() {
        assert_eq!(super::path_of("file:///Users/toby/Desktop/a%20b.png"), Some(std::path::PathBuf::from("/Users/toby/Desktop/a b.png")));
        assert_eq!(super::path_of("not a url"), None);
    }
}
