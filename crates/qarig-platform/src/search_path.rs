//! Where programs are found now. A program in the background keeps the `PATH` it was started with,
//! so what was installed since would be missing until it starts again.

use std::ffi::OsString;
use std::path::PathBuf;

/// The `PATH` a program started now should get: that of the system and the user as they are
/// configured now, and the directories of this process's own that are not in it.
///
/// - Windows: the machine's and the user's environment in the registry, which installers write.
/// - macOS and Linux: this process's own first, then `/etc/paths` and `/etc/paths.d`, and the directories
///   package managers and language tools use, if they exist.
///
/// `None` when it cannot be put together.
pub fn search_path() -> Option<OsString> {
    let own = std::env::var_os("PATH").unwrap_or_default();
    let own = std::env::split_paths(&own).collect();
    let configured = imp::configured();
    let all = if cfg!(windows) {
        merged(configured, own)
    } else {
        merged(own, configured)
    };
    std::env::join_paths(all).ok()
}

/// The directories of both, each once.
fn merged(first: Vec<PathBuf>, then: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = Vec::new();
    for dir in first.into_iter().chain(then) {
        let known = |other: &PathBuf| {
            // Without a separator at the end.
            let plain = |dir: &PathBuf| dir.components().collect::<PathBuf>().into_os_string();
            let (a, b) = (plain(&dir), plain(other));
            if cfg!(windows) {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        if !dir.as_os_str().is_empty() && !all.iter().any(known) {
            all.push(dir);
        }
    }
    all
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    };

    const MACHINE: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    const USER: &str = "Environment";

    pub(super) fn configured() -> Vec<PathBuf> {
        [(HKEY_LOCAL_MACHINE, MACHINE), (HKEY_CURRENT_USER, USER)]
            .into_iter()
            .filter_map(|(root, key)| read(root, key))
            .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
            .collect()
    }

    /// The value `Path` of a key, with the variables in it replaced.
    fn read(root: HKEY, key: &str) -> Option<OsString> {
        let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (key, name) = (wide(key), wide("Path"));
        let mut buffer = vec![0u16; 4096];
        // It can grow between two calls.
        for _ in 0..4 {
            let mut bytes = u32::try_from(buffer.len() * 2).ok()?;
            // SAFETY: the strings are NUL-terminated wide strings that outlive the call; `buffer` is
            // writable for `bytes` bytes.
            let status = unsafe {
                RegGetValueW(
                    root,
                    key.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            match status {
                ERROR_SUCCESS => {
                    let text = buffer.split(|unit| *unit == 0).next()?;
                    return Some(OsString::from_wide(text));
                }
                ERROR_MORE_DATA => {
                    let units = usize::try_from(bytes).ok()?;
                    buffer = vec![0; units.max(buffer.len() * 2)];
                }
                _ => return None,
            }
        }
        None
    }
}

#[cfg(unix)]
mod imp {
    use std::path::{Path, PathBuf};

    /// Below the user's home directory.
    const AT_HOME: [&str; 3] = [".local/bin", ".cargo/bin", "go/bin"];

    const ELSEWHERE: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/go/bin"];

    pub(super) fn configured() -> Vec<PathBuf> {
        let mut files = vec![PathBuf::from("/etc/paths")];
        let mut more: Vec<PathBuf> = std::fs::read_dir("/etc/paths.d")
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        more.sort();
        files.extend(more);
        let listed = files
            .iter()
            .filter_map(|file| std::fs::read_to_string(file).ok())
            .flat_map(|text| text.lines().map(PathBuf::from).collect::<Vec<_>>());
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let at_home = home
            .iter()
            .flat_map(|home| AT_HOME.iter().map(|dir| home.join(dir)));
        listed
            .chain(at_home)
            .chain(ELSEWHERE.iter().map(PathBuf::from))
            .filter(|dir| dir.is_absolute() && Path::is_dir(dir))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_this_process_finds_is_missing() {
        let now = search_path().unwrap_or_else(|| panic!("no PATH"));
        let now: Vec<PathBuf> = std::env::split_paths(&now).collect();
        let own = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&own).filter(|dir| !dir.as_os_str().is_empty()) {
            let there = merged(now.clone(), vec![dir.clone()]).len() == now.len();
            assert!(there, "{}", dir.display());
        }
        #[cfg(windows)]
        assert!(!imp::configured().is_empty());
    }

    #[test]
    fn each_directory_is_there_once_and_the_first_ones_come_first() {
        let dirs = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            merged(dirs(&["/b", "", "/a/"]), dirs(&["/a", "/c", "/b"])),
            dirs(&["/b", "/a/", "/c"])
        );
        if cfg!(windows) {
            assert_eq!(
                merged(dirs(&["C:\\A"]), dirs(&["c:\\a\\"])),
                dirs(&["C:\\A"])
            );
        }
    }
}
