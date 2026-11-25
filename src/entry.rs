//! Directory entries and fast, parallel directory listing.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry, Metadata};
use std::path::Path;
use std::sync::OnceLock;
use std::time::SystemTime;

use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::error::{FsError, FsResult};
use crate::format::{format_size, format_time};

/// Whether an entry is a symbolic link, and what it points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkKind {
    /// An ordinary file or folder.
    #[default]
    NotLink,
    /// A link to a file.
    File,
    /// A link to a folder.
    Folder,
    /// A link whose target does not exist.
    Broken,
}

/// The raw facts about an entry, gathered from the file system.
#[derive(Debug, Default)]
struct Facts {
    is_dir: bool,
    size: Option<u64>,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    hidden: bool,
    link: LinkKind,
    attribute_bits: u32,
}

/// One row of a directory listing.
///
/// Cheap display strings are formatted once when the listing loads (in parallel).
/// Dates are costly to format (local time-zone conversion), so they are formatted
/// lazily, once per entry, the first time a row shows them: a 20,000-file folder
/// formats only the few dozen rows on screen. Either way the UI never re-formats or
/// allocates on later frames. `Box<str>` is an immutable, heap-allocated string one
/// machine word smaller than `String`; `OnceLock` is a cell filled at most once.
#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    os_name: OsString,
    name: Box<str>,
    name_lower: Box<str>,
    kind_text: Box<str>,
    size: Option<u64>,
    size_text: Box<str>,
    modified: Option<SystemTime>,
    modified_text: OnceLock<Box<str>>,
    created: Option<SystemTime>,
    created_text: OnceLock<Box<str>>,
    attribute_bits: u32,
    attributes_text: OnceLock<Box<str>>,
    link: LinkKind,
    is_dir: bool,
    hidden: bool,
    selected: bool,
}

impl FileEntry {
    /// Build an entry from raw facts, pre-computing all display text.
    fn new(os_name: OsString, facts: Facts) -> Self {
        let name: Box<str> = os_name.to_string_lossy().into();
        let kind_text: Box<str> = match (facts.link, facts.is_dir) {
            (LinkKind::File, _) => "Link".into(),
            (LinkKind::Folder, _) => "Folder link".into(),
            (LinkKind::Broken, _) => "Broken link".into(),
            (LinkKind::NotLink, true) => "Folder".into(),
            (LinkKind::NotLink, false) => Path::new(&*name).extension().map_or_else(
                || "File".into(),
                |ext| ext.to_string_lossy().to_uppercase().into(),
            ),
        };
        Self {
            name_lower: name.to_lowercase().into(),
            size_text: facts.size.map(format_size).unwrap_or_default().into(),
            modified_text: OnceLock::new(),
            created_text: OnceLock::new(),
            attribute_bits: facts.attribute_bits,
            attributes_text: OnceLock::new(),
            os_name,
            name,
            kind_text,
            size: facts.size,
            modified: facts.modified,
            created: facts.created,
            link: facts.link,
            is_dir: facts.is_dir,
            hidden: facts.hidden,
            selected: false,
        }
    }

    /// Build an entry for a file or folder inside an archive.
    ///
    /// # Arguments
    ///
    /// * `name` - The member's name within its folder.
    /// * `is_dir` - Whether it is a folder.
    /// * `size` - Its size, or for a folder the total of the files under it.
    /// * `modified` - Its modified time, if the archive records one.
    pub(crate) fn from_archive(
        name: &str,
        is_dir: bool,
        size: u64,
        modified: Option<SystemTime>,
    ) -> Self {
        let os_name = OsString::from(name);
        let facts = Facts {
            is_dir,
            size: Some(size),
            modified,
            hidden: is_hidden(&os_name, None),
            ..Facts::default()
        };
        Self::new(os_name, facts)
    }

    /// Build an entry from a `read_dir` result. Symlinks are followed so a link to
    /// a folder behaves like a folder; a broken link is shown as such.
    fn from_dir_entry(dir_entry: &DirEntry) -> Self {
        let is_link = dir_entry
            .file_type()
            .is_ok_and(|file_type| file_type.is_symlink());
        // `.ok()` turns a `Result` into an `Option`, discarding the error.
        let metadata = if is_link {
            fs::metadata(dir_entry.path()).ok()
        } else {
            dir_entry.metadata().ok()
        };
        let is_dir = metadata.as_ref().is_some_and(Metadata::is_dir);
        let link = match (is_link, &metadata) {
            (false, _) => LinkKind::NotLink,
            (true, None) => LinkKind::Broken,
            (true, Some(_)) if is_dir => LinkKind::Folder,
            (true, Some(_)) => LinkKind::File,
        };
        let os_name = dir_entry.file_name();
        let facts = Facts {
            is_dir,
            size: metadata.as_ref().filter(|_| !is_dir).map(Metadata::len),
            modified: metadata.as_ref().and_then(|m| m.modified().ok()),
            created: metadata.as_ref().and_then(|m| m.created().ok()),
            hidden: is_hidden(&os_name, metadata.as_ref()),
            link,
            attribute_bits: metadata.as_ref().map_or(0, attribute_bits),
        };
        Self::new(os_name, facts)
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

    /// "Folder", the upper-cased extension, "File", or a link description.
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
        lazy_time_text(&self.modified_text, self.modified)
    }

