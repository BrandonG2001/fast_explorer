//! Zip archives browsed as read-only folders.
//!
//! A path such as `C:\photos\trip.zip\day1` names the folder `day1` inside
//! `trip.zip`; [`locate`] splits it into the archive file and the folder inside.
//! Listing reads only the archive's central directory (the table of contents zip
//! keeps at the end of the file), never the compressed data, so even huge archives
//! open at once. Extraction decompresses members on several threads, each reading
//! the one open file at its own position.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use chrono::{Local, NaiveDate};
use zip::ZipArchive;
use zip::result::ZipError;

use crate::entry::FileEntry;
use crate::error::{FsError, FsResult};

/// How much of the archive each reader buffers. The central directory is read in
/// many tiny pieces, so buffering turns thousands of system calls into a few.
const READ_BUFFER: usize = 64 * 1024;

/// How much decompressed data is gathered before each write to disk.
const WRITE_BUFFER: usize = 256 * 1024;

/// A place inside an archive: the archive file and a folder or item within it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivePath {
    archive: PathBuf,
    /// The inner path with `/` separators, as zip stores names; empty for the root.
    inner: String,
}

impl ArchivePath {
    /// The archive file on disk.
    pub fn archive(&self) -> &Path {
        &self.archive
    }

    /// The path inside the archive, `/`-separated; empty for the archive's root.
    pub fn inner(&self) -> &str {
        &self.inner
    }
}

/// Whether `path` names a kind of archive that can be browsed (by its extension).
///
/// # Arguments
///
/// * `path` - A file path or name.
pub fn is_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// Whether a lister can show `path`: a folder on disk, an archive, or a folder
/// inside one.
///
/// # Arguments
///
/// * `path` - The place to check.
pub fn is_browsable(path: &Path) -> bool {
    path.is_dir() || locate(path).is_some()
}

/// Split a path that leads into an archive into the archive and the inner path.
///
/// Only ancestors named like archives are checked on disk, so for ordinary paths
/// this costs no system calls. A real folder named `x.zip` is not an archive.
///
/// # Arguments
///
/// * `path` - Any path, such as a tab's folder or an item to copy.
///
/// # Returns
///
/// The archive and inner path, or `None` when `path` is not inside an archive.
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
/// use fast_explorer::archive::locate;
///
/// let place = locate(Path::new("photos/trip.zip/day1/a.jpg")).expect("inside");
/// assert_eq!(place.archive(), Path::new("photos/trip.zip"));
/// assert_eq!(place.inner(), "day1/a.jpg");
/// ```
pub fn locate(path: &Path) -> Option<ArchivePath> {
    // `ancestors()` yields the path itself first, then each parent.
    let archive = path
        .ancestors()
        .filter(|ancestor| is_archive(ancestor))
        .find(|ancestor| ancestor.is_file())?;
    let inner = path.strip_prefix(archive).ok()?;
    let mut name = String::new();
    for component in inner.components() {
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(&component.as_os_str().to_string_lossy());
    }
    Some(ArchivePath {
        archive: archive.to_path_buf(),
        inner: name,
    })
}

/// List the files and folders directly inside a folder of an archive.
///
/// Folders a zip only implies (by holding `a/b.txt` without an `a/` entry) are
/// listed too, and every folder's size is the total of the files under it.
///
/// # Arguments
///
/// * `place` - The archive and the folder inside it.
///
/// # Returns
///
/// The entries, in no particular order.
///
/// # Errors
///
/// Returns `FsError::Archive` if the archive cannot be opened or read.
pub fn list(place: &ArchivePath) -> FsResult<Vec<FileEntry>> {
    let archive = Archive::open(&place.archive)?;
    let prefix = folder_prefix(&place.inner);
    let mut entries = Vec::new();
    // Folder name -> (total size of the files under it, its own modified time).
    let mut folders: HashMap<String, (u64, Option<SystemTime>)> = HashMap::new();
    for index in 0..archive.zip.len() {
        let member = archive.zip.by_index_data(index).map_err(archive.error())?;
        let name = member.name().map_err(archive.error())?;
        let Some(rest) = name.strip_prefix(prefix.as_str()) else {
            continue;
        };
        match rest.split_once('/') {
            None if is_plain_name(rest) => entries.push(FileEntry::from_archive(
                rest,
                false,
                member.size(),
                member.last_modified().and_then(to_system_time),
            )),
            Some((child, below)) if is_plain_name(child) => {
                // Look up before inserting, so the name is copied only once per folder
                // rather than once per file under it.
                if !folders.contains_key(child) {
                    folders.insert(child.to_owned(), (0, None));
                }
                let folder = folders.get_mut(child).expect("inserted above");
                if below.is_empty() {
                    // The folder's own entry, `child/`: it carries the folder's date.
                    folder.1 = member.last_modified().and_then(to_system_time);
                } else if !member.is_dir() {
                    folder.0 += member.size();
                }
            }
            // `.`, `..`, empty names (from `a//b`) and absolute paths are skipped.
            None | Some(_) => {}
        }
    }
    entries.extend(
        folders
            .into_iter()
            .map(|(name, (size, modified))| FileEntry::from_archive(&name, true, size, modified)),
    );
    Ok(entries)
}

