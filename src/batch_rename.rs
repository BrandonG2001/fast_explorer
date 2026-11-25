//! Batch rename: compute new names for many items with find/replace or a template,
//! check them, and apply them safely (swaps such as a <-> b included).

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{FsError, FsResult};
use crate::ops::validate_name;

/// How new names are made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// Replace every occurrence of `find` with `replace`.
    Replace {
        /// Text to look for.
        find: String,
        /// Replacement text.
        replace: String,
        /// Whether "A" and "a" differ.
        match_case: bool,
    },
    /// Build each name from a template: `[N]` counter, `[S]` name without extension,
    /// `[E]` extension, `[F]` full original name.
    Template {
        /// The template, e.g. `Holiday_[N].[E]`.
        pattern: String,
        /// Number given to the first item.
        start: u64,
        /// Minimum digits for `[N]`, zero-padded (e.g. 3 gives `007`).
        digits: usize,
    },
}

impl Default for Rule {
    fn default() -> Self {
        Self::Replace {
            find: String::new(),
            replace: String::new(),
            match_case: false,
        }
    }
}

/// The new name for each of `names` (same order).
///
/// # Arguments
///
/// * `names` - Current names, in the order they are numbered.
/// * `rule` - How to rename.
///
/// # Returns
///
/// One proposed name per input name.
///
/// # Examples
///
/// ```
/// use fast_explorer::batch_rename::{Rule, new_names};
/// let rule = Rule::Template { pattern: "Trip_[N].[E]".into(), start: 1, digits: 2 };
/// assert_eq!(new_names(&["a.jpg", "b.png"], &rule), ["Trip_01.jpg", "Trip_02.png"]);
/// ```
pub fn new_names(names: &[&str], rule: &Rule) -> Vec<String> {
    names
        .iter()
        .zip(0_u64..)
        .map(|(name, index)| match rule {
            Rule::Replace {
                find,
                replace,
                match_case,
            } => replace_text(name, find, replace, *match_case),
            Rule::Template {
                pattern,
                start,
                digits,
            } => apply_template(name, pattern, start.saturating_add(index), *digits),
        })
        .collect()
}

/// Replace every occurrence of `find`, optionally ignoring case.
fn replace_text(name: &str, find: &str, replace: &str, match_case: bool) -> String {
    if find.is_empty() {
        return name.to_owned();
    }
    if match_case {
        return name.replace(find, replace);
    }
    // Case-insensitive: find matches in a lower-cased copy, copy the rest verbatim.
    // Lower-casing can change byte lengths for some scripts, so fall back to an exact
    // match when lengths differ rather than slicing at the wrong place.
    let (lower_name, lower_find) = (name.to_lowercase(), find.to_lowercase());
    if lower_name.len() != name.len() || lower_find.len() != find.len() {
        return name.replace(find, replace);
    }
    let mut result = String::with_capacity(name.len());
    let mut copied = 0;
    for (start, _) in lower_name.match_indices(&lower_find) {
        result.push_str(&name[copied..start]);
        result.push_str(replace);
        copied = start + find.len();
    }
    result.push_str(&name[copied..]);
    result
}

/// Fill a template's tokens for one item.
fn apply_template(name: &str, pattern: &str, number: u64, digits: usize) -> String {
    let path = Path::new(name);
    let stem = path.file_stem().map_or(name.into(), OsStr::to_string_lossy);
    let extension = path
        .extension()
        .map(OsStr::to_string_lossy)
        .unwrap_or_default();
    let name_with_number = pattern
        .replace("[N]", &format!("{number:0digits$}"))
        .replace("[S]", &stem)
        .replace("[E]", &extension)
        .replace("[F]", name);
    // "photo.[E]" for a file without an extension would end in a stray dot.
    name_with_number.trim_end_matches('.').to_owned()
}

/// Why a proposed name cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Empty, `.`/`..`, or containing a path separator.
    InvalidName,
    /// Two items would get the same name.
    Duplicate,
    /// Another item in the folder (not being renamed) already has this name.
    AlreadyExists,
}

