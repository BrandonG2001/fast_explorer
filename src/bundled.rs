//! Locating the native libraries the app ships beside its executable
//! (the Everything SDK DLL and PDFium).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Where a bundled library is: next to the executable (as release packages place it),
/// or, in debug builds only, in the repository's `vendor/<vendor_folder>` folder so
/// development runs and tests find it too.
///
/// # Arguments
///
/// * `file_name` - The library's file name, e.g. `Everything64.dll`.
/// * `vendor_folder` - Its folder under `vendor/`, e.g. `everything`.
///
/// # Returns
///
/// The first of those paths that exists, or `None` when the library is not available.
pub fn library_path(file_name: impl AsRef<OsStr>, vendor_folder: &str) -> Option<PathBuf> {
    let file_name = file_name.as_ref();
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(file_name)));
    let vendored = cfg!(debug_assertions).then(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("vendor")
            .join(vendor_folder)
            .join(file_name)
    });
    beside_exe
        .into_iter()
        .chain(vendored)
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_libraries_are_none() {
        assert_eq!(library_path("definitely-not-shipped.dll", "nothing"), None);
    }

    #[cfg(windows)]
    #[test]
    fn vendored_everything_dll_is_found_in_debug_builds() {
        let path = library_path("Everything64.dll", "everything").expect("vendored DLL");
        assert!(path.ends_with("vendor/everything/Everything64.dll"));
    }
}