/// One file or folder to create when extracting an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The file's index in the archive; `None` for folders, which hold no data.
    index: Option<usize>,
    relative: PathBuf,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

impl Member {
    /// The member's path relative to the extracted item (empty for the item itself).
    pub fn relative(&self) -> &Path {
        &self.relative
    }

    /// Whether this member is a folder.
    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    /// The uncompressed size in bytes (zero for folders).
    pub fn size(&self) -> u64 {
        self.size
    }
}

/// An open archive, cheap to clone so several threads can extract from it at once.
#[derive(Debug, Clone)]
pub struct Archive {
    zip: ZipArchive<SharedFile>,
    path: PathBuf,
}

impl Archive {
    /// Open an archive and read its central directory.
    ///
    /// # Arguments
    ///
    /// * `path` - The archive file.
    ///
    /// # Errors
    ///
    /// Returns `FsError::Archive` if the file cannot be opened or is not a zip.
    pub fn open(path: &Path) -> FsResult<Self> {
        let error = |source| FsError::Archive {
            path: path.to_path_buf(),
            source,
        };
        let file = File::open(path).map_err(|source| error(ZipError::Io(source)))?;
        let reader = SharedFile::new(file).map_err(|source| error(ZipError::Io(source)))?;
        Ok(Self {
            zip: ZipArchive::new(reader).map_err(error)?,
            path: path.to_path_buf(),
        })
    }

    /// A closure wrapping a zip error with this archive's path, for `map_err`.
    fn error(&self) -> impl Fn(ZipError) -> FsError + '_ {
        |source| FsError::Archive {
            path: self.path.clone(),
            source,
        }
    }

    /// Everything to create when extracting `item`: the file itself, or the folder
    /// with all the files and folders under it. Folders come before their contents.
    ///
    /// # Arguments
    ///
    /// * `item` - The item's `/`-separated path inside the archive.
    ///
    /// # Returns
    ///
    /// The members, with paths relative to the item.
    ///
    /// # Errors
    ///
    /// Returns `FsError::Archive` if the archive cannot be read, or
    /// `FsError::UnsafeArchiveName` if a name under the item would escape the
    /// folder it is extracted to (such as `a/../../evil`).
    pub fn members(&self, item: &str) -> FsResult<Vec<Member>> {
        let prefix = folder_prefix(item);
        let mut members = Vec::new();
        // Every folder to create, so each is listed once however many entries
        // (its own `a/` entry, or files under it) mention it.
        let mut folders: HashSet<PathBuf> = HashSet::new();
        for index in 0..self.zip.len() {
            let entry = self.zip.by_index_data(index).map_err(self.error())?;
            let name = entry.name().map_err(self.error())?;
            let rest = if *name == *item {
                ""
            } else if let Some(rest) = name.strip_prefix(prefix.as_str()) {
                rest
            } else {
                continue;
            };
            let relative = safe_relative(rest).ok_or_else(|| {
                FsError::UnsafeArchiveName(format!("{}: {name}", self.path.display()))
            })?;
            // A folder needs itself created; a file needs the folders above it.
            // Walking up stops at the first folder already known, because its own
            // parents were added along with it.
            let skip = usize::from(!entry.is_dir());
            for folder in relative.ancestors().skip(skip) {
                if !folders.insert(folder.to_path_buf()) {
                    break;
                }
                members.push(Member {
                    index: None,
                    relative: folder.to_path_buf(),
                    is_dir: true,
                    size: 0,
                    modified: None,
                });
            }
            if !entry.is_dir() {
                members.push(Member {
                    index: Some(index),
                    relative,
                    is_dir: false,
                    size: entry.size(),
                    modified: entry.last_modified().and_then(to_system_time),
                });
            }
        }
        // Shorter paths first puts every folder before what it contains.
        members.sort_by_key(|member| member.relative.components().count());
        Ok(members)
    }

    /// Decompress one file member to `target`, keeping its modified time.
    ///
    /// # Arguments
    ///
    /// * `member` - A file member from [`Self::members`].
    /// * `target` - Where to write it; its folder must exist.
    ///
    /// # Returns
    ///
    /// The number of bytes written.
    ///
    /// # Errors
    ///
    /// Returns `FsError::Archive` if the member cannot be decompressed (for example
    /// an encrypted or unsupported entry), or `FsError::Io` if writing fails.
    pub fn extract(&mut self, member: &Member, target: &Path) -> FsResult<u64> {
        let Some(index) = member.index else {
            return Ok(0);
        };
        let path = self.path.clone();
        let mut reader = self
            .zip
            .by_index(index)
            .map_err(|source| FsError::Archive { path, source })?;
        let file = File::create(target).map_err(FsError::io("create", target))?;
        let mut output = BufWriter::with_capacity(WRITE_BUFFER, file);
        let bytes = io::copy(&mut reader, &mut output).map_err(FsError::io("extract", target))?;
        let file = output
            .into_inner()
            .map_err(|error| FsError::io("write", target)(error.into_error()))?;
        if let Some(modified) = member.modified {
            // Best effort: a file system that cannot store the time keeps the file.
            let _ = file.set_modified(modified);
        }
        Ok(bytes)
    }
}

