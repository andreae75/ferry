//! Detects operations that touch the same folders, to warn before queueing.
use std::path::{Path, PathBuf};

/// One source and the path it will be written to.
#[derive(Clone, Debug)]
pub struct Item {
    pub src: PathBuf,
    pub target: PathBuf,
}

/// Resolve symlinks while the paths still exist (a move removes them later).
fn real(p: &Path) -> PathBuf {
    // dunce: no `\\?\` prefix in the paths shown on Windows.
    dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// What paths are compared by: Windows ignores letter case.
fn key(p: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.to_string_lossy().to_lowercase())
    } else {
        p.to_path_buf()
    }
}

pub fn items(sources: &[PathBuf], dest: &Path) -> Vec<Item> {
    let dest = real(dest);
    sources
        .iter()
        .filter_map(|s| {
            let target = dest.join(s.file_name()?);
            Some(Item { src: real(s), target })
        })
        .collect()
}

/// How a new item overlaps one already queued. Each variant carries
/// (the new path, the queued path).
#[derive(Debug, PartialEq)]
pub enum Clash {
    SameSource(PathBuf, PathBuf),
    InsideSource(PathBuf, PathBuf),
    ContainsSource(PathBuf, PathBuf),
    /// The new source is still being written by the queued operation.
    SourceIsTarget(PathBuf, PathBuf),
    /// The new operation writes into something the queued one reads.
    TargetIsSource(PathBuf, PathBuf),
    SameTarget(PathBuf, PathBuf),
}

/// First overlap between `new` and `queued`. Merely sharing the destination
/// folder is normal and is not reported.
pub fn find(new: &[Item], queued: &[Item]) -> Option<Clash> {
    let overlap = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
    for n in new {
        let (ns, nt) = (key(&n.src), key(&n.target));
        for q in queued {
            let (qs, qt) = (key(&q.src), key(&q.target));
            let src = (n.src.clone(), q.src.clone());
            if ns == qs {
                return Some(Clash::SameSource(src.0, src.1));
            }
            if ns.starts_with(&qs) {
                return Some(Clash::InsideSource(src.0, src.1));
            }
            if qs.starts_with(&ns) {
                return Some(Clash::ContainsSource(src.0, src.1));
            }
            if overlap(&ns, &qt) {
                return Some(Clash::SourceIsTarget(n.src.clone(), q.target.clone()));
            }
            if overlap(&nt, &qs) {
                return Some(Clash::TargetIsSource(n.target.clone(), q.src.clone()));
            }
            if nt == qt {
                return Some(Clash::SameTarget(n.target.clone(), q.target.clone()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(src: &str, dest: &str) -> Vec<Item> {
        items(&[PathBuf::from(src)], Path::new(dest))
    }

    #[test]
    fn overlaps() {
        let q = one("/x/a/photos", "/y/backup");
        let is = |src: &str, dest: &str| find(&one(src, dest), &q);
        assert!(matches!(is("/x/a/photos", "/z"), Some(Clash::SameSource(..))));
        assert!(matches!(is("/x/a/photos/2020", "/z"), Some(Clash::InsideSource(..))));
        assert!(matches!(is("/x/a", "/z"), Some(Clash::ContainsSource(..))));
        assert!(matches!(is("/y/backup/photos", "/z"), Some(Clash::SourceIsTarget(..))));
        assert!(matches!(is("/w/f", "/x/a/photos"), Some(Clash::TargetIsSource(..))));
        assert!(matches!(is("/w/photos", "/y/backup"), Some(Clash::SameTarget(..))));
        // same destination folder, different item: fine
        assert_eq!(is("/w/music", "/y/backup"), None);
        // similar name, not a subfolder
        assert_eq!(is("/x/a/photos2", "/z"), None);
    }
}