    /// Creation time, if the OS and file system record one.
    pub fn created(&self) -> Option<SystemTime> {
        self.created
    }

    /// Pre-formatted creation time, empty when unknown.
    pub fn created_text(&self) -> &str {
        lazy_time_text(&self.created_text, self.created)
    }

    /// File attributes: letters such as "RHSA" on Windows, permissions such as
    /// "rwxr-xr-x" on Unix.
    pub fn attributes(&self) -> &str {
        // Formatted on first use, like the dates, to keep loading and cloning cheap.
        self.attributes_text
            .get_or_init(|| format_attributes(self.attribute_bits).into())
    }

    /// Whether (and how) the entry is a symbolic link.
    pub fn link(&self) -> LinkKind {
        self.link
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

/// Format `time` into `cell` on first use and return the text (empty when unknown).
fn lazy_time_text(cell: &OnceLock<Box<str>>, time: Option<SystemTime>) -> &str {
    cell.get_or_init(|| time.map(format_time).unwrap_or_default().into())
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

/// Raw Windows attribute bits (formatted later by `format_attributes`).
#[cfg(windows)]
fn attribute_bits(metadata: &Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes()
}

/// Windows attribute letters for raw attribute bits.
#[cfg(windows)]
fn format_attributes(attributes: u32) -> String {
    /// (attribute bit, letter) in the order Explorer shows them.
    const LETTERS: [(u32, char); 4] = [(0x1, 'R'), (0x2, 'H'), (0x4, 'S'), (0x20, 'A')];
    LETTERS
        .iter()
        .filter(|&&(bit, _)| attributes & bit != 0)
        .map(|&(_, letter)| letter)
        .collect()
}

/// The raw Unix mode bits (formatted later by `format_attributes`).
#[cfg(not(windows))]
fn attribute_bits(metadata: &Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode()
}

/// Unix permissions as `ls -l` shows them, for a raw mode.
#[cfg(not(windows))]
fn format_attributes(mode: u32) -> String {
    // Walk the nine permission bits from owner-read down to other-execute.
    (0..9)
        .rev()
        .map(|bit| {
            if mode & (1 << bit) == 0 {
                '-'
            } else {
                ['x', 'w', 'r'][bit % 3]
            }
        })
        .collect()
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
        let facts = Facts {
            is_dir: true,
            ..Facts::default()
        };
        FileEntry::new(name.into(), facts)
    }

    /// Test helper: a file entry with the given name and size.
    pub(crate) fn file_entry(name: &str, size: u64) -> FileEntry {
        let facts = Facts {
            size: Some(size),
            ..Facts::default()
        };
        FileEntry::new(name.into(), facts)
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
    fn listing_reports_attributes_and_created_time() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::write(temp.path().join("a.txt"), b"x").expect("write file");
        let entries = list_directory(temp.path()).expect("list temp dir");
        let entry = &entries[0];
        assert_eq!(entry.link(), LinkKind::NotLink);
        if cfg!(windows) {
            // New files are marked for archiving; Windows always records creation.
            assert!(entry.attributes().contains('A'), "{}", entry.attributes());
            assert!(!entry.created_text().is_empty());
        } else {
            assert_eq!(entry.attributes().len(), 9, "{}", entry.attributes());
            assert!(entry.attributes().starts_with("rw"));
        }
    }

    #[test]
    fn links_are_recognised() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::write(temp.path().join("target.txt"), b"x").expect("write target");
        fs::create_dir(temp.path().join("folder")).expect("create folder");
        #[cfg(unix)]
        let made = {
            use std::os::unix::fs::symlink;
            symlink("target.txt", temp.path().join("file_link")).is_ok()
                && symlink("folder", temp.path().join("folder_link")).is_ok()
                && symlink("missing", temp.path().join("broken_link")).is_ok()
        };
        #[cfg(windows)]
        let made = {
            use std::os::windows::fs::{symlink_dir, symlink_file};
            symlink_file("target.txt", temp.path().join("file_link")).is_ok()
                && symlink_dir("folder", temp.path().join("folder_link")).is_ok()
                && symlink_file("missing", temp.path().join("broken_link")).is_ok()
        };
        if !made {
            eprintln!("skipping: this machine cannot create symbolic links");
            return;
        }
        let entries = list_directory(temp.path()).expect("list temp dir");
        let find = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name() == name)
                .expect("entry listed")
        };
        assert_eq!(find("file_link").link(), LinkKind::File);
        assert_eq!(find("file_link").kind_text(), "Link");
        assert_eq!(find("folder_link").link(), LinkKind::Folder);
        assert!(
            find("folder_link").is_dir(),
            "folder links still open as folders"
        );
        assert_eq!(find("broken_link").kind_text(), "Broken link");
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
