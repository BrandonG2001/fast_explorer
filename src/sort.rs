//! Sorting of directory listings, including "natural" name ordering
//! (`file2` sorts before `file10`), as Directory Opus does by default.

use std::cmp::Ordering;

use rayon::slice::ParallelSliceMut;
use serde::{Deserialize, Serialize};

use crate::entry::FileEntry;

/// A lister column, which is also what a listing can be sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SortColumn {
    /// File name (natural, case-insensitive).
    #[default]
    Name,
    /// Size in bytes; folders without a calculated size sort first.
    Size,
    /// Type / extension.
    Kind,
    /// Last-modified time.
    Modified,
    /// Creation time.
    Created,
    /// File attributes (Windows) or permissions (Unix).
    Attributes,
}

impl SortColumn {
    /// Every column, in their default order.
    pub const ALL: [Self; 6] = [
        Self::Name,
        Self::Size,
        Self::Kind,
        Self::Modified,
        Self::Created,
        Self::Attributes,
    ];

    /// The columns shown by default.
    pub const DEFAULT_VISIBLE: [Self; 4] = [Self::Name, Self::Size, Self::Kind, Self::Modified];

    /// Header text.
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Size => "Size",
            Self::Kind => "Type",
            Self::Modified => "Modified",
            Self::Created => "Created",
            Self::Attributes => "Attributes",
        }
    }
}

/// Show `column` if hidden, hide it if shown. The Name column always stays.
///
/// # Arguments
///
/// * `columns` - The visible columns, in order.
/// * `column` - The column to toggle.
///
/// # Returns
///
/// The new list (hidden columns reappear at the end).
pub fn toggle_column(columns: &[SortColumn], column: SortColumn) -> Vec<SortColumn> {
    if column == SortColumn::Name {
        return columns.to_vec();
    }
    if columns.contains(&column) {
        columns
            .iter()
            .copied()
            .filter(|&shown| shown != column)
            .collect()
    } else {
        columns.iter().copied().chain([column]).collect()
    }
}

/// Move `column` one place left (`-1`) or right (`+1`), if there is room.
///
/// # Arguments
///
/// * `columns` - The visible columns, in order.
/// * `column` - The column to move.
/// * `step` - `-1` for left, `1` for right.
///
/// # Returns
///
/// The reordered list.
pub fn move_column(columns: &[SortColumn], column: SortColumn, step: isize) -> Vec<SortColumn> {
    let mut columns = columns.to_vec();
    if let Some(from) = columns.iter().position(|&shown| shown == column) {
        let to = from.saturating_add_signed(step).min(columns.len() - 1);
        columns.swap(from, to);
    }
    columns
}

/// A column plus a direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SortSpec {
    /// Column being sorted.
    pub column: SortColumn,
    /// `true` for descending order.
    pub descending: bool,
}

impl SortSpec {
    /// Return the spec produced by clicking a column header: clicking the active
    /// column flips direction, clicking another column sorts it ascending.
    ///
    /// # Arguments
    ///
    /// * `column` - The header that was clicked.
    ///
    /// # Returns
    ///
    /// The new sort specification.
    pub fn toggled(self, column: SortColumn) -> Self {
        Self {
            column,
            descending: self.column == column && !self.descending,
        }
    }
}

/// Compare two strings so embedded numbers compare by value.
///
/// Callers pass lower-cased names for case-insensitive ordering. Comparing UTF-8
/// bytes preserves Unicode code-point order, so non-ASCII names still sort sanely.
///
/// # Arguments
///
/// * `left` / `right` - The strings to compare.
///
/// # Returns
///
/// The ordering of `left` relative to `right`.
///
/// # Examples
///
/// ```
/// use fast_explorer::sort::natural_cmp;
/// assert_eq!(natural_cmp("file2", "file10"), std::cmp::Ordering::Less);
/// ```
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    // Work on byte slices: `&[u8]` lets us peel off prefixes cheaply without allocating.
    let (mut left, mut right) = (left.as_bytes(), right.as_bytes());
    loop {
        match (left.first(), right.first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let (left_digits, left_rest) = split_digits(left);
                let (right_digits, right_rest) = split_digits(right);
                let ordering = compare_digit_runs(left_digits, right_digits);
                if ordering != Ordering::Equal {
                    return ordering;
                }
                left = left_rest;
                right = right_rest;
            }
            (Some(a), Some(b)) => {
                if a != b {
                    return a.cmp(b);
                }
                left = &left[1..];
                right = &right[1..];
            }
        }
    }
}

/// Split a byte slice into its leading ASCII-digit run and the remainder.
fn split_digits(bytes: &[u8]) -> (&[u8], &[u8]) {
    let digit_count = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    bytes.split_at(digit_count)
}

