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

fn free(dir: &Path) -> Option<u64> {
    let there = dir.ancestors().find(|dir| dir.exists())?;
    qarig_platform::free_disk_bytes(there).ok()
}
