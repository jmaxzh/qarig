//! What jobs left on a node's disk (protocol 1.11): whether it may go, and what stays.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::commands::JobKey;
use super::open_enum_schema;
use crate::ids::{AttemptNo, JobId, LeaseEpoch, RepoName};

/// Asks whether a directory these attempts used may be removed. The node removes it only when
/// the answer is [`RemovalVerdict::Free`]; without one it stays. Latest-only, never queued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AskRemoval {
    /// Echoed in the answer.
    pub question: u64,
    /// The attempts that used the directory, all of this registration of the node.
    pub attempts: Vec<UsedBy>,
}

/// An attempt that used a directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsedBy {
    /// Its job.
    pub job: JobId,
    /// Its number.
    pub attempt: AttemptNo,
    /// Its lease epoch.
    pub lease_epoch: LeaseEpoch,
    /// Its job's key, if it came with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_key: Option<JobKey>,
}

/// The answer to `ask_removal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemovalAnswer {
    /// The `question` it answers.
    pub question: u64,
    /// What the hub knows.
    pub verdict: RemovalVerdict,
    /// The job that needs the directory, or that the hub does not know.
    #[serde(default)]
    pub job: Option<JobId>,
    /// How long ago the last of the attempts' jobs finished, by the hub's clock, in milliseconds. A node
    /// whose clock was wrong when it noted the end does not take it for older than that.
    #[serde(default)]
    pub ended_ms_ago: Option<u64>,
    /// The directories unfinished jobs name that may run on this node, as they were written. The node, which
    /// knows what a path leads to, keeps whatever overlaps one of them.
    #[serde(default)]
    pub directories: Vec<String>,
}

/// What the hub says of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RemovalVerdict {
    /// It knows every attempt, and no unfinished job goes on from one of them.
    Free,
    /// An unfinished job (`job`) belongs to the same series as one of them.
    Needed,
    /// It has no record of an attempt (`job`), so it cannot say who needs what that one left.
    Unknown,
    /// It cannot say now: it is finding out what it lost with a restored database.
    Later,
    /// A value of a later version. Only received, never sent; the directory stays.
    #[serde(other)]
    Other,
}

impl JsonSchema for RemovalVerdict {
    fn schema_name() -> Cow<'static, str> {
        "RemovalVerdict".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        open_enum_schema(
            "Whether a directory may be removed. Nodes keep it for every value but `free`.",
            &["free", "needed", "unknown", "later"],
        )
    }
}

/// Remove a directory of `storage.kept` that a person named, whatever its age, and although the
/// hub does not know its jobs or has not got their files. Everything else that keeps it
/// still does. The next `storage` says what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoveDirectory {
    /// Its path, as in `storage`.
    pub path: String,
}

/// What jobs left on the node. Sent after `welcome` and whenever the node has looked. Latest-only,
/// never queued.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    /// Where worktrees and the directories of series are.
    pub root: String,
    /// The bytes in them, as far as they were measured.
    pub used_bytes: u64,
    /// What is old enough to go, but stays (at most
    /// [`super::limits::MAX_KEPT_DIRECTORIES`]).
    pub kept: Vec<KeptDirectory>,
    /// How many more there are.
    #[serde(default)]
    pub more: u32,
    /// How large a directory with each repository gets (protocol 1.15; at most
    /// [`super::limits::MAX_LISTED_DIRECTORIES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<RepoSize>,
    /// The worktrees that are there, the latest first (protocol 1.15; at most
    /// [`super::limits::MAX_LISTED_DIRECTORIES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directories: Vec<JobDirectory>,
}

/// How large a directory with a repository gets on the node, with what jobs install and build in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoSize {
    /// The repository.
    pub name: RepoName,
    /// The bytes of the largest of the ones measured last, also when it is gone.
    pub bytes: u64,
}

/// A worktree on the node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct JobDirectory {
    /// The attempt that worked there last.
    pub lease_epoch: LeaseEpoch,
    /// The bytes in it, once they were counted after that attempt.
    pub bytes: Option<u64>,
}

/// The free bytes of the disk jobs work on, around an attempt (protocol 1.15). Whatever else wrote
/// there meanwhile counts too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct DiskUse {
    /// When the node began to prepare it.
    pub free_before: u64,
    /// When it had ended.
    pub free_after: u64,
}

/// A directory that is old enough to go, but stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct KeptDirectory {
    /// The directory on the node.
    pub path: String,
    /// The job it was made for.
    pub job: JobId,
    /// Why it stays.
    pub reason: String,
    /// The bytes in it, if they were measured.
    pub bytes: Option<u64>,
    /// Whether it is being removed because a person asked for it.
    #[serde(default)]
    pub removing: bool,
    /// Why it was not, the last time a person asked for it.
    #[serde(default)]
    pub refused: Option<String>,
}

/// The disk new jobs work on, in every heartbeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkDisk {
    /// Its free bytes.
    pub free_bytes: u64,
    /// Whether that is too little for new jobs (`[node] min_free_work_disk_bytes`). The hub gives the node
    /// none meanwhile; those that run go on.
    pub low: bool,
}
