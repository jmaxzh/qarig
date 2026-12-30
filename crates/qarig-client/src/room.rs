//! How much room the machine has that jobs are dispatched from.

use std::path::{Path, PathBuf};

/// Those of the named places whose disk has less than `room` bytes free (`[hub] room_bytes`), the
/// fullest first, each disk once.
pub fn low_places<'a>(places: &[(&'a str, PathBuf)], room: u64) -> Vec<(&'a str, u64)> {
    let mut low: Vec<(&str, u64)> = Vec::new();
    for (what, dir) in places {
        let Some(free) = free(dir).filter(|free| *free < room) else {
            continue;
        };
        // Nothing tells disks apart on every system; two with the same number are the same one.
        if !low.iter().any(|(_, other)| other.abs_diff(free) < 1 << 24) {
            low.push((what, free));
        }
    }
    low.sort_by_key(|(_, free)| *free);
    low
}

/// The file that names the checkout code was sent from last.
const LAST_CHECKOUT: &str = "last-checkout";

/// Notes where code was sent from: the disk of that checkout is one to look at.
pub fn note_checkout(home: &Path, dir: &Path) {
    if let Some(dir) = dir.to_str() {
        let _ = std::fs::write(home.join(LAST_CHECKOUT), dir);
    }
}

/// What [`note_checkout`] noted last.
pub fn last_checkout(home: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(home.join(LAST_CHECKOUT)).ok()?;
    Some(PathBuf::from(text)).filter(|dir| dir.is_absolute())
}

fn free(dir: &Path) -> Option<u64> {
    let there = dir.ancestors().find(|dir| dir.exists())?;
    qarig_platform::free_disk_bytes(there).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_named_once_and_only_when_it_is_low() {
        let dir = std::env::temp_dir();
        // A directory that is not there yet is on the disk of the one it will be in.
        let places = [("a", dir.clone()), ("b", dir.join("not").join("there"))];
        assert_eq!(low_places(&places, 0), []);
        let low = low_places(&places, u64::MAX);
        assert_eq!(low.len(), 1, "{low:?}");
        assert_eq!(low[0].0, "a");
    }

    #[test]
    fn the_last_checkout_is_remembered() {
        let home = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(last_checkout(home.path()), None);
        note_checkout(home.path(), home.path());
        assert_eq!(last_checkout(home.path()).as_deref(), Some(home.path()));
    }
}
