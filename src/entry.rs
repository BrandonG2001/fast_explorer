//! Directory entries and fast, parallel directory listing.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry, Metadata};
use std::path::Path;
use std::time::SystemTime;

use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::error::{FsError, FsResult};
use crate::format::{format_size, format_time};

/// One row of a directory listing.
///
/// Display strings are formatted once when the listing loads (in parallel) so the
/// UI never allocates while drawing rows. `Box<str>` is an immutable, heap-allocated
/// string that is one machine word smaller than `String` (no spare capacity).
#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    os_name: OsString,
    name: Box<str>,
    name_lower: Box<str>,
    kind_text: Box<str>,
    size: Option<u64>,
    size_text: Box<str>,
    modified: Option<SystemTime>,
    modified_text: Box<str>,
    is_dir: bool,
    hidden: bool,
    selected: bool,
}

impl FileEntry {
    /// Build an entry from raw facts, pre-computing all display text.
    fn new(
        os_name: OsString,
        is_dir: bool,
        size: Option<u64>,
        modified: Option<SystemTime>,
        hidden: bool,
    ) -> Self {
        let name: Box<str> = os_name.to_string_lossy().into();
        let kind_text: Box<str> = if is_dir {
            "Folder".into()
        } else {
            Path::new(&*name).extension().map_or_else(
                || "File".into(),
                |ext| ext.to_string_lossy().to_uppercase().into(),
            )
        };
        Self {
            name_lower: name.to_lowercase().into(),
            size_text: size.map(format_size).unwrap_or_default().into(),
            modified_text: modified.map(format_time).unwrap_or_default().into(),
            os_name,
            name,
            kind_text,
            size,
            modified,
            is_dir,
            hidden,
            selected: false,
        }
    }

    /// Build an entry from a `read_dir` result. Symlinks are followed so a link to
    /// a folder behaves like a folder; broken links appear as plain files.
    fn from_dir_entry(dir_entry: &DirEntry) -> Self {
        let followed = || fs::metadata(dir_entry.path()).ok();
        // `.ok()` turns a `Result` into an `Option`, discarding the error.
        let metadata = match dir_entry.file_type() {
            Ok(file_type) if file_type.is_symlink() => followed(),
            _ => dir_entry.metadata().ok(),
        };
        let is_dir = metadata.as_ref().is_some_and(Metadata::is_dir);
        let os_name = dir_entry.file_name();
        let hidden = is_hidden(&os_name, metadata.as_ref());
        Self::new(
            os_name,
            is_dir,
            metadata.as_ref().filter(|_| !is_dir).map(Metadata::len),
            metadata.as_ref().and_then(|m| m.modified().ok()),
            hidden,
        )
    }

    /// The exact OS file name (may be non-UTF-8 on Linux); use this to build paths.
    pub fn os_name(&self) -> &OsStr {
        &self.os_name
    }

    /// The display name (lossy UTF-8).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Lower-cased display name, used for case-insensitive sorting and filtering.
    pub fn name_lower(&self) -> &str {
        &self.name_lower
    }

    /// "Folder", the upper-cased extension, or "File".
    pub fn kind_text(&self) -> &str {
        &self.kind_text
    }

    /// Size in bytes; `None` for folders whose size has not been calculated.
    pub fn size(&self) -> Option<u64> {
        self.size
    }

    /// Pre-formatted size, empty when unknown.
    pub fn size_text(&self) -> &str {
        &self.size_text
    }

    /// Last-modified time, if the OS reported one.
    pub fn modified(&self) -> Option<SystemTime> {
        self.modified
    }

    /// Pre-formatted modification time, empty when unknown.
    pub fn modified_text(&self) -> &str {
        &self.modified_text
    }

    /// Whether this entry is a folder (or a link to one).
    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    /// Whether the OS marks this entry hidden (attribute on Windows, dot-prefix elsewhere).
    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    /// Whether the entry is currently selected in its lister.
    pub fn is_selected(&self) -> bool {
        self.selected
    }

