use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use ts_rs::TS;

use super::views::{JobView, StepView, TaskView};
use crate::Sha256Digest;
use crate::domain::{
    CheckSpec, Dispatcher, Effort, JobFile, JobState, LocalCode, Requirements, SetupStep,
    WorkspaceSpec,
};
use crate::ids::{
    AgentName, AttemptNo, ClientRequestId, JobId, NodeName, ResourceName, SessionId, TaskId,
};
use crate::steps::StepKind;

/// The domain of [`DispatchRequest::idempotency_hash`].
pub const DISPATCH_HASH_DOMAIN: &str = "qarig dispatch v1";

/// `POST /api/v1/jobs`: dispatch a named agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DispatchRequest {
    /// The agent definition to use.
    pub agent: AgentName,
    /// The prompt (at most 512 KiB).
    pub prompt: String,
    /// A short title for the board; defaults to the prompt's first line.
    #[serde(default)]
    pub title: Option<String>,
    /// The task to join; defaults to the dispatcher's session, or a new task.
    #[serde(default)]
    pub task: Option<TaskId>,
    /// A title for the task when this dispatch creates it.
    #[serde(default)]
    pub task_title: Option<String>,
    /// Who dispatches.
    pub dispatcher: Dispatcher,
    /// Idempotency key: a repeated dispatch with the same key and the same request
    /// ([`DispatchRequest::idempotency_hash`]) returns the first job; the same key with a
    /// different request is `409 conflict`. Keys are global: use a UUID.
    #[serde(default)]
    pub client_request_id: Option<ClientRequestId>,
    /// Where the job runs.
    #[serde(deserialize_with = "WorkspaceSpec::deserialize_strict")]
    pub workspace: WorkspaceSpec,
    /// Run the job on this node only; `None` lets the hub choose. While the node is offline,
    /// busy or draining the job waits for it.
    #[serde(default)]
    pub node: Option<NodeName>,
    /// Requirements added to the definition's (resources and labels are united;
    /// platforms must agree).
    #[serde(default)]
    pub requires: Requirements,
    /// Timeout in seconds; `None` uses the hub's default.
    #[serde(default)]
    pub timeout_s: Option<u64>,
    /// What the job has to find out, one by one (at most 200, ids unique). The agent reports
    /// each result with its evidence, and the job's verdict follows from them.
    #[serde(default)]
    pub checks: Vec<CheckSpec>,
    /// The model for this job, instead of the definition's. `None` and none in the definition:
    /// the newest one the runtime picks on the machine (see `RuntimeView.automaticModel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort for this job, instead of the definition's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The code to test instead of a `ref`: a working directory of the dispatching machine.
    /// Only for a `git_worktree` workspace without `ref`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalCode>,
    /// Files and directories of the dispatching machine the agent gets, at most 32, each
    /// uploaded before (`PUT /api/v1/uploads/{sha256}`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<JobFile>,
    /// What is done in the job's directory before its agent starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<SetupRequest>,
}

/// Steps that run in a job's directory, without an agent, before its agent starts. They are a
/// job of their own (`JobView.setup`), which holds none of the job's devices. The agent starts
/// once all of them ended with exit code 0. When one fails, an agent is started to repair what kept
/// it from passing, and the steps go on ([`SetupRequest::repair`]); otherwise the job ends without
/// starting its agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupRequest {
    /// The steps, at most 32, one after the other. Either these or `of`.
    #[serde(default)]
    pub steps: Vec<SetupStep>,
    /// The same steps as those of this earlier job: one with a setup, or a setup itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<JobId>,
    /// How long all steps together may take, in seconds; `None`: two hours. It does not count
    /// towards the job's own timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    /// Whether an agent repairs the environment when a step fails: a job of its own in the same
    /// directory, with the job's agent but none of its devices. `None`: yes for an agent with
    /// `full-access`; others could not repair much, and `true` is refused for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<bool>,
}

