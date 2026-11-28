//! The few file operations that differ between Unix and Windows.
use std::io;
use std::path::Path;

#[cfg(unix)]
mod imp {
    use super::*;
    use std::fs;

    /// Creates `link` pointing to `target`, like the link at `original`.
    pub fn symlink(target: &Path, link: &Path, _original: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    pub fn remove_file(p: &Path) -> io::Result<()> {
        fs::remove_file(p)
    }

    pub fn remove_dir(p: &Path) -> io::Result<()> {
        fs::remove_dir(p)
    }

    /// Renames `from` over `to`.
    pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    /// Waits until the folder entry for `path` is on disk. Some filesystems
    /// cannot sync a folder, so errors are ignored: the file data is synced
    /// separately.
    pub fn sync_parent(path: &Path) {
        if let Some(d) = path.parent() {
            let _ = fs::File::open(d).and_then(|d| d.sync_all());
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::fs;

    /// Windows has two kinds of link, and creating either one needs Developer
    /// Mode or administrator rights: the error is then reported and a moved
    /// original is kept.
    pub fn symlink(target: &Path, link: &Path, original: &Path) -> io::Result<()> {
        use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
        if fs::symlink_metadata(original)?.file_type().is_symlink_dir() {
            symlink_dir(target, link)
        } else {
            symlink_file(target, link)
        }
    }

    /// Clears the read-only attribute; true if it was set.
    #[allow(clippy::permissions_set_readonly_false)]
    fn make_writable(p: &Path) -> bool {
        let Ok(md) = fs::symlink_metadata(p) else {
            return false;
        };
        let mut perm = md.permissions();
        if !perm.readonly() {
            return false;
        }
        perm.set_readonly(false);
        fs::set_permissions(p, perm).is_ok()
    }

    /// Removes a file or a link; read-only does not protect from it, as on Unix.
    pub fn remove_file(p: &Path) -> io::Result<()> {
        fs::remove_file(p).or_else(|e| {
            let md = fs::symlink_metadata(p)?;
            // A link or junction to a folder: this removes the link only.
            if md.file_type().is_symlink() && fs::remove_dir(p).is_ok() {
                return Ok(());
            }
            if make_writable(p) { fs::remove_file(p) } else { Err(e) }
        })
    }

    /// Removes an empty folder, even a read-only one.
    pub fn remove_dir(p: &Path) -> io::Result<()> {
        fs::remove_dir(p).or_else(|e| if make_writable(p) { fs::remove_dir(p) } else { Err(e) })
    }

    /// Renames `from` over `to`.
    pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to).or_else(|e| {
            if make_writable(to) { fs::rename(from, to) } else { Err(e) }
        })
    }

    /// A folder cannot be flushed from here: file data is synced separately and
    /// NTFS journals the folder entries.
    pub fn sync_parent(_path: &Path) {}
}

pub use imp::*;
