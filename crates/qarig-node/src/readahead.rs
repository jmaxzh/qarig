//! Reading the files of a directory before git compares their contents.
//!
//! git reads one file after the other. On Windows a virus scanner looks at each when it is opened for the
//! first time, about 10 ms: with 78 000 files git takes a quarter of an hour. Several at a time take a
//! sixth of that, and git finds them looked at and in memory.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::worktree::detached;

/// How many files are read at once.
const READERS: usize = 8;

/// With fewer files git alone is quick enough.
const WORTH_IT: usize = 500;

/// After this git goes on by itself, with what was read so far.
const LIMIT: Duration = Duration::from_secs(10 * 60);

/// Reads the files of `dir` that `list` names, separated by NUL, as `git ls-files -z` does. Only to be
/// quicker: whatever cannot be read is git's to find.
pub(crate) async fn read_ahead(dir: &Path, list: &str) {
    if !cfg!(windows) {
        return;
    }
    let files = below(dir, list);
    if files.len() < WORTH_IT {
        return;
    }
    let (count, started) = (files.len(), Instant::now());
    let read = detached(move || {
        read_all(&files, LIMIT);
        Ok(())
    });
    if read.await.is_ok() {
        tracing::debug!(dir = %dir.display(), count, took = ?started.elapsed(), "files read ahead");
    }
}

/// The files as paths, without those a link on the way leads elsewhere: opening one there could log in to
/// another machine.
fn below(dir: &Path, list: &str) -> Vec<PathBuf> {
    let mut plain: HashMap<PathBuf, bool> = HashMap::new();
    list.split('\0')
        .filter(|name| !name.is_empty())
        .filter_map(|name| {
            let mut parent = dir.to_path_buf();
            let (folders, file) = name.rsplit_once('/').unwrap_or(("", name));
            for folder in folders.split('/').filter(|folder| !folder.is_empty()) {
                parent.push(folder);
                let real = *plain
                    .entry(parent.clone())
                    .or_insert_with(|| parent.symlink_metadata().is_ok_and(|meta| meta.is_dir()));
                if !real {
                    return None;
                }
            }
            Some(parent.join(file))
        })
        .collect()
}

fn read_all(files: &[PathBuf], limit: Duration) {
    let (next, until) = (AtomicUsize::new(0), Instant::now() + limit);
    std::thread::scope(|scope| {
        for _ in 0..READERS.min(files.len()) {
            scope.spawn(|| {
                while Instant::now() < until {
                    let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        return;
                    };
                    let _ = read(file);
                }
            });
        }
    });
}

fn read(file: &Path) -> io::Result<u64> {
    if !file.symlink_metadata()?.is_file() {
        return Ok(0);
    }
    io::copy(&mut std::fs::File::open(file)?, &mut io::sink())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_lies_in_the_directory_is_read() {
        let base = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (dir, away) = (base.path().join("d"), base.path().join("away"));
        for (file, text) in [("d/a", "1"), ("d/in/ü b", "22"), ("away/c", "333")] {
            let file = base.path().join(file);
            let made = file.parent().map(std::fs::create_dir_all);
            assert!(made.is_some_and(|made| made.is_ok()));
            std::fs::write(file, text).unwrap_or_else(|e| panic!("{e}"));
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&away, dir.join("out")).unwrap_or_else(|e| panic!("{e}"));
        #[cfg(windows)]
        {
            let done = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([dir.join("out"), away.clone()])
                .output();
            assert!(done.is_ok_and(|done| done.status.success()));
        }
        assert!(dir.join("out").join("c").is_file() && away.is_dir());
        let files = below(&dir, "a\0in/ü b\0out/c\0gone/x\0gone\0");
        let expected = [dir.join("a"), dir.join("in").join("ü b"), dir.join("gone")];
        assert_eq!(files, expected);
        let sizes: Vec<_> = files.iter().map(|file| read(file).ok()).collect();
        assert_eq!(sizes, [Some(1), Some(2), None]);
        read_all(&files, Duration::from_secs(9));
        read_all(&[], Duration::ZERO);
    }
}
