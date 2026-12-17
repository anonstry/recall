//! The files of a source as Python's pathlib listed them.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// `st_mtime` as Python computed it from the nanoseconds; a cache compares it
/// for equality, and the caches the Python version wrote hold its value.
pub fn python_mtime(metadata: &fs::Metadata) -> f64 {
    metadata.mtime() as f64 + metadata.mtime_nsec() as f64 * 1e-9
}

/// Python's `Path.stem`: the name without its last suffix.
pub fn stem_of(path: &Path) -> String {
    let name = name_of_file(path);
    match name.rfind('.') {
        Some(at) if !name[..at].trim_start_matches('.').is_empty() => name[..at].to_string(),
        _ => name,
    }
}

pub fn name_of_file(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The entries of a directory whose names pass `wanted`, in the order the
/// directory lists them, as Python's glob gives them. A directory that cannot
/// be read gives none.
pub fn entries_named(directory: &Path, wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(listing) = fs::read_dir(directory) else {
        return Vec::new();
    };
    listing
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_str().is_some_and(&wanted))
        .map(|entry| entry.path())
        .collect()
}

/// `directory.glob("**/<name>")`: the entries whose names pass `wanted`, at any
/// depth, without following links to directories, in the order Python 3.14
/// gives them: the directory's own entries, then, for each directory taken from
/// a stack (the last one pushed first), the entries of each of its
/// subdirectories as it lists them, each subdirectory pushed in turn.
pub fn entries_named_below(directory: &Path, wanted: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut found = entries_named(directory, wanted);
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(listing) = fs::read_dir(&current) else { continue };
        for entry in listing.filter_map(Result::ok) {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                found.extend(entries_named(&entry.path(), wanted));
                pending.push(entry.path());
            }
        }
    }
    found
}

/// `name` matches `<prefix>*<suffix>` as fnmatch reads it.
pub fn named_like(name: &str, prefix: &str, suffix: &str) -> bool {
    name.len() >= prefix.len() + suffix.len() && name.starts_with(prefix) && name.ends_with(suffix)
}