impl SetupRequest {
    /// The setup that these arguments of a tool call or a command line stand for: `None` when
    /// none is given.
    pub fn given(
        steps: Vec<SetupStep>,
        of: Option<JobId>,
        timeout_s: Option<u64>,
        repair: Option<bool>,
    ) -> Option<Self> {
        (!steps.is_empty() || of.is_some() || timeout_s.is_some() || repair.is_some()).then_some(
            Self {
                steps,
                of,
                timeout_s,
                repair,
            },
        )
    }
}

impl DispatchRequest {
    /// The hash a repeated `clientRequestId` is compared by:
    /// `SHA-256("qarig dispatch v1" || 0x00 || canonical JSON of the request)` with
    /// [`crate::canonical_json`], computed over the request as received (no defaults
    /// filled in) without `dispatcher.turnId`, which changes from turn to turn when an
    /// orchestrator retries. `dispatcher.kind` and `dispatcher.sessionId` are kept, so
    /// another session that reuses a key gets a conflict instead of someone else's job. Of
    /// `local`, the bundle is left out.
    pub fn idempotency_hash(&self) -> Result<Sha256Digest, serde_json::Error> {
        let mut value = serde_json::to_value(self)?;
        if let Some(dispatcher) = value
            .get_mut("dispatcher")
            .and_then(serde_json::Value::as_object_mut)
        {
            dispatcher.remove("turnId");
        }
        forget_bundle(&mut value);
        Ok(Sha256Digest::of_json(DISPATCH_HASH_DOMAIN, &value))
    }
}

/// The domain of [`RunRequest::idempotency_hash`].
pub const RUN_HASH_DOMAIN: &str = "qarig run v1";

/// `POST /api/v1/commands`: run a command on a node, without an agent. The answer is a
/// [`DispatchResponse`]: the command is a job like any other, with the agent `command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunRequest {
    /// The program and its arguments. No shell reads them. With `in`, `files` or `save`, the
    /// node replaces `{files}` by the directory of the files that came along, `{out}` by the one
    /// for what the command makes, and `{out:N}` by that of job N, which this one goes on from.
    pub command: Vec<String>,
    /// Whether `command` is one string, a script for the shell the node's system always has:
    /// Windows PowerShell on Windows, `sh` elsewhere.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shell: bool,
    /// The node that runs it. Without it, and without `in`, the hub chooses one that has what the
    /// command needs and room on its disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeName>,
    /// Where it runs. Needed unless `in` is given.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "WorkspaceSpec::deserialize_strict_option"
    )]
    pub workspace: Option<WorkspaceSpec>,
    /// An ended job to go on from: on its node, in its directory as it is, with its files.
    /// Instead of `node` and `workspace`.
    #[serde(default, rename = "in", skip_serializing_if = "Option::is_none")]
    pub in_job: Option<JobId>,
    /// The code of the dispatching machine, with what is not pushed and not committed: into a
    /// directory of its own (`workspace` is a `git_worktree` without `ref`), or with `in` instead of
    /// the code that is there. What jobs changed there is kept first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalCode>,
    /// The directory in the repository to run in, names separated by `/`. Only with `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdirectory: Option<String>,
    /// Whether it installs something on the machine. One such command runs at a time on a node, and
    /// `NodeView.installed` lists them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub installs: bool,
    /// Whether it has the machine to itself (`Requirements.alone`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alone: bool,
    /// The room in GiB its new directory needs (`Requirements.room_gib`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_gib: Option<u32>,
    /// Files and directories of the dispatching machine that go along, as for a dispatch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<JobFile>,
    /// Files and directories to send back once the command ended, however it ended, at most 32:
    /// paths on the node, for example `{out}/result.json`. `JobView.saved` says what became of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub save: Vec<String>,
    /// What to find out with it, as for a dispatch. Nobody but the caller can tell: the exit code decides
    /// nothing, and each check counts as not tested until the caller says what it found
    /// ([`super::ReviewCheckRequest`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckSpec>,
    /// Whether `resources`, and the programs the commands leave open, stay with this command and those
    /// that go on from it (`in`) between two of them, until 15 minutes after the last one ended or `POST /jobs/{job}/release`. With `in` they
    /// and this are taken over from a job that has it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold: bool,
    /// A short title for the board; defaults to the command.
    #[serde(default)]
    pub title: Option<String>,
    /// The task to join, as for a dispatch.
    #[serde(default)]
    pub task: Option<TaskId>,
    /// Exclusive resources it needs, for example `screen`.
    #[serde(default)]
    pub resources: Vec<ResourceName>,
    /// Timeout in seconds; `None` uses the hub's default.
    #[serde(default)]
    pub timeout_s: Option<u64>,
    /// Idempotency key, as for a dispatch.
    #[serde(default)]
    pub client_request_id: Option<ClientRequestId>,
    /// Who runs it.
    pub dispatcher: Dispatcher,
}