/// Compare two digit runs numerically without parsing (so arbitrarily long numbers work).
/// Ties such as `01` vs `1` are broken by the shorter (fewer leading zeros) run first.
fn compare_digit_runs(left: &[u8], right: &[u8]) -> Ordering {
    let strip = |digits: &[u8]| -> usize { digits.iter().take_while(|&&d| d == b'0').count() };
    let left_value = &left[strip(left)..];
    let right_value = &right[strip(right)..];
    left_value
        .len()
        .cmp(&right_value.len())
        .then_with(|| left_value.cmp(right_value))
        .then_with(|| left.len().cmp(&right.len()))
}

/// Compare two entries according to `spec`; folders always come before files.
fn compare_entries(left: &FileEntry, right: &FileEntry, spec: SortSpec) -> Ordering {
    let by_name = || natural_cmp(left.name_lower(), right.name_lower());
    let by_column = match spec.column {
        SortColumn::Name => by_name(),
        SortColumn::Size => left.size().cmp(&right.size()).then_with(by_name),
        SortColumn::Kind => left.kind_text().cmp(right.kind_text()).then_with(by_name),
        SortColumn::Modified => left.modified().cmp(&right.modified()).then_with(by_name),
        SortColumn::Created => left.created().cmp(&right.created()).then_with(by_name),
        SortColumn::Attributes => left.attributes().cmp(right.attributes()).then_with(by_name),
    };
    let by_column = if spec.descending {
        by_column.reverse()
    } else {
        by_column
    };
    // `bool` orders false < true, so reversing puts directories (true) first.
    right.is_dir().cmp(&left.is_dir()).then(by_column)
}

/// Sort entries in place, in parallel across CPU cores.
///
/// # Arguments
///
/// * `entries` - The listing to sort.
/// * `spec` - Column and direction.
pub fn sort_entries(entries: &mut [FileEntry], spec: SortSpec) {
    // rayon's parallel sort falls back to a sequential sort for small slices.
    entries.par_sort_unstable_by(|left, right| compare_entries(left, right, spec));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::tests::{dir_entry, file_entry};

    #[test]
    fn natural_order_compares_numbers_by_value() {
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("file10", "file2"), Ordering::Greater);
        assert_eq!(natural_cmp("a", "b"), Ordering::Less);
        assert_eq!(natural_cmp("abc", "abc"), Ordering::Equal);
        assert_eq!(natural_cmp("ab", "abc"), Ordering::Less);
    }

    #[test]
    fn natural_order_breaks_leading_zero_ties() {
        assert_eq!(natural_cmp("1", "01"), Ordering::Less);
        assert_eq!(natural_cmp("007", "7"), Ordering::Greater);
        assert_eq!(
            natural_cmp("x99999999999999999999999", "x1"),
            Ordering::Greater
        );
    }

    #[test]
    fn natural_order_handles_multibyte_names() {
        assert_eq!(natural_cmp("ünïcode 2", "ünïcode 10"), Ordering::Less);
    }

    #[test]
    fn columns_toggle_but_name_stays() {
        let shown = SortColumn::DEFAULT_VISIBLE;
        let without_size = toggle_column(&shown, SortColumn::Size);
        assert_eq!(
            without_size,
            [SortColumn::Name, SortColumn::Kind, SortColumn::Modified]
        );
        let with_created = toggle_column(&without_size, SortColumn::Created);
        assert_eq!(with_created.last(), Some(&SortColumn::Created));
        assert_eq!(toggle_column(&shown, SortColumn::Name), shown);
    }

    #[test]
    fn columns_move_within_bounds() {
        let shown = SortColumn::DEFAULT_VISIBLE;
        let moved = move_column(&shown, SortColumn::Size, 1);
        assert_eq!(moved[1], SortColumn::Kind);
        assert_eq!(moved[2], SortColumn::Size);
        assert_eq!(move_column(&shown, SortColumn::Name, -1), shown);
        assert_eq!(move_column(&shown, SortColumn::Modified, 1), shown);
    }

    #[test]
    fn header_click_toggles_direction() {
        let spec = SortSpec::default();
        let flipped = spec.toggled(SortColumn::Name);
        assert!(flipped.descending);
        let other = flipped.toggled(SortColumn::Size);
        assert_eq!(other.column, SortColumn::Size);
        assert!(!other.descending);
    }

    #[test]
    fn folders_first_then_natural_names() {
        let mut entries = vec![
            file_entry("file10.txt", 1),
            dir_entry("zeta"),
            file_entry("file2.txt", 5),
            dir_entry("alpha"),
        ];
        sort_entries(&mut entries, SortSpec::default());
        let names: Vec<&str> = entries.iter().map(FileEntry::name).collect();
        assert_eq!(names, ["alpha", "zeta", "file2.txt", "file10.txt"]);
    }

    #[test]
    fn descending_size_keeps_folders_first() {
        let mut entries = vec![
            file_entry("small", 1),
            dir_entry("folder"),
            file_entry("big", 100),
        ];
        let spec = SortSpec {
            column: SortColumn::Size,
            descending: true,
        };
        sort_entries(&mut entries, spec);
        let names: Vec<&str> = entries.iter().map(FileEntry::name).collect();
        assert_eq!(names, ["folder", "big", "small"]);
    }
}
