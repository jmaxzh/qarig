//! Code and files of the dispatching machine that go along with a job (ADR 0029): fetched from
//! the hub's blob endpoint while the attempt is prepared, and checked. Files land in the
//! directory of the job's series ([`crate::series`]); code is a git bundle the repository
//! fetches from ([`crate::repos::fetch_local`]).
//!
//! An earlier job of the series may have put links in place of directories there. The node,
//! which no sandbox holds back, writes only through directories it checked ([`real_dir`]) and
//! replaces what is in the way without following it.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_platform::paths::portable_name_problem;
use qarig_protocol::Sha256Digest;
use qarig_protocol::domain::JobFile;
use qarig_protocol::ids::LeaseEpoch;
use qarig_protocol::node::{CodeBundle, RejectReason, StartJob};
use qarig_runtimes::Places;

use crate::blob::{DownloadError, digest_file};
use crate::bundle::{self, BundleError};
use crate::context::Context;
use crate::policy::Rejection;
use crate::series::INCOMING as INCOMING_DIR_NAME;
use crate::worktree::remove_tree;

/// Where an earlier version put the files, in the job's worktree.
const EARLIER_PLACE: [&str; 2] = [".qarig", "files"];

/// `name` in `parent` as a directory that is really there: made if there is none, an error if
/// something else, such as a link, has its name.
pub(crate) fn real_dir(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = parent.join(name);
    match std::fs::create_dir(&dir) {
        Ok(()) => return Ok(dir),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    if dir.symlink_metadata()?.is_dir() {
        return Ok(dir);
    }
    Err(io::Error::other(format!(
        "`{}` was replaced by something that is not a directory",
        dir.display()
    )))
}

/// Deletes whatever is at `path`, without following a link.
pub(crate) async fn clear(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => remove_tree(path, Duration::from_secs(1)).await,
        // On Windows a link to a directory is removed as one.
        Ok(_) => std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn rejection(what: &str, error: &BundleError) -> Rejection {
    let detail = match error {
        BundleError::Fetch(DownloadError::Refused {
            status: 404 | 410, ..
        }) => format!("{what}: the hub does not have it any more: dispatch the job again"),
        BundleError::Fetch(e) => format!("{what}: cannot be fetched from the hub: {e}"),
        other => format!("{what}: {other}"),
    };
    Rejection::new(error.reject_reason(), detail)
}

/// Refuses what would not fit on the disk of `dir`.
pub(crate) fn check_room(ctx: &Context, dir: &Path, bytes: u64) -> Result<(), Rejection> {
    let wanted = bytes.saturating_add(ctx.config.node.min_free_disk_bytes);
    match qarig_platform::free_disk_bytes(dir) {
        Ok(free) if free < wanted => Err(Rejection::new(
            RejectReason::DiskFull,
            format!(
                "what goes along with the job needs {bytes} bytes, and the disk of `{}` has \
                 {free} left",
                dir.display()
            ),
        )),
        _ => Ok(()),
    }
}

/// Fetches a file from the hub to `dest` and checks it.
async fn fetch(
    ctx: &Context,
    sha256: Sha256Digest,
    size: u64,
    dest: &Path,
) -> Result<(), BundleError> {
    ctx.blobs.download_large(&sha256, size, dest).await?;
    if digest_file(dest).await? == (sha256, size) {
        return Ok(());
    }
    Err(BundleError::Invalid(
        "the bytes the hub sent do not match the digest".to_owned(),
    ))
}

/// The fetched bundle of a job's code, removed when dropped.
#[derive(Debug)]
pub(crate) struct Code {
    /// What it holds.
    pub spec: CodeBundle,
    /// Where it lies.
    pub path: PathBuf,
}

impl Drop for Code {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Fetches the code of a job into the node's data directory.
pub(crate) async fn fetch_code(
    ctx: &Context,
    epoch: LeaseEpoch,
    spec: &CodeBundle,
) -> Result<Code, Rejection> {
    let what = "the code sent along with the job";
    let failed = |e: io::Error| rejection(what, &BundleError::Io(e));
    check_room(ctx, &ctx.data_dir, spec.bundle.size)?;
    let dir = ctx.data_dir.join(INCOMING_DIR_NAME);
    std::fs::create_dir_all(&dir).map_err(failed)?;
    // Removed also when this is given up.
    let code = Code {
        spec: spec.clone(),
        path: dir.join(format!("{}.bundle", epoch.get())),
    };
    fetch(ctx, spec.bundle.sha256, spec.bundle.size, &code.path)
        .await
        .map_err(|e| rejection(what, &e))?;
    Ok(code)
}

/// Removes what an earlier run of the node had not finished with. Called before anything is
/// prepared.
pub(crate) fn forget_incoming(node_dir: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(node_dir.join(INCOMING_DIR_NAME)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Puts the files that go along with a job into the directory of its series and returns it. One
/// with the name of a file of an earlier job there replaces it.
pub(crate) async fn bring(
    ctx: &Context,
    command: &StartJob,
    places: &Places,
) -> Result<Option<PathBuf>, Rejection> {
    if command.files.is_empty() {
        return Ok(None);
    }
    let refuse = |detail: String| Rejection::new(RejectReason::InvalidRequest, detail);
    for file in &command.files {
        let problem = if file.name.eq_ignore_ascii_case(".git") {
            Some("names a repository")
        } else {
            portable_name_problem(&file.name)
        };
        if let Some(why) = problem {
            return Err(refuse(format!(
                "`{}` is not a usable file name: it {why}",
                file.name.escape_debug()
            )));
        }
    }
    // A directory is there twice while it is unpacked.
    let bytes = command
        .files
        .iter()
        .map(|file| file.size.saturating_mul(1 + u64::from(file.directory)))
        .fold(0, u64::saturating_add);
    check_room(ctx, &places.root, bytes)?;
    let unavailable =
        |e: io::Error| rejection(&format!("`{}`", places.root.display()), &BundleError::Io(e));
    // Left by a job that was stopped here.
    clear(&places.root.join(INCOMING_DIR_NAME))
        .await
        .map_err(unavailable)?;
    let incoming = real_dir(&places.root, INCOMING_DIR_NAME).map_err(unavailable)?;
    let files = places.files.clone();
    for file in &command.files {
        bring_one(ctx, file, &incoming, &files)
            .await
            .map_err(|e| rejection(&format!("`{}`", file.name), &e))?;
    }
    clear(&incoming).await.map_err(unavailable)?;
    Ok(Some(files))
}

/// Where the files are that a job's setup got, maybe from an earlier version of the node.
pub(crate) fn brought(command: &StartJob, places: &Places, worktree: &Path) -> Option<PathBuf> {
    let name = &command.files.first()?.name;
    let earlier = EARLIER_PLACE
        .iter()
        .fold(worktree.to_path_buf(), |dir, name| dir.join(name));
    let moved = places.files.join(name).symlink_metadata().is_err()
        && earlier.join(name).symlink_metadata().is_ok();
    Some(if moved { earlier } else { places.files.clone() })
}

async fn bring_one(
    ctx: &Context,
    file: &JobFile,
    incoming: &Path,
    files: &Path,
) -> Result<(), BundleError> {
    let arrived = incoming.join(file.sha256.to_hex());
    let dest = files.join(&file.name);
    let units = dest.as_os_str().to_string_lossy().encode_utf16().count();
    if bundle::MAX_PATH_UNITS.is_some_and(|max| units > max) {
        return Err(BundleError::Invalid(format!(
            "`{}` is longer than programs accept without Windows long path support",
            dest.display()
        )));
    }
    fetch(ctx, file.sha256, file.size, &arrived).await?;
    clear(&dest).await?;
    if file.directory {
        return tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(&arrived)?;
            bundle::unpack(&bytes, &dest, bundle::MAX_PATH_UNITS, false)?;
            Ok(std::fs::remove_file(&arrived)?)
        })
        .await
        .unwrap_or_else(|e| Err(BundleError::Invalid(format!("unpacking failed: {e}"))));
    }
    std::fs::rename(&arrived, &dest)?;
    if file.executable {
        bundle::make_executable(&dest)?;
    }
    Ok(())
}

/// What the agent is told of the code and the files that came along.
pub(crate) fn instructions(command: &StartJob, files: Option<&Path>) -> String {
    let mut text = String::new();
    if let Some(code) = &command.code {
        text.push_str(&format!(
            "\n\n---\nThe code checked out is the working copy of whoever gave you this job, commit {}",
            code.commit
        ));
        if code.commit == code.base {
            text.push_str(". It may not be on the remote.\n");
        } else {
            text.push_str(&format!(
                ": {} with changes that are not committed. `git status` and `git diff` show them.\n",
                code.base
            ));
        }
        text.push_str(
            "The directory has a repository of its own, from which nothing can be pushed: whoever gave you this job gets what you \
             change in the code.\n",
        );
    }
    if let Some(dir) = files {
        text.push_str(&format!(
            "\n\n---\nThese files came along with the job, in `{}`:\n\n",
            dir.display()
        ));
        for file in &command.files {
            let kind = if file.directory { " (a directory)" } else { "" };
            text.push_str(&format!("- `{}`{kind}\n", file.name));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn link(target: &Path, at: &Path) {
        std::os::unix::fs::symlink(target, at).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn a_directory_is_made_once_and_never_through_something_else() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        for _ in 0..2 {
            assert_eq!(real_dir(dir.path(), "files")?, dir.path().join("files"));
        }
        std::fs::write(dir.path().join("out"), "x")?;
        assert!(real_dir(dir.path(), "out").is_err());
        Ok(())
    }

    /// What an earlier job left there does not lead the node elsewhere.
    #[cfg(unix)]
    #[tokio::test]
    async fn links_are_not_followed() -> io::Result<()> {
        let (dir, outside) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "mine")?;
        let files = dir.path().join("files");
        link(outside.path(), &files);
        assert!(real_dir(dir.path(), "files").is_err());
        clear(&files).await?;
        real_dir(dir.path(), "files")?;
        assert_eq!(std::fs::read_to_string(&victim)?, "mine");
        Ok(())
    }
}