impl RunRequest {
    /// The hash a repeated `clientRequestId` is compared by, like a dispatch's.
    pub fn idempotency_hash(&self) -> Result<Sha256Digest, serde_json::Error> {
        let mut value = serde_json::to_value(self)?;
        if let Some(dispatcher) = value["dispatcher"].as_object_mut() {
            dispatcher.remove("turnId");
        }
        forget_bundle(&mut value);
        Ok(Sha256Digest::of_json(RUN_HASH_DOMAIN, &value))
    }
}

/// Leaves the bundle of `local` out of a request that is hashed: the commit says what the code
/// is, and git may pack the same commit differently at another time.
pub(super) fn forget_bundle(request: &mut serde_json::Value) {
    if let Some(local) = request
        .get_mut("local")
        .and_then(serde_json::Value::as_object_mut)
    {
        local.remove("bundle");
        local.remove("bundleSize");
    }
}

/// The answer to a dispatch (`201 Created`, or `200 OK` when deduplicated).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct DispatchResponse {
    /// The job.
    pub job: JobId,
    /// The task it joined.
    pub task: TaskId,
    /// Its state.
    pub state: JobState,
    /// Whether `clientRequestId` matched an earlier dispatch, so no new job was created.
    pub deduplicated: bool,
    /// For a command that named no node: the one it runs on and why that one, for people.
    #[serde(default)]
    pub chosen: Option<String>,
    /// For a job that gets a new directory: the latest job of its task with the same repository whose directory is still
    /// there. Going on from that one uses it again.
    #[serde(default)]
    pub earlier: Option<EarlierDirectory>,
    /// For a job that goes on from one whose directory was removed for its age: what it is made again with.
    #[serde(default)]
    pub made_again: Option<MadeAgain>,
}

/// The directory of an earlier job, made again for one that goes on from it
/// (`DispatchResponse.madeAgain`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct MadeAgain {
    /// The job whose directory it was.
    pub job: JobId,
    /// The branch, tag or commit that is checked out; `None` for code that comes from the hub or the
    /// dispatching machine.
    #[serde(rename = "ref")]
    pub git_ref: Option<String>,
    /// How many setup steps run, all of them from the start.
    pub steps: u32,
    /// The files that came along with earlier jobs and are not kept any more.
    pub missing_files: Vec<String>,
}

/// A directory with the repository of a new job that an earlier job of its task left
/// (`DispatchResponse.earlier`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct EarlierDirectory {
    /// The job that worked there last.
    pub job: JobId,
    /// Its node.
    pub node: NodeName,
    /// The bytes in it, if they were counted.
    pub bytes: Option<u64>,
}

