//! Writing what a job changed in the code that was sent along into the checkout it came from
//! (ADR 0041): `qarig apply` and `run --apply`.
//!
//! Only files are written. The index, the branches and the stashes of the checkout stay as they are, and
//! commits a job made are left for whoever wants them. Either every file is written or none: first
//! all are looked at, on the disk and not by what git takes for changed, and one conflict stops it.
//! Before the first is written, a copy of everything git does not ignore is kept, and what was
//! replaced comes back when a later file cannot be written. A file that has the content already
//! counts as written, so that an interrupted run can be done again.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use qarig_platform::paths::relative_path_problem;
use qarig_protocol::domain::{CHANGES_NOW_REF, CHANGES_SENT_REF, LocalChanges};
use qarig_protocol::ids::JobId;

use crate::failure::Failure;
use crate::snapshot::{self, Git, parts};

/// Where copies of a checkout are, in qarig's data directory.
pub const KEPT_DIR_NAME: &str = "kept";

/// How long they are kept.
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

/// The most conflicts named.
const MAX_NAMED: usize = 10;

/// What was done.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// The files written or deleted.
    pub written: Vec<String>,
    /// Changes this system has no way to write: whether a file is a program, a symbolic link.
    pub left_out: Vec<String>,
    /// The copy of the checkout as it was, unless all of it is on the remote.
    pub before: Option<PathBuf>,
}

/// A file in a commit: its mode and the id of its content.
type Entry = (String, String);

/// A file to write.
struct Change {
    path: String,
    /// `None`: it is to be deleted.
    to: Option<Entry>,
}

fn internal(what: &Path) -> impl Fn(std::io::Error) -> Failure + '_ {
    move |e| Failure::internal(format!("{}: {e}", what.display()))
}

fn conflict(job: JobId, why: impl Into<String>) -> Failure {
    Failure::new(
        qarig_protocol::api::ErrorDetail::Conflict { job: Some(job) },
        why,
    )
}

/// The files that differ between two commits by path: how they are in the first and in the second.
fn differences(
    git: &Git<'_>,
    from: &str,
    to: &str,
) -> Result<BTreeMap<String, [Option<Entry>; 2]>, Failure> {
    let list = [
        "diff-tree",
        "-r",
        "-z",
        "--raw",
        "--no-abbrev",
        "--no-renames",
    ];
    let list = [&list[..], &[from, to]].concat();
    let list = git.output(&list, &[], None).map_err(Failure::internal)?;
    let mut parts = parts(&list).map(String::from_utf8_lossy);
    let mut found = BTreeMap::new();
    // `:MODE MODE ID ID STATUS`, then the path.
    while let (Some(facts), Some(path)) = (parts.next(), parts.next()) {
        let facts: Vec<&str> = facts.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old_id, new_id, _] = facts[..] else {
            return Err(Failure::internal("git did not say how files differ"));
        };
        let entry =
            |mode: &str, id: &str| (mode != "000000").then(|| (mode.to_owned(), id.to_owned()));
        let both = [entry(old_mode, old_id), entry(new_mode, new_id)];
        found.insert(path.into_owned(), both);
    }
    Ok(found)
}

/// What tells that a file was not touched since: its length and time.
fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = path.symlink_metadata().ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// Whether a directory on the way to a file is a link: what is behind it is not the checkout's.
fn through_link(top: &Path, path: &str) -> bool {
    let mut dir = top.to_path_buf();
    let names: Vec<&str> = path.split('/').collect();
    names[..names.len().saturating_sub(1)].iter().any(|name| {
        dir.push(name);
        dir.symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
    })
}

