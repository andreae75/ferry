//! What Ferry does, without any user interface: the copy engine, the checks on
//! overlapping operations, the queue and the translations.
pub mod clash;
pub mod engine;
pub mod model;
mod platform;
pub mod po;

use std::path::Path;

/// If `dest` already holds an item like `source`: (is a folder, its name).
/// Mismatched kinds and copies onto itself are left to the engine.
pub fn existing(source: &Path, dest: &Path) -> Option<(bool, String)> {
    let name = source.file_name()?;
    let target = dest.join(name);
    let folder = std::fs::symlink_metadata(source).ok()?.is_dir();
    std::fs::symlink_metadata(&target).ok()?;
    let itself = matches!(
        (std::fs::canonicalize(source), std::fs::canonicalize(&target)),
        (Ok(a), Ok(b)) if a == b
    );
    (!itself && folder == target.is_dir()).then(|| (folder, name.to_string_lossy().into_owned()))
}