/// Read the start of a file inside an archive into memory, for previews and
/// thumbnails.
///
/// The archive most recently read this way stays open (until it changes on disk),
/// so a grid of thumbnails reads its table of contents once rather than per tile.
///
/// # Arguments
///
/// * `place` - The file inside the archive.
/// * `limit` - The most bytes to read; a larger file is cut off there.
///
/// # Returns
///
/// The bytes read and the file's full (uncompressed) size, or `None` when `place`
/// is not a file in the archive (a folder, or nothing at all).
///
/// # Errors
///
/// Returns `FsError::Archive` if the archive cannot be read or the file cannot be
/// decompressed (for example an encrypted one).
pub fn read_file(place: &ArchivePath, limit: u64) -> FsResult<Option<(Vec<u8>, u64)>> {
    let mut archive = open_recent(&place.archive)?;
    let Some(index) = archive.zip.index_for_name(&place.inner) else {
        return Ok(None);
    };
    let error = |source| FsError::Archive {
        path: place.archive.clone(),
        source,
    };
    let mut file = archive.zip.by_index(index).map_err(error)?;
    if file.is_dir() {
        return Ok(None);
    }
    let size = file.size();
    // The size comes from the archive, so it is only a hint for the allocation:
    // `take` still stops at `limit` whatever the data really holds.
    let capacity = usize::try_from(size.min(limit)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    file.by_ref()
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|source| error(ZipError::Io(source)))?;
    Ok(Some((bytes, size)))
}

/// The archive [`read_file`] used last, with its modified time when opened.
type RecentArchive = Option<(PathBuf, Option<SystemTime>, Archive)>;

/// Shared by the preview and thumbnail threads; cloning an [`Archive`] out of it
/// is cheap, so the lock is held only for a moment.
static RECENT: Mutex<RecentArchive> = Mutex::new(None);

/// The archive at `path`: the one opened last if the file has not changed since,
/// otherwise freshly opened (and remembered in its place).
fn open_recent(path: &Path) -> FsResult<Archive> {
    let modified = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok();
    // A panic elsewhere while holding the lock leaves usable data: recover it.
    let lock = || RECENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((recent_path, recent_modified, archive)) = &*lock()
        && recent_path == path
        && *recent_modified == modified
    {
        return Ok(archive.clone());
    }
    let archive = Archive::open(path)?;
    *lock() = Some((path.to_path_buf(), modified, archive.clone()));
    Ok(archive)
}

/// A private temporary folder for files opened from archives (so other programs
/// can read them). It is removed when dropped, as far as possible: files another
/// program still holds open may stay until the system cleans its temp folder.
#[derive(Debug)]
pub struct ExtractedFiles {
    root: PathBuf,
    /// Numbers each extraction's own subfolder, so same-named files never collide.
    next: AtomicU64,
}