/// `POST /api/v1/jobs/{job}/stop` and `/cancel`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StopRequest {
    /// Why, for the record.
    #[serde(default)]
    pub reason: Option<String>,
    /// Who asks, filled in by the CLI and the MCP server like the dispatcher of a dispatch
    /// (recorded as `<kind>:<session id>`). The board's requests are recorded as `board`.
    #[serde(default)]
    pub by: Option<Dispatcher>,
    /// Whether to end the job although another session dispatched it. Without it such a request
    /// is refused with `conflict`, when both sessions are known.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other_session: bool,
}

/// The answer to stop and cancel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct JobActionResponse {
    /// The job after the request.
    pub job: JobView,
    /// Whether the request changed anything (`false` if the job had already finished or
    /// was already stopping).
    pub changed: bool,
}

/// Query of `GET /api/v1/jobs`, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct ListJobsQuery {
    /// Only jobs of this task.
    #[serde(default)]
    pub task: Option<TaskId>,
    /// Only jobs in this state.
    #[serde(default)]
    pub state: Option<JobState>,
    /// At most this many (default 50, at most 500).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Only jobs with a smaller id (paging).
    #[serde(default)]
    pub before: Option<JobId>,
}

/// A page of jobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct JobList {
    /// The jobs, newest first.
    pub jobs: Vec<JobView>,
    /// Pass as `before` to get the next page; `None` on the last page.
    pub next_before: Option<JobId>,
}

/// Query of `GET /api/v1/jobs/{job}/steps`, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct StepsQuery {
    /// The attempt; defaults to the latest.
    #[serde(default)]
    pub attempt: Option<AttemptNo>,
    /// Only steps with a higher `seq`.
    #[serde(default)]
    pub after_seq: Option<u64>,
    /// Only the last this many matching steps (still in order); `afterSeq` is then
    /// ignored.
    #[serde(default)]
    pub tail: Option<u32>,
    /// Only steps of these kinds, comma-separated (for example `message,error`).
    #[serde(default)]
    pub kinds: Option<StepKindList>,
    /// At most this many (default 200, at most 1000).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// A list of step kinds, written comma-separated in query strings
/// (`kinds=message,error`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepKindList(pub Vec<StepKind>);

impl fmt::Display for StepKindList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, kind) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            f.write_str(kind.as_str())?;
        }
        Ok(())
    }
}

impl std::str::FromStr for StepKindList {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.split(',')
            .filter(|part| !part.is_empty())
            .map(|part| StepKind::parse(part).ok_or_else(|| format!("unknown step kind `{part}`")))
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }
}

impl Serialize for StepKindList {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for StepKindList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<'de, str>::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

impl JsonSchema for StepKindList {
    fn schema_name() -> Cow<'static, str> {
        "StepKindList".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "Step kinds, comma-separated (for example `message,error`).",
            "type": "string",
            "pattern": "^([a-z_]+)(,[a-z_]+)*$"
        })
    }
}

impl TS for StepKindList {
    type WithoutGenerics = Self;
    type OptionInnerType = Self;

    fn name(_: &ts_rs::Config) -> String {
        "string".to_owned()
    }

    fn inline(cfg: &ts_rs::Config) -> String {
        Self::name(cfg)
    }
}

/// Query of `GET /api/v1/tasks`, most recent activity first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct ListTasksQuery {
    /// Only tasks created by this dispatching session (the board's `?s=` links).
    #[serde(default)]
    pub session: Option<SessionId>,
    /// The `nextBefore` of the previous page.
    #[serde(default)]
    pub before: Option<String>,
    /// At most this many (default 50, at most 500).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// A page of tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct TaskList {
    /// The tasks, most recent activity first.
    pub tasks: Vec<TaskView>,
    /// An opaque cursor: pass it as `before` to get the next page; `None` on the last
    /// page.
    pub next_before: Option<String>,
}

/// A page of steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
pub struct StepList {
    /// The steps, in order.
    pub steps: Vec<StepView>,
    /// Pass as `afterSeq` to get the next page; `None` when there are no more steps yet.
    pub next_after_seq: Option<u64>,
}