/// Writes what is in `bundle` into the checkout `dir` lies in. `sent` says how the code was where it
/// came from; `temp` is an empty directory; `home` is qarig's data directory.
pub fn apply(
    job: JobId,
    dir: &Path,
    bundle: &Path,
    sent: &LocalChanges,
    temp: &Path,
    home: &Path,
) -> Result<Applied, Failure> {
    let (top, _) = snapshot::place(dir)?;
    let real = Git {
        dir: &top,
        instead: None,
    };
    let git_dir = real.run(&["rev-parse", "--absolute-git-dir"])?;
    let lock = PathBuf::from(&git_dir).join("qarig-apply.lock");
    let lock = std::fs::File::create(&lock).map_err(internal(&lock))?;
    lock.lock()
        .map_err(|e| Failure::internal(format!("the checkout cannot be locked: {e}")))?;

    let head = real.run(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let branch = real
        .run(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok();
    if head != sent.base || branch != sent.branch {
        return Err(conflict(
            job,
            format!(
                "nothing was written: {} is on another commit or branch than when the code was sent ({}{})",
                top.display(),
                sent.branch
                    .as_deref()
                    .map(|b| format!("{b}, "))
                    .unwrap_or_default(),
                sent.base.get(..12).unwrap_or(&sent.base)
            ),
        ));
    }

    // Before the copy is made: whatever changes after this is noticed.
    let stage = PathBuf::from(&git_dir).join(format!("qarig-apply-{}", std::process::id()));
    let own_temp = temp.join("own");
    std::fs::create_dir_all(&own_temp).map_err(internal(&own_temp))?;
    let own = received(&real, bundle, &head, &own_temp)?;
    let own_git = Git {
        dir: &own,
        instead: None,
    };
    let theirs = differences(&own_git, CHANGES_SENT_REF, CHANGES_NOW_REF)?;
    let stamps: HashMap<String, _> = theirs
        .keys()
        .map(|name| (name.clone(), stamp(&top.join(name))))
        .collect();
    let now_temp = temp.join("now");
    std::fs::create_dir_all(&now_temp).map_err(internal(&now_temp))?;
    let now = snapshot::take(&top, &now_temp, false)?;

    // How the files were before the code was sent, and how they are now: as sent, unless they differ.
    let base = differences(&own_git, CHANGES_SENT_REF, &sent.base)?;
    let now_git = Git {
        dir: &now_temp.join("repository.git"),
        instead: None,
    };
    let here = differences(&now_git, &sent.base, &now.commit)?;

    let mut applied = Applied::default();
    let mut changes = Vec::new();
    let mut conflicts = Vec::new();
    for (path, [before, after]) in &theirs {
        let (path, before, after) = (path.clone(), before.as_ref(), after.as_ref());
        let first = match base.get(&path) {
            Some([_, first]) => first.as_ref(),
            None => before,
        };
        let mine = match here.get(&path) {
            Some([_, mine]) => mine.as_ref(),
            None => first,
        };
        let there = top.join(&path).symlink_metadata().is_ok();
        let id = |entry: Option<&Entry>| entry.map(|(_, id)| id.clone());
        let why = if let Some(why) = relative_path_problem(&path) {
            Some(format!("the name {why}"))
        } else if through_link(&top, &path) {
            Some("a link leads there".to_owned())
        } else if id(mine) == id(after) && there == after.is_some() {
            // Only the mode differs, if anything.
            let same_mode = mine.map(|m| &m.0) == after.map(|a| &a.0);
            if !same_mode && !set_mode(&top.join(&path), after) {
                applied.left_out.push(path);
            }
            continue;
        } else if id(before) != id(first) && id(after) == id(first) {
            Some("the job undid a change of yours that is not committed".to_owned())
        } else if id(mine) != id(before) {
            Some("you changed it meanwhile".to_owned())
        } else if there != before.is_some() {
            Some("there is a file of that name git does not show".to_owned())
        } else {
            None
        };
        if let Some(why) = why {
            conflicts.push(format!("`{path}`: {why}"));
            continue;
        }
        let link = |entry: Option<&Entry>| entry.is_some_and(|(mode, _)| mode == "120000");
        if cfg!(windows) && (link(after) || link(before)) {
            applied.left_out.push(path);
            continue;
        }
        if cfg!(windows)
            && let (Some((old, _)), Some((new, _))) = (before, after)
            && old != new
        {
            applied.left_out.push(path.clone());
        }
        changes.push(Change {
            to: after.cloned(),
            path,
        });
    }
    if !conflicts.is_empty() {
        let more = conflicts.len().saturating_sub(MAX_NAMED);
        conflicts.truncate(MAX_NAMED);
        let more = if more > 0 {
            format!("; and {more} more")
        } else {
            String::new()
        };
        return Err(conflict(
            job,
            format!("nothing was written: {}{more}", conflicts.join("; ")),
        ));
    }
    if changes.is_empty() {
        return Ok(applied);
    }
    applied.before = keep(&now, job, home)?;
    let new = stage.join("new");
    let written = contents(
        &top,
        &own,
        &own_temp,
        &now_temp.join("index"),
        &changes,
        &new,
    )
    .and_then(|()| replace(&top, &stage, &changes, &stamps, job));
    // What could not be put back is there and nowhere else.
    if written.is_ok() || !holds_files(&stage.join("old")) {
        let _ = std::fs::remove_dir_all(&stage);
    }
    written?;
    applied.written = changes.into_iter().map(|change| change.path).collect();
    Ok(applied)
}

/// The bundle in a repository of its own that borrows the objects of the checkout's.
fn received(real: &Git<'_>, bundle: &Path, head: &str, temp: &Path) -> Result<PathBuf, Failure> {
    let own = temp.join("repository.git");
    let facts = ["rev-parse", "--show-object-format", "--git-path", "objects"];
    let facts = real.run(&facts)?;
    let (format, objects) = facts.split_once('\n').unwrap_or_default();
    Git {
        dir: temp,
        instead: None,
    }
    .run(&[
        "init".as_ref(),
        "--quiet".as_ref(),
        "--bare".as_ref(),
        "--template=".as_ref(),
        format!("--object-format={format}").as_ref(),
        own.as_os_str(),
    ])?;
    let objects = real.dir.join(objects);
    let objects = std::fs::canonicalize(&objects).map_err(internal(&objects))?;
    let info = own.join("objects").join("info");
    std::fs::create_dir_all(&info).map_err(internal(&info))?;
    let line = format!("{}\n", qarig_platform::paths::plain(&objects).display());
    std::fs::write(info.join("alternates"), line).map_err(internal(&info))?;
    let git = Git {
        dir: &own,
        instead: None,
    };
    // Otherwise git looks through the whole history for what the bundle builds on.
    git.run(&["update-ref", "refs/qarig/head", head])?;
    let bundle = bundle.to_string_lossy();
    git.output(
        &[
            "-c",
            "protocol.file.allow=always",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            bundle.as_ref(),
            "+refs/qarig/changes/*:refs/qarig/changes/*",
        ],
        &[],
        None,
    )
    .map_err(|e| {
        Failure::internal(format!(
            "what the job changed builds on commits this checkout does not have: run `git fetch` and try again. {e}"
        ))
    })?;
    Ok(own)
}

/// Writes the new contents below `to`, as git would check them out here. `here` is an index of the
/// checkout as it is.
fn contents(
    top: &Path,
    own: &Path,
    temp: &Path,
    here: &Path,
    changes: &[Change],
    to: &Path,
) -> Result<(), Failure> {
    let index = temp.join("index");
    let objects = own.join("objects");
    let git = Git {
        dir: top,
        instead: Some((&index, &objects)),
    };
    // Only these files are in the index, and those that say how files are written: git looks for them
    // there when a sparse checkout left them out.
    let attributes = Git {
        dir: top,
        instead: Some((here, &objects)),
    };
    let which = [
        "ls-files",
        "--stage",
        "-z",
        "--",
        ":(glob)**/.gitattributes",
    ];
    let attributes = attributes
        .output(&which, &[], None)
        .map_err(Failure::internal)?;
    let attributes = parts(&attributes).filter(|entry| {
        let path = entry.splitn(2, |b| *b == b'\t').nth(1);
        !changes
            .iter()
            .any(|change| Some(change.path.as_bytes()) == path)
    });
    let mut entries: Vec<u8> = attributes
        .flat_map(|entry| [entry, &[0]].concat())
        .collect();
    let new = changes
        .iter()
        .filter_map(|change| change.to.as_ref().map(|to| (to, &change.path)))
        .flat_map(|((mode, id), path)| format!("{mode} {id}\t{path}\0").into_bytes());
    entries.extend(new);
    git.output(&["update-index", "-z", "--index-info"], &[], Some(&entries))
        .map_err(|e| Failure::internal(format!("the new files cannot be made: {e}")))?;
    std::fs::create_dir_all(to).map_err(internal(to))?;
    let names: Vec<u8> = changes
        .iter()
        .filter(|change| change.to.is_some())
        .flat_map(|change| change.path.bytes().chain([0]))
        .collect();
    let prefix = format!("--prefix={}/", to.to_string_lossy().replace('\\', "/"));
    git.output(
        &["checkout-index", "--quiet", "-z", "--stdin", &prefix],
        &[],
        Some(&names),
    )
    .map(drop)
    .map_err(|e| Failure::internal(format!("the new files cannot be made: {e}")))
}

/// Puts the files in their places, or everything back.
fn replace(
    top: &Path,
    stage: &Path,
    changes: &[Change],
    stamps: &HashMap<String, Option<(u64, SystemTime)>>,
    job: JobId,
) -> Result<(), Failure> {
    let (new, old) = (stage.join("new"), stage.join("old"));
    // Moved away and put in place, in this order.
    let mut done: Vec<(&Change, bool, bool)> = Vec::new();
    // Deleted first: a file may make room for a directory, or for a name that differs in case.
    let deleted = changes.iter().filter(|change| change.to.is_none());
    let written = changes.iter().filter(|change| change.to.is_some());
    let mut failed = None;
    for change in deleted.chain(written) {
        let place = top.join(&change.path);
        let aside = old.join(&change.path);
        if stamps.get(&change.path).copied().flatten() != stamp(&place) {
            failed = Some(conflict(
                job,
                format!("nothing was written: `{}` changed just now", change.path),
            ));
            break;
        }
        let there = place.symlink_metadata().is_ok();
        let mut step = || -> std::io::Result<()> {
            if there {
                move_file(&place, &aside)?;
            }
            done.push((change, there, false));
            if change.to.is_some() {
                move_file(&new.join(&change.path), &place)?;
                if let Some(last) = done.last_mut() {
                    last.2 = true;
                }
            }
            Ok(())
        };
        if let Err(e) = step() {
            failed = Some(Failure::internal(format!(
                "`{}` cannot be written: {e}",
                change.path
            )));
            break;
        }
    }
    let Some(mut failure) = failed else {
        for change in changes.iter().filter(|change| change.to.is_none()) {
            remove_empty(top, &change.path);
        }
        return Ok(());
    };
    let mut lost = Vec::new();
    for (change, moved, put) in done.into_iter().rev() {
        let place = top.join(&change.path);
        if put {
            let _ = std::fs::remove_file(&place);
            // A file may have been where there is a directory now.
            remove_empty(top, &change.path);
        }
        if moved && let Err(e) = move_file(&old.join(&change.path), &place) {
            lost.push(format!("`{}`: {e}", change.path));
        }
    }
    if lost.is_empty() {
        failure.error.message.push_str(". Everything is as it was");
    } else {
        failure.error.message.push_str(&format!(
            ". These could not be put back; they are in `{}`: {}",
            old.display(),
            lost.join("; ")
        ));
    }
    Err(failure)
}

fn holds_files(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => holds_files(&entry.path()),
            _ => true,
        })
}

fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::rename(from, to) {
        // The git directory may be on another disk.
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            std::fs::copy(from, to)?;
            std::fs::remove_file(from)
        }
        result => result,
    }
}

/// Removes the directories a deleted file leaves empty, as git does.
fn remove_empty(top: &Path, path: &str) {
    let mut dir = top.join(path);
    while dir.pop() && dir != top && std::fs::remove_dir(&dir).is_ok() {}
}

/// Makes a file a program, or none; `false` when this system does not know such.
fn set_mode(path: &Path, entry: Option<&Entry>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Some((mode, _)) = entry.filter(|(mode, _)| mode != "120000") else {
            return false;
        };
        let bits = if mode == "100755" { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = (path, entry);
        false
    }
}

/// Keeps a copy of the checkout as it is, and removes those older than [`KEEP`].
fn keep(now: &snapshot::Snapshot, job: JobId, home: &Path) -> Result<Option<PathBuf>, Failure> {
    let dir = home.join(KEPT_DIR_NAME);
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEEP));
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let Some(bundle) = &now.bundle else {
        return Ok(None);
    };
    std::fs::create_dir_all(&dir).map_err(internal(&dir))?;
    let name = format!(
        "before-{}-{}.bundle",
        job.get(),
        now.commit.get(..12).unwrap_or(&now.commit)
    );
    let to = dir.join(name);
    std::fs::copy(bundle, &to).map_err(internal(&to))?;
    Ok(Some(to))
}

/// Remembers that what a job changed was applied, so that nobody is reminded of it.
pub fn remember(home: &Path, job: JobId) {
    let dir = home.join(KEPT_DIR_NAME);
    let _ = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join(format!("applied-{}", job.get())), ""));
}

/// Whether [`remember`] was called for it.
pub fn was_applied(home: &Path, job: JobId) -> bool {
    home.join(KEPT_DIR_NAME)
        .join(format!("applied-{}", job.get()))
        .exists()
}

#[cfg(test)]
mod tests;