impl ExtractedFiles {
    /// A folder under the system's temp folder, unique to this process.
    pub fn new() -> Self {
        Self::at(std::env::temp_dir().join(format!("fast_explorer-{}", std::process::id())))
    }

    /// Use `root` as the folder (created on first extraction).
    fn at(root: PathBuf) -> Self {
        Self {
            root,
            next: AtomicU64::new(0),
        }
    }

    /// Extract one file from an archive into a fresh subfolder.
    ///
    /// # Arguments
    ///
    /// * `place` - The file inside the archive.
    ///
    /// # Returns
    ///
    /// The extracted file's path, under its own name.
    ///
    /// # Errors
    ///
    /// Returns `FsError::Archive` if the archive cannot be read or `place` is not a
    /// file in it, or `FsError::Io` if writing fails.
    pub fn extract(&self, place: &ArchivePath) -> FsResult<PathBuf> {
        let mut archive = Archive::open(place.archive())?;
        let member = archive
            .members(place.inner())?
            .into_iter()
            .find(|member| !member.is_dir() && member.relative.as_os_str().is_empty())
            .ok_or_else(|| FsError::Archive {
                path: place.archive().to_path_buf(),
                source: ZipError::FileNotFound,
            })?;
        let folder = self
            .root
            .join(self.next.fetch_add(1, Ordering::Relaxed).to_string());
        fs::create_dir_all(&folder).map_err(FsError::io("create folder", &folder))?;
        let name = place.inner().rsplit('/').next().unwrap_or_default();
        let target = folder.join(name);
        archive.extract(&member, &target)?;
        Ok(target)
    }
}

impl Default for ExtractedFiles {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ExtractedFiles {
    fn drop(&mut self) {
        // Best effort: a missing folder (nothing was opened) or a locked file is fine.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// `inner` as the prefix every name inside that folder starts with: `a/b/`, or
/// nothing for the root.
fn folder_prefix(inner: &str) -> String {
    if inner.is_empty() {
        String::new()
    } else {
        format!("{inner}/")
    }
}

/// Whether `name` is an ordinary single file or folder name.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['\\', ':'])
}

/// Turn a zip name (relative to an item) into a path that cannot leave the folder
/// it is extracted into, or `None` if it would.
fn safe_relative(name: &str) -> Option<PathBuf> {
    name.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(|part| is_plain_name(part).then_some(part))
        .collect()
}

/// Convert a zip timestamp (local time, two-second resolution) to a `SystemTime`.
fn to_system_time(time: zip::DateTime) -> Option<SystemTime> {
    NaiveDate::from_ymd_opt(time.year().into(), time.month().into(), time.day().into())?
        .and_hms_opt(
            time.hour().into(),
            time.minute().into(),
            time.second().into(),
        )?
        .and_local_timezone(Local)
        .earliest()
        .map(SystemTime::from)
}

/// A buffered reader over a shared file handle. Clones share the handle but keep
/// their own position and buffer, reading with positioned reads (`pread` on Unix,
/// `ReadFile` with an offset on Windows) so they never disturb each other.
#[derive(Debug)]
struct SharedFile {
    file: Arc<File>,
    len: u64,
    position: u64,
    buffer: Box<[u8]>,
    /// File offset of `buffer[0]`.
    buffer_start: u64,
    /// How many bytes of `buffer` are valid.
    buffered: usize,
}

impl SharedFile {
    fn new(file: File) -> io::Result<Self> {
        Ok(Self {
            len: file.metadata()?.len(),
            file: Arc::new(file),
            position: 0,
            buffer: vec![0; READ_BUFFER].into_boxed_slice(),
            buffer_start: 0,
            buffered: 0,
        })
    }
}

impl Clone for SharedFile {
    /// A new reader over the same file, starting with an empty buffer.
    fn clone(&self) -> Self {
        Self {
            file: Arc::clone(&self.file),
            len: self.len,
            position: self.position,
            buffer: vec![0; READ_BUFFER].into_boxed_slice(),
            buffer_start: 0,
            buffered: 0,
        }
    }
}

impl Read for SharedFile {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let in_buffer = self
            .position
            .checked_sub(self.buffer_start)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|&offset| offset < self.buffered);
        let offset = match in_buffer {
            Some(offset) => offset,
            // Large reads skip the buffer: copying through it would only cost time.
            None if output.len() >= self.buffer.len() => {
                let read = read_at(&self.file, output, self.position)?;
                self.position += read as u64;
                return Ok(read);
            }
            None => {
                self.buffered = read_at(&self.file, &mut self.buffer, self.position)?;
                self.buffer_start = self.position;
                if self.buffered == 0 {
                    return Ok(0);
                }
                0
            }
        };
        let available = &self.buffer[offset..self.buffered];
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for SharedFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        self.position = position.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start of the file",
            )
        })?;
        Ok(self.position)
    }
}