impl Problem {
    /// A short explanation for the preview.
    pub fn label(&self) -> &'static str {
        match self {
            Self::InvalidName => "invalid name",
            Self::Duplicate => "duplicate name",
            Self::AlreadyExists => "already exists",
        }
    }
}

/// Check each proposed name; `None` means it can be used.
///
/// # Arguments
///
/// * `dir` - The folder containing the items.
/// * `originals` - Current names of the items being renamed.
/// * `proposed` - New names, one per original.
///
/// # Returns
///
/// One entry per item: the problem with its new name, if any.
pub fn check(dir: &Path, originals: &[OsString], proposed: &[String]) -> Vec<Option<Problem>> {
    let renamed: HashSet<&OsStr> = originals.iter().map(OsString::as_os_str).collect();
    let mut seen = HashSet::with_capacity(proposed.len());
    let duplicates: HashSet<String> = proposed
        .iter()
        .map(|name| name.to_lowercase())
        .filter(|name| !seen.insert(name.clone()))
        .collect();
    proposed
        .iter()
        .map(|name| {
            if validate_name(name).is_err() || name.trim() != name {
                Some(Problem::InvalidName)
            } else if duplicates.contains(&name.to_lowercase()) {
                Some(Problem::Duplicate)
            } else if !renamed.contains(OsStr::new(name))
                && fs::symlink_metadata(dir.join(name)).is_ok()
            {
                Some(Problem::AlreadyExists)
            } else {
                None
            }
        })
        .collect()
}

/// Rename the items in `dir`, in two phases through temporary names so that names
/// can be exchanged (a -> b, b -> a). Items whose name does not change are skipped.
/// If any step fails, the renames already done are undone.
///
/// # Arguments
///
/// * `dir` - The folder containing the items.
/// * `originals` - Current names.
/// * `proposed` - New names (already checked with [`check`]).
///
/// # Returns
///
/// `(original path, new path)` for every item renamed, for undo.
///
/// # Errors
///
/// Returns the first `FsError::Io` encountered; everything renamed so far has then
/// been put back.
pub fn apply(
    dir: &Path,
    originals: &[OsString],
    proposed: &[String],
) -> FsResult<Vec<(PathBuf, PathBuf)>> {
    let changes: Vec<(PathBuf, PathBuf)> = originals
        .iter()
        .zip(proposed)
        .filter(|(original, new)| original.as_os_str() != OsStr::new(new.as_str()))
        .map(|(original, new)| (dir.join(original), dir.join(new)))
        .collect();
    let temporary: Vec<PathBuf> = (0..changes.len())
        .map(|index| {
            dir.join(format!(
                ".fast-explorer-rename-{}-{index}",
                std::process::id()
            ))
        })
        .collect();
    // Phase 1: originals -> temporary names (frees every target name).
    let steps_one: Vec<(&Path, &Path)> = changes
        .iter()
        .zip(&temporary)
        .map(|((original, _), temp)| (original.as_path(), temp.as_path()))
        .collect();
    rename_all(&steps_one)?;
    // Phase 2: temporary names -> new names; on failure, back to the originals.
    let steps_two: Vec<(&Path, &Path)> = temporary
        .iter()
        .zip(&changes)
        .map(|(temp, (_, new))| (temp.as_path(), new.as_path()))
        .collect();
    if let Err(error) = rename_all(&steps_two) {
        let back: Vec<(&Path, &Path)> = steps_one.iter().map(|&(from, to)| (to, from)).collect();
        // Best effort: anything not restored keeps its temporary name.
        let _ = rename_all(&back);
        return Err(error);
    }
    Ok(changes)
}

