use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::Sha256Digest;

/// The most files and directories that go with one job.
pub const MAX_JOB_FILES: usize = 32;

/// The largest file that goes with a job, also the bundle of [`LocalCode`].
pub const MAX_JOB_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The most commits the bundle of [`LocalCode`] may build on.
pub const MAX_REQUIRED_COMMITS: usize = 64;

/// The most changed files [`LocalChanges`] names.
pub const MAX_CHANGED_FILES: usize = 100;

/// The ref a bundle of [`LocalCode`] carries its commit under.
pub const SNAPSHOT_REF: &str = "refs/qarig/snapshot";

/// The ref the bundle of changed code carries the commit under that was sent along.
pub const CHANGES_SENT_REF: &str = "refs/qarig/changes/sent";

/// The ref it carries a commit under of every file as the job left it. Below it are the job's own
/// branches (`refs/qarig/changes/heads/`) and stashes (`refs/qarig/changes/stash/`).
pub const CHANGES_NOW_REF: &str = "refs/qarig/changes/now";

/// What git says to whoever pushes from a directory with code that was sent along: pushing leads
/// nowhere, and this is the name of that place. Nothing in it may look like an address.
pub const NO_PUSH: &str = "./qarig: test machines do not push. Push on the machine you work on";

/// The words of [`NO_PUSH`] to look for in what a command printed.
pub const NO_PUSH_WORDS: &str = "test machines do not push";

/// A file a job changed in the code that was sent along.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    /// Its path in the repository, names separated by `/`. Written by the machine.
    pub path: String,
    /// What became of it.
    pub change: ChangeKind,
}

/// What a job did to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ChangeKind {
    /// It is new.
    Added,
    /// Its content or its mode is another one.
    Modified,
    /// It is gone.
    Deleted,
    /// A kind this version does not know. Read only.
    #[serde(other)]
    Other,
}

/// A file or directory of the dispatching machine that goes with a job into the job's
/// worktree. Its content was uploaded before the dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct JobFile {
    /// Its name: one path component that means the same file on every platform.
    pub name: String,
    /// The digest of the content; of a directory, of its archive (POSIX `ustar`).
    pub sha256: Sha256Digest,
    /// The size of the content or the archive in bytes.
    pub size: u64,
    /// Whether it is a directory.
    #[serde(default)]
    pub directory: bool,
    /// Whether it is a program (Unix; the archive says so of the files of a directory).
    #[serde(default)]
    pub executable: bool,
}

/// The code of a working directory on the dispatching machine as it was at dispatch, with
/// what is not pushed and not committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalCode {
    /// The commit to check out: the one checked out there or, with uncommitted changes, a
    /// commit made of them on top of it that is on no branch. The same content always gives
    /// the same commit.
    pub commit: String,
    /// The commits the bundle builds on; nodes get them from the repository's remote.
    pub requires: Vec<String>,
    /// The digest of the uploaded git bundle, which holds the commit as [`SNAPSHOT_REF`].
    pub bundle: Sha256Digest,
    /// Its size in bytes.
    pub bundle_size: u64,
    /// What the code is, for people.
    pub changes: LocalChanges,
}

/// How [`LocalCode`] differs from what is pushed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalChanges {
    /// The commit that was checked out.
    pub base: String,
    /// Its branch, if it was one.
    pub branch: Option<String>,
    /// How many commits up to `base` were not pushed.
    pub unpushed_commits: u32,
    /// The files with changes that were not committed, at most [`MAX_CHANGED_FILES`].
    pub changed_files: Vec<String>,
    /// How many there are.
    pub changed_count: u32,
}