/// Read at `offset` without moving any shared file position.
#[cfg(unix)]
fn read_at(file: &File, output: &mut [u8], offset: u64) -> io::Result<usize> {
    // Trait import: adds Unix's positioned `read_at` to `File`.
    use std::os::unix::fs::FileExt;
    file.read_at(output, offset)
}

/// Read at `offset`; each clone tracks its own position, so the handle's own
/// position (which `seek_read` moves) is never relied on.
#[cfg(windows)]
fn read_at(file: &File, output: &mut [u8], offset: u64) -> io::Result<usize> {
    // Trait import: adds Windows' positioned `seek_read` to `File`.
    use std::os::windows::fs::FileExt;
    file.seek_read(output, offset)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::io::Write;

    use zip::write::SimpleFileOptions;

    use super::*;

    /// Test helper: write a zip at `path` holding `files` (name, contents); names
    /// ending in `/` become folder entries.
    pub(crate) fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut writer = zip::ZipWriter::new(File::create(path).expect("create zip"));
        let options = SimpleFileOptions::default();
        for (name, contents) in files {
            if let Some(folder) = name.strip_suffix('/') {
                writer.add_directory(folder, options).expect("add folder");
            } else {
                writer.start_file(*name, options).expect("start file");
                writer.write_all(contents).expect("write file");
            }
        }
        writer.finish().expect("finish zip");
    }

    fn sample() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("sample.zip");
        write_zip(
            &path,
            &[
                ("readme.txt", b"hello"),
                ("docs/", b""),
                ("docs/a.txt", b"aaaa"),
                ("docs/deep/b.txt", b"bb"),
                ("implied/c.txt", b"c"),
            ],
        );
        (temp, path)
    }

    fn names(entries: &[FileEntry]) -> Vec<(String, bool, Option<u64>)> {
        let mut names: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name().to_owned(), entry.is_dir(), entry.size()))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn paths_inside_archives_are_located() {
        let (temp, path) = sample();
        let place = locate(&path.join("docs").join("deep")).expect("inside the archive");
        assert_eq!(place.archive(), path);
        assert_eq!(place.inner(), "docs/deep");
        assert_eq!(locate(&path).expect("the archive itself").inner(), "");
        assert_eq!(locate(temp.path()), None);
        // A real folder named like an archive is just a folder.
        let folder = temp.path().join("folder.zip");
        fs::create_dir(&folder).expect("create folder");
        assert_eq!(locate(&folder.join("x")), None);
    }

    #[test]
    fn root_lists_files_and_explicit_and_implied_folders() {
        let (_temp, path) = sample();
        let entries = list(&locate(&path).expect("archive")).expect("list root");
        assert_eq!(
            names(&entries),
            [
                ("docs".to_owned(), true, Some(6)),
                ("implied".to_owned(), true, Some(1)),
                ("readme.txt".to_owned(), false, Some(5)),
            ]
        );
    }

    #[test]
    fn subfolders_list_only_their_children() {
        let (_temp, path) = sample();
        let entries = list(&locate(&path.join("docs")).expect("archive")).expect("list docs");
        assert_eq!(
            names(&entries),
            [
                ("a.txt".to_owned(), false, Some(4)),
                ("deep".to_owned(), true, Some(2)),
            ]
        );
    }

    #[test]
    fn members_of_a_folder_come_folders_first() {
        let (_temp, path) = sample();
        let archive = Archive::open(&path).expect("open");
        let members = archive.members("docs").expect("members");
        let relatives: Vec<_> = members.iter().map(|m| (m.relative(), m.is_dir())).collect();
        assert_eq!(
            relatives,
            [
                (Path::new(""), true),
                (Path::new("a.txt"), false),
                (Path::new("deep"), true),
                (Path::new("deep/b.txt"), false),
            ]
        );
        // An implied folder still yields a folder to create for it.
        let implied = archive.members("implied").expect("members");
        assert_eq!(implied[0].relative(), Path::new(""));
        assert!(implied[0].is_dir());
    }

    #[test]
    fn extracting_writes_contents() {
        let (temp, path) = sample();
        let mut archive = Archive::open(&path).expect("open");
        let members = archive.members("readme.txt").expect("members");
        assert_eq!(members.len(), 1);
        let target = temp.path().join("out.txt");
        assert_eq!(archive.extract(&members[0], &target).expect("extract"), 5);
        assert_eq!(fs::read(&target).expect("read"), b"hello");
    }

    #[test]
    fn opened_files_are_extracted_apart_and_cleaned_up() {
        let (temp, path) = sample();
        let root = temp.path().join("opened");
        let extracted = ExtractedFiles::at(root.clone());
        let first = extracted
            .extract(&locate(&path.join("docs").join("a.txt")).expect("inside"))
            .expect("extract");
        let second = extracted
            .extract(&locate(&path.join("docs").join("a.txt")).expect("inside"))
            .expect("extract again");
        assert_ne!(first, second);
        assert_eq!(first.file_name(), Some(std::ffi::OsStr::new("a.txt")));
        assert_eq!(fs::read(&second).expect("read"), b"aaaa");
        // A folder is not a file to open.
        assert!(
            extracted
                .extract(&locate(&path.join("docs")).expect("inside"))
                .is_err()
        );
        drop(extracted);
        assert!(!root.exists());
    }

    #[test]
    fn files_are_read_into_memory_up_to_a_limit() {
        let (_temp, path) = sample();
        let inside = |name: &str| locate(&path.join(name)).expect("inside");
        let (bytes, size) = read_file(&inside("readme.txt"), 100)
            .expect("read")
            .expect("a file");
        assert_eq!((bytes.as_slice(), size), (b"hello".as_slice(), 5));
        let (bytes, size) = read_file(&inside("readme.txt"), 2)
            .expect("read")
            .expect("a file");
        assert_eq!((bytes.as_slice(), size), (b"he".as_slice(), 5));
        // Folders (explicit or implied) and missing names are not files.
        assert_eq!(read_file(&inside("docs"), 100).expect("read"), None);
        assert_eq!(read_file(&inside("implied"), 100).expect("read"), None);
        assert_eq!(read_file(&inside("missing.txt"), 100).expect("read"), None);
    }

    #[test]
    fn a_changed_archive_is_read_afresh() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("changing.zip");
        write_zip(&path, &[("a.txt", b"old")]);
        let place = locate(&path.join("a.txt")).expect("inside");
        let read = || read_file(&place, 100).expect("read").expect("a file").0;
        assert_eq!(read(), b"old");
        write_zip(&path, &[("a.txt", b"new contents")]);
        // Make sure the modified time differs even on coarse-grained file systems.
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(later))
            .expect("touch");
        assert_eq!(read(), b"new contents");
    }

    #[test]
    fn names_escaping_the_target_are_refused() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("evil.zip");
        write_zip(&path, &[("docs/../../evil.txt", b"x")]);
        let archive = Archive::open(&path).expect("open");
        assert!(matches!(
            archive.members("docs"),
            Err(FsError::UnsafeArchiveName(_))
        ));
        // Listing never shows such a name as an entry of its own.
        let entries = list(&locate(&path.join("docs")).expect("archive")).expect("list");
        assert!(entries.is_empty());
    }

    #[test]
    fn shared_readers_keep_their_own_positions() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("data.bin");
        let data: Vec<u8> = (0..=255).cycle().take(3 * READ_BUFFER).collect();
        fs::write(&path, &data).expect("write");
        let mut first = SharedFile::new(File::open(&path).expect("open")).expect("reader");
        let mut second = first.clone();
        second.seek(SeekFrom::End(-10)).expect("seek");
        let mut small = [0; 3];
        first.read_exact(&mut small).expect("read");
        assert_eq!(small, [0, 1, 2]);
        let mut tail = Vec::new();
        second.read_to_end(&mut tail).expect("read");
        assert_eq!(tail, data[data.len() - 10..]);
        let mut rest = Vec::new();
        first.read_to_end(&mut rest).expect("read");
        assert_eq!(rest, data[3..]);
    }
}
