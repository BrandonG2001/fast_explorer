//! Human-readable formatting for sizes, timestamps and path labels.

use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, Local};

/// Unit suffixes for binary (1024-based) sizes, as shown by Windows Explorer and Opus.
const SIZE_UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];

/// Format a byte count with a binary unit, e.g. `1536` -> `"1.5 KB"`.
///
/// # Arguments
///
/// * `bytes` - Size in bytes.
///
/// # Returns
///
/// Bytes below 1 KiB are shown exactly (`"512 B"`); larger values get one decimal.
///
/// # Examples
///
/// ```
/// use fast_explorer::format::format_size;
/// assert_eq!(format_size(1536), "1.5 KB");
/// ```
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // `as f64` is an explicit numeric cast; Rust never converts numbers implicitly.
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < SIZE_UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", SIZE_UNITS[unit])
}

/// Format a file timestamp in the local time zone as `YYYY-MM-DD HH:MM`.
///
/// # Arguments
///
/// * `time` - Timestamp from file metadata.
///
/// # Returns
///
/// The formatted local date and time.
pub fn format_time(time: SystemTime) -> String {
    DateTime::<Local>::from(time)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// Short label for a path: its final component, or the whole path for roots
/// such as `C:\` or `/` (which have no file name).
///
/// # Arguments
///
/// * `path` - The path to label.
///
/// # Returns
///
/// The display label (lossy UTF-8).
pub fn path_label(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_sizes_are_exact_bytes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
    }

    #[test]
    fn larger_sizes_use_binary_units() {
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(3 * 1024_u64.pow(3)), "3.0 GB");
        assert_eq!(format_size(u64::MAX), "16.0 EB");
    }

    #[test]
    fn path_label_uses_last_component_or_root() {
        assert_eq!(path_label(Path::new("some/dir/file.txt")), "file.txt");
        let root = std::env::temp_dir()
            .ancestors()
            .last()
            .map(Path::to_path_buf)
            .expect("every absolute path has a root");
        assert_eq!(path_label(&root), root.display().to_string());
    }

    #[test]
    fn time_has_expected_shape() {
        let text = format_time(SystemTime::UNIX_EPOCH);
        assert_eq!(text.len(), "1970-01-01 00:00".len());
        assert_eq!(&text[4..5], "-");
    }
}
