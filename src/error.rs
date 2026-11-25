//! Error types shared by the file-system layer.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

/// Every failure the file-system layer can report.
///
/// `thiserror` generates the `Display` and `std::error::Error` impls from the
/// `#[error(...)]` attributes, much like a Python exception's `__str__`.
#[derive(Debug, Error)]
pub enum FsError {
    /// A low-level I/O call failed; `action` names what we were doing.
    #[error("{action} failed for '{path}': {source}")]
    Io {
        /// Short description such as "read directory" or "copy".
        action: &'static str,
        /// The path the operation was acting on.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: io::Error,
    },

    /// The target of a rename or new folder already exists.
    #[error("'{0}' already exists")]
    AlreadyExists(PathBuf),

    /// A file name was empty, `.`/`..`, or contained a path separator.
    #[error("'{0}' is not a valid file name")]
    InvalidName(String),

    /// A folder was about to be copied or moved into itself.
    #[error("cannot copy or move '{0}' into itself")]
    IntoItself(PathBuf),

    /// Windows refused to create a symbolic link without the needed privilege.
    #[error("cannot create link '{0}': Windows needs Developer Mode or admin rights for links")]
    SymlinkPrivilege(PathBuf),

    /// An archive could not be opened, read or decompressed.
    #[error("cannot read archive '{path}': {source}")]
    Archive {
        /// The archive file.
        path: PathBuf,
        /// What the zip reader reported.
        #[source]
        source: zip::result::ZipError,
    },

    /// A change was asked of something inside an archive, which is browsed read-only.
    #[error("'{0}' is inside an archive, which is read-only")]
    ReadOnlyArchive(PathBuf),

    /// An archive member's name would land outside the folder it is extracted to.
    #[error("unsafe name in archive {0}")]
    UnsafeArchiveName(String),

    /// Moving items to the recycle bin / trash failed.
    #[error("move to trash failed: {0}")]
    Trash(#[from] trash::Error),
}

impl FsError {
    /// Build a closure that wraps an `io::Error` with context.
    ///
    /// Intended for `map_err`, e.g. `fs::read_dir(p).map_err(FsError::io("read directory", p))`.
    ///
    /// # Arguments
    ///
    /// * `action` - What was being attempted.
    /// * `path` - The path involved.
    ///
    /// # Returns
    ///
    /// A closure converting `io::Error` into `FsError::Io`.
    pub fn io(action: &'static str, path: &std::path::Path) -> impl FnOnce(io::Error) -> Self {
        // `to_path_buf` copies the borrowed path so the error can own it.
        let path = path.to_path_buf();
        move |source| Self::Io {
            action,
            path,
            source,
        }
    }
}

/// Convenience alias: `Result<T>` means `Result<T, FsError>` in this crate.
pub type FsResult<T> = Result<T, FsError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_helper_keeps_context_in_message() {
        let path = PathBuf::from("some/dir");
        let error = FsError::io("read directory", &path)(io::Error::other("boom"));
        let message = error.to_string();
        assert!(message.contains("read directory"));
        assert!(message.contains("some/dir"));
        assert!(message.contains("boom"));
    }
}