/// Perform `(from, to)` renames in order; on failure, reverse the ones done.
fn rename_all(steps: &[(&Path, &Path)]) -> FsResult<()> {
    for (done, &(from, to)) in steps.iter().enumerate() {
        if let Err(error) = fs::rename(from, to) {
            for &(undo_from, undo_to) in steps[..done].iter().rev() {
                // Best effort while already reporting the original failure.
                let _ = fs::rename(undo_to, undo_from);
            }
            return Err(FsError::io("rename", from)(error));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(pattern: &str, start: u64, digits: usize) -> Rule {
        Rule::Template {
            pattern: pattern.to_owned(),
            start,
            digits,
        }
    }

    #[test]
    fn replace_respects_case_setting() {
        let rule = |match_case| Rule::Replace {
            find: "img".to_owned(),
            replace: "Photo".to_owned(),
            match_case,
        };
        assert_eq!(
            new_names(&["IMG_1.jpg", "img_2.jpg"], &rule(false)),
            ["Photo_1.jpg", "Photo_2.jpg"]
        );
        assert_eq!(
            new_names(&["IMG_1.jpg", "img_2.jpg"], &rule(true)),
            ["IMG_1.jpg", "Photo_2.jpg"]
        );
    }

    #[test]
    fn template_tokens_fill_in() {
        let names = new_names(&["beach.JPG", "notes"], &template("[S]-[N].[E]", 9, 3));
        assert_eq!(
            names,
            ["beach-009.JPG", "notes-010"],
            "no stray dot without extension"
        );
        assert_eq!(
            new_names(&["a.txt"], &template("copy of [F]", 1, 1)),
            ["copy of a.txt"]
        );
    }

    #[test]
    fn problems_are_reported() {
        let temp = tempfile::tempdir().expect("create temp dir");
        for name in ["a.txt", "b.txt", "keep.txt"] {
            fs::write(temp.path().join(name), name).expect("write");
        }
        let originals = [OsString::from("a.txt"), OsString::from("b.txt")];
        let proposed = ["keep.txt".to_owned(), "x/y".to_owned()];
        assert_eq!(
            check(temp.path(), &originals, &proposed),
            [Some(Problem::AlreadyExists), Some(Problem::InvalidName)]
        );
        let duplicate = ["same.txt".to_owned(), "SAME.txt".to_owned()];
        assert_eq!(
            check(temp.path(), &originals, &duplicate),
            [Some(Problem::Duplicate), Some(Problem::Duplicate)]
        );
        // Swapping two names is fine: both targets are being renamed away.
        let swap = ["b.txt".to_owned(), "a.txt".to_owned()];
        assert_eq!(check(temp.path(), &originals, &swap), [None, None]);
    }

    #[test]
    fn apply_swaps_names_safely() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::write(temp.path().join("a.txt"), b"was a").expect("write a");
        fs::write(temp.path().join("b.txt"), b"was b").expect("write b");
        let originals = [OsString::from("a.txt"), OsString::from("b.txt")];
        let renamed = apply(
            temp.path(),
            &originals,
            &["b.txt".to_owned(), "a.txt".to_owned()],
        )
        .expect("swap");
        assert_eq!(renamed.len(), 2);
        assert_eq!(fs::read(temp.path().join("a.txt")).expect("read"), b"was b");
        assert_eq!(fs::read(temp.path().join("b.txt")).expect("read"), b"was a");
    }

    #[test]
    fn unchanged_names_are_skipped() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::write(temp.path().join("same.txt"), b"x").expect("write");
        let renamed = apply(
            temp.path(),
            &[OsString::from("same.txt")],
            &["same.txt".to_owned()],
        )
        .expect("apply");
        assert!(renamed.is_empty());
    }

    #[test]
    fn failed_apply_puts_everything_back() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::write(temp.path().join("a.txt"), b"x").expect("write");
        // "missing.txt" does not exist, so phase one fails after renaming a.txt.
        let originals = [OsString::from("a.txt"), OsString::from("missing.txt")];
        let result = apply(
            temp.path(),
            &originals,
            &["c.txt".to_owned(), "d.txt".to_owned()],
        );
        assert!(result.is_err());
        assert!(temp.path().join("a.txt").exists(), "a.txt restored");
        assert_eq!(
            fs::read_dir(temp.path()).expect("list").count(),
            1,
            "no temporary files left"
        );
    }
}