    /// Select or deselect the entry.
    pub fn set_selected(&mut self, selected: bool) {
        self.selected = selected;
    }

    /// Record a calculated size (used for folders after "Get Sizes").
    ///
    /// # Arguments
    ///
    /// * `bytes` - Total size in bytes.
    pub fn set_size(&mut self, bytes: u64) {
        self.size = Some(bytes);
        self.size_text = format_size(bytes).into();
    }
}

/// Decide whether an entry is hidden on Windows (the `HIDDEN` file attribute).
#[cfg(windows)]
fn is_hidden(_name: &OsStr, metadata: Option<&Metadata>) -> bool {
    // Trait import: brings Windows-only methods such as `file_attributes()` into scope.
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    metadata.is_some_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

/// Decide whether an entry is hidden on Unix-like systems (name starts with a dot).
#[cfg(not(windows))]
fn is_hidden(name: &OsStr, _metadata: Option<&Metadata>) -> bool {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().first() == Some(&b'.')
}

/// List a directory, gathering metadata for every entry in parallel.
///
/// On Windows the metadata arrives with the directory scan itself; on Linux each
/// entry needs a `stat` call, which is where the rayon parallelism pays off.
///
/// # Arguments
///
/// * `dir` - Directory to list.
///
/// # Returns
///
/// All entries in arbitrary order (callers sort them).
///
/// # Errors
///
/// Returns `FsError::Io` if the directory cannot be opened. Individual entries that
/// vanish or cannot be read mid-scan are skipped.
pub fn list_directory(dir: &Path) -> FsResult<Vec<FileEntry>> {
    let dir_entries: Vec<DirEntry> = fs::read_dir(dir)
        .map_err(FsError::io("read directory", dir))?
        .filter_map(Result::ok)
        .collect();
    Ok(dir_entries
        .into_par_iter()
        .map(|dir_entry| FileEntry::from_dir_entry(&dir_entry))
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Test helper: a folder entry with the given name.
    pub(crate) fn dir_entry(name: &str) -> FileEntry {
        FileEntry::new(name.into(), true, None, None, false)
    }

    /// Test helper: a file entry with the given name and size.
    pub(crate) fn file_entry(name: &str, size: u64) -> FileEntry {
        FileEntry::new(name.into(), false, Some(size), None, false)
    }

    #[test]
    fn display_text_is_precomputed() {
        let entry = file_entry("Report.PDF", 2048);
        assert_eq!(entry.name_lower(), "report.pdf");
        assert_eq!(entry.kind_text(), "PDF");
        assert_eq!(entry.size_text(), "2.0 KB");
        assert_eq!(dir_entry("x").kind_text(), "Folder");
        assert_eq!(file_entry("Makefile", 0).kind_text(), "File");
    }

    #[test]
    fn set_size_updates_text() {
        let mut entry = dir_entry("folder");
        assert_eq!(entry.size_text(), "");
        entry.set_size(1024);
        assert_eq!(entry.size(), Some(1024));
        assert_eq!(entry.size_text(), "1.0 KB");
    }

    #[test]
    fn lists_files_and_folders() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::create_dir(temp.path().join("sub")).expect("create sub dir");
        fs::write(temp.path().join("a.txt"), b"hello").expect("write file");

        let mut entries = list_directory(temp.path()).expect("list temp dir");
        entries.sort_by(|a, b| a.name().cmp(b.name()));

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name(), "a.txt");
        assert_eq!(entries[0].size(), Some(5));
        assert!(entries[0].modified().is_some());
        assert!(entries[1].is_dir());
        assert_eq!(entries[1].size(), None);
    }

    #[test]
    fn missing_directory_is_an_error() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let result = list_directory(&temp.path().join("nope"));
        assert!(matches!(result, Err(FsError::Io { .. })));
    }

    #[cfg(not(windows))]
    #[test]
    fn dotfiles_are_hidden_on_unix() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::write(temp.path().join(".secret"), b"").expect("write file");
        let entries = list_directory(temp.path()).expect("list temp dir");
        assert!(entries[0].is_hidden());
    }
}
