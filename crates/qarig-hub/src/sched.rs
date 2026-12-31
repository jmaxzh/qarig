//! Scheduling (architecture §5): requirement matching, the assignment pass that turns
//! queued jobs into attempts with leases, and the periodic checks (nodes offline beyond
//! `lost_after_s`, quiet jobs, timeouts).
//!
//! Requirement matching is pure ([`failed_requirements`], [`unsatisfiable`],
//! [`availability`]) so it can be tested without a database.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use qarig_protocol::api::{
    AttentionKind, MissingRequirement, QuotaState, RequirementKind, RoomNeeded, WaitReason,
    WaitingFor,
};
use qarig_protocol::config::mcp_url_allowed;
use qarig_protocol::domain::{
    Effort, JobState, Outcome, Permissions, Platform, Requirements, ResolvedAgentDef, RuntimeId,
    WorkspaceSpec,
};
use qarig_protocol::ids::{JobId, Label, NodeName, ResourceName};
use qarig_protocol::node::limits::MAX_COMMANDS;
use qarig_protocol::node::{
    NodeInfo, RejectHandling, RejectReason, ResourceState, RuntimeInfo, StopReason,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::LOCAL_NODE_NAME;
use crate::core::{Core, Effects, Fail};
use crate::node::reconcile;
use crate::quota::Quota;
use crate::store::{self, JobCore};
use crate::util::{enum_str, i64_of, now_ms, parse_enum, ts, u64_of};

/// Priority of the hub's own machine when `[nodes.local]` does not set one: below every
/// other node (architecture §5).
pub(crate) const LOCAL_DEFAULT_PRIORITY: i32 = -100;

/// Slack the hub adds to a job's timeout before it stops the job itself (the node
/// enforces the timeout from process start; the hub only backs it up).
const TIMEOUT_SLACK_MS: i64 = 30_000;

/// The wait after the second temporary rejection of a job by a node in a row before the
/// job is offered to that node again; it doubles with every further one (protocol §7.3).
const RETRY_WAIT_FIRST_MS: i64 = 15_000;

/// The longest wait after temporary rejections in a row.
const RETRY_WAIT_MAX_MS: i64 = 600_000;

/// What a node offers, from its latest `node_info` and the hub's configuration.
#[derive(Debug, Clone)]
pub(crate) struct NodeCaps {
    /// The node.
    pub name: String,
    /// Its latest `node_info`; `None` if it never connected.
    pub info: Option<NodeInfo>,
    /// Its labels plus those from `[nodes.<name>]`.
    pub labels: Vec<Label>,
    /// Its scheduling priority.
    pub priority: i32,
}

/// What a job needs from a node.
#[derive(Debug, Clone)]
pub(crate) struct Needs {
    /// The runtime.
    pub runtime: RuntimeId,
    /// The permission level.
    pub permissions: Permissions,
    /// The merged requirements.
    pub requires: Requirements,
    /// Commands of the definition's stdio MCP servers, each once.
    pub mcp_commands: Vec<String>,
    /// The definition's stdio MCP servers: command and arguments.
    pub mcp_servers: Vec<(String, Vec<String>)>,
    /// URLs of the definition's streamable HTTP MCP servers, each once.
    pub mcp_urls: Vec<String>,
    /// The `${node:NAME}` secrets the definition's MCP servers refer to, each once.
    pub mcp_secrets: Vec<String>,
    /// The definition's skills, by name.
    pub skills: Vec<String>,
    /// Whether the definition runs with the node's own Codex plugins.
    pub user_plugins: bool,
    /// The directory of a directory workspace.
    pub directory: Option<String>,
    /// The registered repository of a repository workspace.
    pub repo: Option<String>,
    /// Whether the job works in a directory of its own with it, not in the owner's.
    pub own_directory: bool,
    /// The only node that may run the job, if the dispatch named one.
    pub node: Option<String>,
    /// Whether the job has checks to report on.
    pub checks: bool,
    /// Whether the job goes on from an earlier one.
    pub continues: bool,
    /// Whether the directory of that one is gone and has to be made again.
    pub again: bool,
    /// Whether code or files of the dispatching machine go along with the job.
    pub files: bool,
    /// Whether it needs the directory of a series: files go somewhere else than into a worktree
    /// of its own, or a command sends files back or goes on from an earlier job.
    pub series: bool,
    /// A command with code of the dispatching machine: it gets a repository of its own.
    pub code_changes: bool,
    /// It installs something on the node: one such command at a time.
    pub installs: bool,
    /// Whether it is a command, not an agent.
    pub command: bool,
    /// The series it belongs to, which may hold devices; `None` for a job that is not made yet.
    pub of_series: Option<u64>,
    /// Whether steps run before the agent starts, on the same node.
    pub setup: bool,
    /// Whether only those steps are to start now: they need none of the devices, nor a place
    /// among the agents.
    pub setup_only: bool,
    /// The definition's model; `None`: the one the node's runtime picks.
    pub model: Option<String>,
    /// The definition's effort.
    pub effort: Option<Effort>,
    /// Whether the node must list the model. A model that only the configuration names may be
    /// one the CLI does not list.
    pub model_listed: bool,
    /// Whether the model must take the effort, when the node lists the model.
    pub effort_listed: bool,
}

impl Needs {
    /// The needs of a definition with merged requirements, a workspace and the node the
    /// dispatch named.
    pub(crate) fn new(
        def: &ResolvedAgentDef,
        requires: Requirements,
        workspace: &WorkspaceSpec,
        node: Option<&str>,
    ) -> Self {
        let mcp_servers: Vec<(String, Vec<String>)> = def
            .mcp
            .values()
            .filter_map(|server| {
                server
                    .command
                    .clone()
                    .map(|command| (command, server.args.clone()))
            })
            .collect();
        let mut mcp_commands: Vec<String> = mcp_servers.iter().map(|(c, _)| c.clone()).collect();
        mcp_commands.sort();
        mcp_commands.dedup();
        let mut mcp_urls: Vec<String> = def.mcp.values().filter_map(|s| s.url.clone()).collect();
        mcp_urls.sort();
        mcp_urls.dedup();
        let mut mcp_secrets: Vec<String> = def
            .mcp
            .values()
            .flat_map(|server| server.secret_names())
            .map(str::to_owned)
            .collect();
        mcp_secrets.sort();
        mcp_secrets.dedup();
        Self {
            runtime: def.runtime.clone(),
            permissions: def.permissions,
            requires,
            mcp_commands,
            mcp_servers,
            mcp_urls,
            mcp_secrets,
            skills: def.skills.iter().map(|skill| skill.name.clone()).collect(),
            user_plugins: def.user_plugins,
            directory: match workspace {
                WorkspaceSpec::Directory { path } => Some(path.clone()),
                _ => None,
            },
            repo: workspace.repo().map(ToString::to_string),
            own_directory: matches!(workspace, WorkspaceSpec::GitWorktree { .. }),
            node: node.map(str::to_owned),
            checks: false,
            continues: false,
            again: false,
            files: false,
            series: false,
            code_changes: false,
            installs: false,
            command: def.runtime == RuntimeId::Command,
            of_series: None,
            setup: false,
            setup_only: false,
            model: def.model.clone(),
            effort: def.effort.clone(),
            model_listed: false,
            effort_listed: false,
        }
    }

    /// Asks for a node that is known to have the model, if there is one among `nodes`.
    fn prefer_listed_model(&mut self, nodes: &[NodeCaps]) {
        self.model_listed = self.model.is_some();
        self.effort_listed = self.effort.is_some();
        if unsatisfiable(nodes, self).is_some() {
            self.model_listed = false;
            self.effort_listed = false;
        }
    }

    /// Whether the job works in a directory that an earlier job or its setup made.
    fn goes_on(&self) -> bool {
        (self.continues && !self.again) || (self.setup && !self.setup_only)
    }

    /// Whether it makes nothing of its own, so that it may run on a full disk: it may be what clears it.
    fn makes_nothing(&self) -> bool {
        self.goes_on() || (self.command && self.repo.is_none())
    }

    /// The bytes its new directory takes on a node, if it gets one.
    fn room(&self, state: &NodeState) -> Option<u64> {
        let repo = self
            .repo
            .as_ref()
            .filter(|_| self.own_directory && !self.goes_on())?;
        Some(crate::room::needed(
            self.requires.room_gib,
            repo,
            &state.repo_bytes,
            state.unknown_room,
        ))
    }

    /// The model and effort, as a requirement's value.
    fn model_text(&self) -> String {
        match (&self.model, &self.effort) {
            (Some(model), Some(effort)) => format!("{model} with effort {effort}"),
            (Some(model), None) => model.clone(),
            (None, Some(effort)) => format!("effort {effort}"),
            (None, None) => String::new(),
        }
    }

    /// Whether a runtime of a node has the model and the model takes the effort. A node that
    /// does not know its models may have it.
    fn model_offered(&self, runtime: &RuntimeInfo) -> bool {
        if runtime.models.is_empty() {
            return true;
        }
        let Some(id) = self.model.as_ref().or(runtime.automatic_model.as_ref()) else {
            return true;
        };
        match runtime.models.iter().find(|m| m.id == *id) {
            None => !self.model_listed,
            Some(model) => {
                !self.effort_listed
                    || model.efforts.is_empty()
                    || self
                        .effort
                        .as_ref()
                        .is_none_or(|effort| model.efforts.contains(effort))
            }
        }
    }

    /// Every requirement as `(kind, value)`.
    fn all(&self) -> Vec<(RequirementKind, String)> {
        let mut all = Vec::new();
        if let Some(node) = &self.node {
            all.push((RequirementKind::Node, node.clone()));
        }
        // A command needs no agent, nor a level that limits one.
        if self.command {
            all.push((RequirementKind::Commands, "allowed".to_owned()));
        } else {
            all.push((RequirementKind::Runtime, self.runtime.to_string()));
            all.push((RequirementKind::Permissions, enum_str(&self.permissions)));
        }
        if self.setup {
            all.push((RequirementKind::Commands, "allowed".to_owned()));
            all.push((RequirementKind::Setup, "steps".to_owned()));
        }
        for resource in &self.requires.resources {
            all.push((RequirementKind::Resource, resource.to_string()));
        }
        if let Some(platform) = self.requires.platform {
            all.push((RequirementKind::Platform, enum_str(&platform)));
        }
        for label in &self.requires.labels {
            all.push((RequirementKind::Label, label.to_string()));
        }
        for command in &self.mcp_commands {
            all.push((RequirementKind::McpCommand, command.clone()));
        }
        for url in &self.mcp_urls {
            all.push((RequirementKind::McpUrl, url.clone()));
        }
        for secret in &self.mcp_secrets {
            all.push((RequirementKind::McpSecret, secret.clone()));
        }
        for skill in &self.skills {
            all.push((RequirementKind::Skills, skill.clone()));
        }
        if self.user_plugins {
            all.push((RequirementKind::UserPlugins, self.runtime.to_string()));
        }
        if let Some(directory) = &self.directory {
            all.push((RequirementKind::Workspace, directory.clone()));
        }
        if let Some(repo) = &self.repo {
            all.push((RequirementKind::Repo, repo.clone()));
        }
        if self.checks {
            all.push((RequirementKind::Checks, "reported".to_owned()));
        }
        if self.continues {
            all.push((RequirementKind::Continue, "earlier job".to_owned()));
        }
        if self.files {
            all.push((
                RequirementKind::Files,
                "of the dispatching machine".to_owned(),
            ));
        }
        if self.series {
            all.push((RequirementKind::Series, "files in and out".to_owned()));
        }
        if self.code_changes {
            all.push((RequirementKind::CodeChanges, "kept".to_owned()));
        }
        if self.model_listed || self.effort_listed {
            all.push((RequirementKind::Model, self.model_text()));
        }
        all
    }
}

/// Whether `node` satisfies one requirement. A node that never reported its
/// information may satisfy anything except being another node than the one named, and
/// having a repository, which must have been reported: a misspelt name would otherwise
/// queue the job for good.
fn satisfies(node: &NodeCaps, kind: RequirementKind, value: &str, needs: &Needs) -> bool {
    if kind == RequirementKind::Node {
        // The name the hub derived from the node's token, not one the node reports.
        return node.name == value;
    }
    let Some(info) = &node.info else {
        return kind != RequirementKind::Repo;
    };
    match kind {
        RequirementKind::Runtime => {
            info.allowed_runtimes.contains(&needs.runtime)
                && info
                    .runtimes
                    .iter()
                    .any(|r| r.runtime == needs.runtime && r.installed)
        }
        RequirementKind::Resource => info.resources.iter().any(|r| r.name.as_str() == value),
        RequirementKind::Platform => info.os.platform.is_some_and(|p| enum_str(&p) == value),
        RequirementKind::Label => node.labels.iter().any(|l| l.as_str() == value),
        RequirementKind::Permissions => needs.permissions.within(info.max_permissions),
        // Every server started with this command, with its arguments, must be allowed.
        RequirementKind::McpCommand => needs
            .mcp_servers
            .iter()
            .filter(|(command, _)| command == value)
            .all(|(command, args)| info.mcp_commands.iter().any(|e| e.allows(command, args))),
        // Compared after parsing, as the node does: text that only starts the same fails.
        RequirementKind::McpUrl => mcp_url_allowed(&info.mcp_urls, value),
        RequirementKind::McpSecret => info.mcp_secrets.iter().any(|s| s == value),
        // The node runs skills for the runtime; a node of protocol 1.0 reports no
        // capabilities and runs none.
        RequirementKind::Skills => info
            .runtimes
            .iter()
            .any(|r| r.runtime == needs.runtime && r.capabilities.is_some_and(|c| c.skills)),
        // A node of protocol 1.1 reports nothing: it would ignore the definition's
        // `userPlugins` and run the job without them.
        RequirementKind::UserPlugins => info.user_plugins,
        // A node of protocol 1.2 would ignore them and report nothing.
        RequirementKind::Checks => info.checks,
        // A node of protocol 1.3 would start the job afresh.
        RequirementKind::Continue => info.continues,
        // A node of protocol 1.4 would test other code and say nothing of the files.
        RequirementKind::Files => info.files,
        // A node of protocol 1.7 runs none.
        RequirementKind::Commands => info.commands,
        // A node of protocol 1.8 would start the agent in a new worktree.
        RequirementKind::Setup => info.setup,
        // A node of protocol 1.9 would ignore what is to be sent back.
        RequirementKind::Series => info.series,
        // A node of protocol 1.12 would let the command push, and keep nothing.
        RequirementKind::CodeChanges => info.code_changes,
        RequirementKind::Model => info
            .runtimes
            .iter()
            .any(|r| r.runtime == needs.runtime && needs.model_offered(r)),
        // A node of protocol 1.1 reports none.
        RequirementKind::Repo => info.repos.iter().any(|repo| repo.name.as_str() == value),
        RequirementKind::Workspace => {
            let insensitive = matches!(info.os.platform, Some(Platform::Windows | Platform::Macos));
            info.workspace_roots
                .iter()
                .any(|root| path_within(value, root, insensitive))
        }
        _ => true,
    }
}

/// The requirements `node` does not satisfy.
pub(crate) fn failed_requirements(
    node: &NodeCaps,
    needs: &Needs,
) -> Vec<(RequirementKind, String)> {
    needs
        .all()
        .into_iter()
        .filter(|(kind, value)| !satisfies(node, *kind, value, needs))
        .collect()
}

/// `None` when some known node can satisfy every requirement; otherwise the
/// requirements that some node fails, each with the nodes that do satisfy it. With no
/// known node at all, every requirement is missing.
pub(crate) fn unsatisfiable(nodes: &[NodeCaps], needs: &Needs) -> Option<Vec<MissingRequirement>> {
    if nodes
        .iter()
        .any(|n| failed_requirements(n, needs).is_empty())
    {
        return None;
    }
    let missing = needs
        .all()
        .into_iter()
        .filter(|(kind, value)| {
            nodes.iter().any(|n| !satisfies(n, *kind, value, needs)) || nodes.is_empty()
        })
        .map(|(kind, value)| MissingRequirement {
            requirement: kind,
            nodes_with_it: nodes
                .iter()
                .filter(|n| satisfies(n, kind, &value, needs))
                .map(|n| NodeName::new(n.name.clone()))
                .collect(),
            value,
        })
        .collect();
    Some(missing)
}

/// Whether `path` lies at or below `root`, compared lexically (`/` and `\` alike, no
/// trailing separators; case-insensitively on Windows and macOS). The node checks again
/// on the resolved path.
pub(crate) fn path_within(path: &str, root: &str, case_insensitive: bool) -> bool {
    let norm = |p: &str| {
        let mut p = p.replace('\\', "/");
        // Windows' verbatim forms, which a node may report for its roots.
        if let Some(rest) = p.strip_prefix("//?/UNC/") {
            p = format!("//{rest}");
        } else if let Some(rest) = p.strip_prefix("//?/")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            p = rest.to_owned();
        }
        while p.len() > 1 && p.ends_with('/') {
            p.pop();
        }
        if case_insensitive {
            p.to_lowercase()
        } else {
            p
        }
    };
    let (path, root) = (norm(path), norm(root));
    if root.is_empty() {
        return false;
    }
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|rest| rest.starts_with('/') || root.ends_with('/'))
}

/// The dynamic state of a node in one scheduling pass.
#[derive(Debug, Clone, Default)]
pub(crate) struct NodeState {
    /// Connected, authenticated, compatible and reconciled.
    pub ready: bool,
    /// Connected at all.
    pub online: bool,
    /// Taking new work (enabled).
    pub accepts: bool,
    /// Draining (`qarig node drain`).
    pub draining: bool,
    /// Forgotten (`qarig node forget`).
    pub forgotten: bool,
    /// When it was registered, the last time if it was forgotten before.
    pub registered_at_ms: i64,
    /// The quota of its agent accounts, by runtime; one without an entry is not known.
    pub quota: BTreeMap<RuntimeId, Quota>,
    /// Live attempts of agents on it.
    pub running: u32,
    /// Commands that run on it.
    pub commands: u32,
    /// Resources with an unreleased lease, and the job holding each.
    pub leased: HashMap<String, u64>,
    /// Resources that stay with a series of commands.
    pub held: HashMap<String, crate::holds::Holder>,
    /// Resource states from its latest heartbeat and the probe results since
    /// ([`crate::core::NodeLive::take_heartbeat_resources`]).
    pub resources: HashMap<String, (ResourceState, Option<u64>)>,
    /// The resources that are busy because the screen is locked.
    pub locked: HashSet<String>,
    /// Whether the disk its jobs work on is nearly full.
    pub disk_low: bool,
    /// The free bytes of that disk, if the node says.
    pub free_bytes: Option<u64>,
    /// How large a directory with each repository gets there, as far as it was measured.
    pub repo_bytes: HashMap<String, u64>,
    /// How large one gets that was not.
    pub unknown_room: u64,
    /// The room kept for jobs that were started there, by series.
    pub claims: HashMap<u64, crate::room::Claim>,
    /// Whether a command runs on it that installs something.
    pub installing: bool,
    /// The oldest job that runs on it, whatever it is.
    pub oldest: Option<u64>,
    /// The job it is kept for ([`Requirements::alone`]): the one that runs there, or in this pass the
    /// first one that waits only for what still runs there.
    pub kept_for: Option<u64>,
    /// When its latest heartbeat or probe result arrived.
    pub last_heartbeat_ms: i64,
    /// When its `node_info` last changed.
    pub info_changed_ms: i64,
    /// When the hub last reconciled the attempts it reports.
    pub reconciled_at_ms: i64,
}

/// A rejection of a job by a node.
#[derive(Debug, Clone)]
pub(crate) struct PastRejection {
    /// The node.
    pub node: String,
    /// Why.
    pub reason: RejectReason,
    /// When (hub clock).
    pub at_ms: i64,
    /// For a temporary reason, how many temporary rejections of the job by this node in a
    /// row end with this one (1 for the first); 0 for other reasons.
    pub in_a_row: u32,
}

/// How long after the latest of `in_a_row` temporary rejections of a job by one node the
/// job waits before it is offered to that node again, on top of waiting for the node's
/// next heartbeat or probe result: nothing after the first, 15 s after the second,
/// doubling with each further one, at most 10 minutes (protocol §7.3). A node that stays
/// busy or short of disk space would otherwise get the job, and reject it, at every
/// heartbeat. The scheduler's pass every second ([`run`]) offers the job once the wait
/// has passed.
pub(crate) fn retry_wait_ms(in_a_row: u32) -> i64 {
    match in_a_row.checked_sub(2) {
        None => 0,
        Some(doublings) => RETRY_WAIT_FIRST_MS
            .saturating_mul(1 << doublings.min(16))
            .min(RETRY_WAIT_MAX_MS),
    }
}

/// Whether a past rejection still keeps the node away from the job at `now` (hub clock;
/// protocol §7.3).
pub(crate) fn excluded_by(rejection: &PastRejection, state: &NodeState, now: i64) -> bool {
    match rejection.reason.handling() {
        RejectHandling::ExcludeNode => state.info_changed_ms <= rejection.at_ms,
        RejectHandling::Reconcile => state.reconciled_at_ms <= rejection.at_ms,
        _ => {
            state.last_heartbeat_ms <= rejection.at_ms
                || now < rejection.at_ms + retry_wait_ms(rejection.in_a_row)
        }
    }
}

/// The node that rejected the job with `stale_epoch` and has not been reconciled since,
/// if any. Such a job is offered to no node until then (protocol §7.3): the node knows a
/// later attempt of it, which reconciliation adopts if it still runs. A node forgotten since,
/// also when its name was registered again, is never reconciled and is not waited for.
pub(crate) fn awaiting_reconciliation<'a>(
    rejections: &'a [PastRejection],
    states: &HashMap<String, NodeState>,
    now: i64,
) -> Option<&'a str> {
    rejections
        .iter()
        .find(|r| {
            r.reason.handling() == RejectHandling::Reconcile
                && states.get(&r.node).is_none_or(|state| {
                    !state.forgotten
                        && state.registered_at_ms <= r.at_ms
                        && excluded_by(r, state, now)
                })
        })
        .map(|r| r.node.as_str())
}

/// Whether `node` rejected the job with `stale_epoch` after the hub last reconciled the
/// attempts it reports (at `reconciled_at_ms`, hub clock): one of the signs that the hub
/// lost state, without which it adopts no attempt it does not know (protocol §7.2). The
/// same rejection keeps the job from every node until then ([`awaiting_reconciliation`]).
pub(crate) fn stale_epoch_since(
    rejections: &[PastRejection],
    node: &str,
    reconciled_at_ms: i64,
) -> bool {
    rejections.iter().any(|r| {
        r.node == node
            && r.reason.handling() == RejectHandling::Reconcile
            && reconciled_at_ms <= r.at_ms
    })
}

/// Whom a check of lasting requirements ([`meets_lasting_requirements`]) is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeNow {
    /// A connected node reporting its attempts: an attempt the check refuses is revoked,
    /// so the node stops it. The node must be enabled, and its labels count.
    Connected,
    /// A node that showed lost state and stayed offline beyond `lost_after_s`: the
    /// attempts it reported are recorded so that they end as `lost`, and one the check
    /// refuses goes to another node while this one may still run it. So the check asks
    /// only what the node's latest `node_info` lets it run: whether it is enabled now, and
    /// labels, which only steer where the scheduler sends jobs and may have changed since
    /// the node took the job, do not count.
    Gone,
}

/// Whether `node`, by its latest `node_info` and the hub's configuration, meets the
/// requirements of `job` that do not change from moment to moment: the scheduler's
/// matching ([`failed_requirements`]: the node the dispatch named, runtime, resources
/// present, platform, labels, permissions, MCP commands, URLs and secrets, skills, user
/// plugins, workspace roots, repository) without free
/// capacity, busy or leased resources, login state and past rejections; for a node that
/// is gone, without labels and whether it is enabled ([`NodeNow::Gone`]). A node that
/// never reported its information meets nothing here. The check bounds which queued
/// jobs a node's report can take over or end.
pub(crate) fn meets_lasting_requirements(
    core: &Core,
    conn: &Connection,
    node: &str,
    job: &JobCore,
    now: NodeNow,
) -> Result<bool, Fail> {
    let row: Option<(bool, bool, Option<String>)> = conn
        .query_row(
            "SELECT local, enabled, info_json FROM nodes WHERE name = ?1",
            [node],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? != 0,
                    r.get::<_, i64>(1)? != 0,
                    r.get(2)?,
                ))
            },
        )
        .optional()?;
    let Some((local, enabled, Some(info_json))) = row else {
        return Ok(false);
    };
    if now == NodeNow::Connected && !enabled {
        return Ok(false);
    }
    let Ok(info) = serde_json::from_str::<NodeInfo>(&info_json) else {
        return Ok(false);
    };
    let Some(needs) = job_needs(conn, job)? else {
        return Ok(false);
    };
    let caps = node_caps(core, node.to_owned(), local, Some(info));
    Ok(failed_requirements(&caps, &needs)
        .iter()
        .all(|(kind, _)| now == NodeNow::Gone && *kind == RequirementKind::Label))
}

/// Whether `node` may have run `job` without this database knowing: whether it met the job's
/// requirements, labels apart (they steer where jobs go and may have changed), by anything it
/// reported to offer since the job was dispatched. What a node offers that never reported it
/// is not known, so it may have run any job that did not name another.
pub(crate) fn may_have_run(
    core: &Core,
    conn: &Connection,
    node: &str,
    job: &JobCore,
) -> Result<bool, Fail> {
    let Some(needs) = job_needs(conn, job)? else {
        return Ok(true);
    };
    if needs.node.as_deref().is_some_and(|named| named != node) {
        return Ok(false);
    }
    let mut stmt = conn.prepare(
        "SELECT s.taken_at_ms <= j.queued_at_ms, s.info_json
           FROM node_snapshots s, jobs j WHERE s.node = ?1 AND j.id = ?2
          ORDER BY s.taken_at_ms DESC, s.id DESC",
    )?;
    let mut rows = stmt.query(params![node, i64_of(job.id)])?;
    let mut reported = false;
    while let Some(row) = rows.next()? {
        reported = true;
        let Ok(info) = serde_json::from_str::<NodeInfo>(&row.get::<_, String>(1)?) else {
            return Ok(true);
        };
        let caps = node_caps(core, node.to_owned(), false, Some(info));
        if failed_requirements(&caps, &needs)
            .iter()
            .all(|(kind, _)| *kind == RequirementKind::Label)
        {
            return Ok(true);
        }
        // What it offered when the job was dispatched; older reports do not matter.
        if row.get(0)? {
            break;
        }
    }
    Ok(!reported)
}

/// Whether a lasting rejection keeps the node away from the job.
pub(crate) fn lastingly_excluded(rejection: &PastRejection, state: &NodeState) -> bool {
    rejection.reason.handling() == RejectHandling::ExcludeNode
        && state.info_changed_ms <= rejection.at_ms
}

/// Why a statically capable node cannot take a job now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Block {
    /// Offline or not reconciled yet.
    Offline,
    /// Not taking new work.
    Paused,
    /// Draining until `node resume`.
    Draining,
    /// The account of the job's runtime is out of quota, until then if known.
    Quota(Option<i64>),
    /// At `max_parallel`.
    Capacity,
    /// Kept for that job, which has the machine to itself.
    Reserved(u64),
    /// The job wants the machine to itself and nothing else keeps it: other jobs still run there,
    /// that one among them.
    Others(Option<u64>),
    /// A resource is leased or busy.
    Resource(String, Option<u64>),
    /// The resource is the desktop, and its screen is locked.
    Locked(String),
    /// The agent is not logged in.
    LoggedOut,
    /// The disk its jobs work on is nearly full.
    DiskLow,
    /// It has too little room for the job's directory.
    Room(RoomNeeded),
    /// It would have, but that is kept for jobs that were started before: that one among them.
    RoomKept(RoomNeeded, u64),
    /// It rejected the job and has not reported a change since, or the wait after
    /// temporary rejections in a row ([`retry_wait_ms`]) has not passed yet.
    Rejected,
}

/// Whether a statically capable node can take a job at `now` (hub clock).
pub(crate) fn availability(
    caps: &NodeCaps,
    state: &NodeState,
    needs: &Needs,
    rejections: &[PastRejection],
    now: i64,
) -> Result<(), Block> {
    // Before "offline": a node that is down for an upgrade needs `node resume` as well.
    if state.draining {
        return Err(Block::Draining);
    }
    if !state.ready {
        return Err(Block::Offline);
    }
    if !state.accepts {
        return Err(Block::Paused);
    }
    // Before a rejection, which is the same said without a reason.
    let runs_when_full = caps.info.as_ref().is_some_and(|info| info.runs_when_full);
    if state.disk_low && !(runs_when_full && needs.makes_nothing()) {
        return Err(Block::DiskLow);
    }
    if let (Some(needed_bytes), Some(free_bytes)) = (needs.room(state), state.free_bytes) {
        let others: Vec<&crate::room::Claim> = state
            .claims
            .iter()
            .filter(|(series, _)| needs.of_series != Some(**series))
            .map(|(_, claim)| claim)
            .collect();
        let kept_bytes = others
            .iter()
            .fold(0u64, |sum, claim| sum.saturating_add(claim.bytes));
        let room = RoomNeeded {
            needed_bytes,
            free_bytes,
            kept_bytes,
        };
        if free_bytes < needed_bytes {
            return Err(Block::Room(room));
        }
        if let Some(first) = others.iter().map(|claim| claim.job).min()
            && free_bytes.saturating_sub(kept_bytes) < needed_bytes
        {
            return Err(Block::RoomKept(room, first));
        }
    }
    if rejections
        .iter()
        .any(|r| r.node == caps.name && excluded_by(r, state, now))
    {
        return Err(Block::Rejected);
    }
    if let Some(info) = &caps.info
        && info
            .runtimes
            .iter()
            .any(|r| r.runtime == needs.runtime && r.logged_in == Some(false))
    {
        return Err(Block::LoggedOut);
    }
    if let Some(quota) = state.quota.get(&needs.runtime)
        && quota.state == QuotaState::Exhausted
    {
        return Err(Block::Quota(quota.resets_at_ms));
    }
    if let Some(job) = state.kept_for {
        return Err(Block::Reserved(job));
    }
    // Its setup shares the machine.
    let alone = needs.requires.alone && !needs.setup_only;
    let (running, max_parallel) = if alone {
        // Whether anything runs there is asked last: the machine is kept for it only when it waits
        // for nothing else, or it would stand empty.
        (0, 1)
    } else if needs.command || needs.setup_only {
        (state.commands, MAX_COMMANDS)
    } else {
        let max = caps.info.as_ref().map_or(1, |i| i.max_parallel.max(1));
        (state.running, max)
    };
    if running >= max_parallel || (needs.installs && state.installing) {
        return Err(Block::Capacity);
    }
    for resource in &needs.requires.resources {
        if needs.setup_only {
            // One that is only in use is free again later; one that is not there is not.
            if let Some((ResourceState::Missing, _)) = state.resources.get(resource.as_str()) {
                return Err(Block::Resource(resource.to_string(), None));
            }
            continue;
        }
        if let Some(job) = state.leased.get(resource.as_str()) {
            return Err(Block::Resource(resource.to_string(), Some(*job)));
        }
        if let Some(holder) = state.held.get(resource.as_str())
            && needs.of_series != Some(holder.series)
        {
            return Err(Block::Resource(resource.to_string(), Some(holder.job)));
        }
        if state.locked.contains(resource.as_str()) {
            return Err(Block::Locked(resource.to_string()));
        }
        if let Some((resource_state, held_by)) = state.resources.get(resource.as_str())
            && matches!(
                resource_state,
                ResourceState::Busy | ResourceState::Missing | ResourceState::Held
            )
        {
            return Err(Block::Resource(resource.to_string(), *held_by));
        }
    }
    // What it left running stays open until it lets go: that is not a machine to itself. The machine
    // is not kept meanwhile, or the commands that go on there could not.
    if alone
        && let Some((resource, holder)) = state
            .held
            .iter()
            .filter(|(_, holder)| needs.of_series != Some(holder.series))
            .min_by_key(|(_, holder)| holder.job)
    {
        return Err(Block::Resource(resource.clone(), Some(holder.job)));
    }
    if alone && state.running + state.commands > 0 {
        return Err(Block::Others(state.oldest));
    }
    Ok(())
}

/// The node to keep for a job that wants it to itself and can start on none now: one where it waits
/// only for the jobs that run there, else the machine would stand empty for long. Only one: of those
/// the one [`rank`] prefers. The jobs before it in the queue were offered the node already, so it
/// takes nobody's turn, and those after it cannot keep it waiting forever.
fn node_to_keep(
    blocks: &[(String, Block)],
    caps: &[&NodeCaps],
    states: &HashMap<String, NodeState>,
    runtime: &RuntimeId,
) -> Option<String> {
    let waits = |name: &str| {
        blocks
            .iter()
            .any(|(node, block)| node == name && matches!(block, Block::Others(_)))
    };
    let mut nodes: Vec<(&NodeCaps, &NodeState)> = caps
        .iter()
        .filter(|caps| waits(&caps.name))
        .filter_map(|caps| Some((*caps, states.get(&caps.name)?)))
        .collect();
    rank(&mut nodes, runtime);
    nodes.first().map(|(caps, _)| caps.name.clone())
}

/// Orders candidate nodes for a job of `runtime`: those whose account only has credits left
/// last, then higher priority first, then fewer running jobs, then name.
pub(crate) fn rank(candidates: &mut [(&NodeCaps, &NodeState)], runtime: &RuntimeId) {
    let on_credits = |state: &NodeState| {
        state
            .quota
            .get(runtime)
            .is_some_and(|quota| quota.state == QuotaState::CreditsOnly)
    };
    candidates.sort_by(|(a, sa), (b, sb)| {
        on_credits(sa)
            .cmp(&on_credits(sb))
            .then(b.priority.cmp(&a.priority))
            .then(sa.running.cmp(&sb.running))
            .then(a.name.cmp(&b.name))
    });
}

/// The machine for a command that names none, and why: one that has what the command needs, is there
/// and has room. Of those first one that can take it now, then the highest priority, the fewest
/// jobs, the most room. Room alone does not decide: the largest disk may be the slowest.
///
/// The error says what is wrong with each.
pub(crate) fn choose(
    core: &Core,
    conn: &Connection,
    needs: &Needs,
) -> Result<Result<(String, String), String>, Fail> {
    let caps = load_caps(core, conn)?;
    let states = node_states(core, conn)?;
    Ok(pick(&caps, &states, needs, now_ms()))
}

/// [`choose`] among these.
fn pick(
    caps: &[NodeCaps],
    states: &HashMap<String, NodeState>,
    needs: &Needs,
    now: i64,
) -> Result<(String, String), String> {
    let gib = |bytes: u64| bytes >> 30;
    let mut candidates = Vec::new();
    let mut problems = Vec::new();
    for caps in caps {
        if let Some((kind, value)) = failed_requirements(caps, needs).into_iter().next() {
            problems.push(format!("{}: no {} `{value}`", caps.name, enum_str(&kind)));
            continue;
        }
        let Some(state) = states.get(&caps.name) else {
            continue;
        };
        if caps.info.is_none() || !state.ready || !state.accepts || state.draining {
            problems.push(format!("{}: offline or paused", caps.name));
            continue;
        }
        let room = needs.room(state).unwrap_or(0);
        if let Some(free) = state.free_bytes.filter(|free| *free < room) {
            problems.push(format!(
                "{}: {} GiB free, less than the {} a directory takes (`--room`, `room_gib`: it takes less)",
                caps.name,
                gib(free),
                gib(room)
            ));
            continue;
        }
        let busy = availability(caps, state, needs, &[], now).is_err();
        candidates.push((caps, state, busy));
    }
    candidates.sort_by(|(a, sa, busy_a), (b, sb, busy_b)| {
        busy_a
            .cmp(busy_b)
            .then(b.priority.cmp(&a.priority))
            .then((sa.running + sa.commands).cmp(&(sb.running + sb.commands)))
            .then(sb.free_bytes.cmp(&sa.free_bytes))
            .then(a.name.cmp(&b.name))
    });
    let Some((chosen, state, busy)) = candidates.first() else {
        return Err(problems.join("; "));
    };
    let mut why = Vec::new();
    if let Some(free) = state.free_bytes {
        why.push(format!("{} GiB free", gib(free)));
    }
    why.push(match state.running + state.commands {
        0 => "nothing runs there".to_owned(),
        1 => "1 job runs there".to_owned(),
        n => format!("{n} jobs run there"),
    });
    if *busy {
        why.push("it waits until it can start".to_owned());
    }
    Ok((chosen.name.clone(), why.join(", ")))
}

/// Loads every known, enabled node's capabilities.
pub(crate) fn load_caps(core: &Core, conn: &Connection) -> Result<Vec<NodeCaps>, Fail> {
    let mut stmt =
        conn.prepare("SELECT name, local, info_json FROM nodes WHERE enabled = 1 ORDER BY name")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)? != 0,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut caps = Vec::new();
    for row in rows {
        let (name, local, info_json) = row?;
        let info: Option<NodeInfo> = info_json.and_then(|j| serde_json::from_str(&j).ok());
        caps.push(node_caps(core, name, local, info));
    }
    Ok(caps)
}

/// A node's capabilities from its information and the hub's configuration.
pub(crate) fn node_caps(
    core: &Core,
    name: String,
    local: bool,
    info: Option<NodeInfo>,
) -> NodeCaps {
    let entry = core.config.nodes.get(&NodeName::new(name.clone()));
    let mut labels: Vec<Label> = info.as_ref().map(|i| i.labels.clone()).unwrap_or_default();
    if let Some(entry) = entry {
        labels.extend(entry.labels.iter().cloned());
    }
    labels.sort();
    labels.dedup();
    let priority = match entry {
        Some(entry) => entry.priority,
        None if local || name == LOCAL_NODE_NAME => LOCAL_DEFAULT_PRIORITY,
        None => 0,
    };
    NodeCaps {
        name,
        info,
        labels,
        priority,
    }
}

/// The needs of a stored job. A setup needs a node that can run the job it is for.
pub(crate) fn job_needs(conn: &Connection, job: &JobCore) -> Result<Option<Needs>, Fail> {
    let Some(for_job) = crate::setup::waiting_on(conn, job.id)?.first().copied() else {
        return own_needs(conn, job);
    };
    let Some(waiting) = store::job(conn, for_job)? else {
        return Ok(None);
    };
    Ok(own_needs(conn, &waiting)?.map(|mut needs| {
        needs.setup_only = true;
        needs.continues |= job.continues.is_some();
        needs
    }))
}

/// See [`Needs::series`]: `command` says that a command sends files back or goes on.
pub(crate) fn needs_series(workspace: &WorkspaceSpec, files: bool, command: bool) -> bool {
    command || (files && !matches!(workspace, WorkspaceSpec::GitWorktree { .. }))
}

fn own_needs(conn: &Connection, job: &JobCore) -> Result<Option<Needs>, Fail> {
    let definition_json: String = conn.query_row(
        "SELECT definition_json FROM agent_defs WHERE hash = ?1",
        [&job.agent_def],
        |r| r.get(0),
    )?;
    let Ok(def) = serde_json::from_str::<ResolvedAgentDef>(&definition_json) else {
        return Ok(None);
    };
    let Some(workspace) = job.workspace() else {
        return Ok(None);
    };
    let mut needs = Needs::new(&def, job.requires(), &workspace, job.target_node.as_deref());
    needs.checks = !job.is_command() && !crate::reports::specs(conn, job.id)?.is_empty();
    needs.of_series = Some(job.series);
    needs.continues = job.continues.is_some();
    needs.again = job.again_from.is_some();
    needs.files = crate::files::any(conn, job.id)?;
    needs.code_changes =
        needs.command && !crate::setup::is(job) && crate::files::local(conn, job.id)?.is_some();
    needs.installs = conn.query_row(
        "SELECT installs FROM jobs WHERE id = ?1",
        [i64_of(job.id)],
        |r| r.get(0),
    )?;
    needs.series = needs_series(
        &workspace,
        needs.files,
        !job.save.is_empty()
            || (needs.command && job.continues.is_some() && !crate::setup::is(job)),
    );
    if let Some(setup) = job.setup {
        needs.setup = true;
        needs.series |= crate::setup::needs_places(conn, setup)?;
    }
    Ok(Some(needs))
}

/// The rejections of a job, oldest first. Temporary rejections in a row are counted per
/// node: any other attempt on the node, accepted or rejected for another reason, ends a
/// series; attempts on other nodes do not.
pub(crate) fn rejections(conn: &Connection, job: u64) -> Result<Vec<PastRejection>, Fail> {
    let mut stmt = conn.prepare(
        "SELECT node, reject_reason, coalesce(ended_at_ms, assigned_at_ms) FROM attempts
         WHERE job = ?1 ORDER BY attempt",
    )?;
    let rows = stmt.query_map([i64_of(job)], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut in_a_row: HashMap<String, u32> = HashMap::new();
    let mut out = Vec::new();
    for row in rows {
        let (node, reason, at_ms) = row?;
        let count = in_a_row.entry(node.clone()).or_default();
        // Only rejected attempts have a reason.
        let Some(reason) = reason else {
            *count = 0;
            continue;
        };
        let reason = parse_enum(&reason).unwrap_or(RejectReason::Unknown);
        *count = if reason.handling() == RejectHandling::RetryLater {
            count.saturating_add(1)
        } else {
            0
        };
        out.push(PastRejection {
            in_a_row: *count,
            node,
            reason,
            at_ms,
        });
    }
    Ok(out)
}

/// The dynamic state of every node.
pub(crate) fn node_states(
    core: &Core,
    conn: &Connection,
) -> Result<HashMap<String, NodeState>, Fail> {
    let mut states: HashMap<String, NodeState> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT n.name, n.enabled, n.draining, n.forgotten_at_ms IS NOT NULL, n.created_at_ms,
                (SELECT count(*) FROM attempts a JOIN jobs j ON j.id = a.job WHERE a.node = n.name AND j.runtime <> 'command'
                    AND a.phase IN ('assigned', 'launching', 'running', 'stopping')),
                (SELECT count(*) FROM attempts a JOIN jobs j ON j.id = a.job WHERE a.node = n.name AND j.runtime = 'command'
                    AND a.phase IN ('assigned', 'launching', 'running', 'stopping')),
                (SELECT max(taken_at_ms) FROM node_snapshots s WHERE s.node = n.name),
                EXISTS (SELECT 1 FROM attempts a JOIN jobs j ON j.id = a.job WHERE a.node = n.name AND j.installs = 1
                    AND a.phase IN ('assigned', 'launching', 'running', 'stopping')),
                (SELECT min(a.job) FROM attempts a WHERE a.node = n.name
                    AND a.phase IN ('assigned', 'launching', 'running', 'stopping')),
                (SELECT min(a.job) FROM attempts a JOIN jobs j ON j.id = a.job WHERE a.node = n.name
                    AND json_extract(j.requires_json, '$.alone') = 1
                    AND a.phase IN ('assigned', 'launching', 'running', 'stopping'))
         FROM nodes n",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)? != 0,
            r.get::<_, i64>(2)? != 0,
            r.get::<_, bool>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, bool>(8)?,
            r.get::<_, Option<i64>>(9)?.map(u64_of),
            r.get::<_, Option<i64>>(10)?.map(u64_of),
        ))
    })?;
    for row in rows {
        let (
            name,
            enabled,
            draining,
            forgotten,
            registered_at_ms,
            running,
            commands,
            info_changed,
            installing,
            oldest,
            kept_for,
        ) = row?;
        states.insert(
            name,
            NodeState {
                accepts: enabled,
                draining,
                forgotten,
                registered_at_ms,
                running: u32::try_from(running).unwrap_or(u32::MAX),
                commands: u32::try_from(commands).unwrap_or(u32::MAX),
                info_changed_ms: info_changed.unwrap_or(0),
                installing,
                oldest,
                kept_for,
                ..NodeState::default()
            },
        );
    }
    let mut stmt =
        conn.prepare("SELECT node, resource, job FROM leases WHERE released_at_ms IS NULL")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (node, resource, job) = row?;
        if let Some(state) = states.get_mut(&node) {
            state.leased.insert(resource, u64_of(job));
        }
    }
    for (node, resource, holder) in crate::holds::all(conn)? {
        if let Some(state) = states.get_mut(&node) {
            state.held.insert(resource, holder);
        }
    }
    let making = crate::room::making(conn)?;
    let now = now_ms();
    let live = core.live();
    for (name, state) in &mut states {
        state.unknown_room = core.config.hub.room_bytes;
        if let Some(node) = live.get(name) {
            state.online = node.online();
            state.ready = node.conn.as_ref().is_some_and(|c| c.ready && c.compatible);
            state.draining |= node.draining;
            state.quota = node.quota(now);
            state.last_heartbeat_ms = node.last_heartbeat_ms;
            state.disk_low = node.work_disk.is_some_and(|disk| disk.low);
            state.free_bytes = node.work_disk.map(|disk| disk.free_bytes);
            state.repo_bytes = crate::room::sizes(node.storage.as_ref());
            state.reconciled_at_ms = node.reconciled_at_ms;
            state.resources = node
                .resources
                .iter()
                .map(|r| (r.name.to_string(), (r.state, r.held_by.map(JobId::get))))
                .collect();
            state.locked = node
                .resources
                .iter()
                .filter(|r| r.locked)
                .map(|r| r.name.to_string())
                .collect();
        }
    }
    for making in making {
        if let Some(state) = states.get_mut(&making.node) {
            let bytes = crate::room::needed(
                making.asked_gib,
                &making.repo,
                &state.repo_bytes,
                state.unknown_room,
            );
            let claim = crate::room::Claim {
                job: making.job,
                bytes,
            };
            state.claims.insert(making.series, claim);
        }
    }
    Ok(states)
}

/// One assignment pass: offers every queued job, in dispatch order, to the best node that
/// can take it now. Assigns nothing while the hub waits to reconcile with a node that
/// showed it lost state ([`store::reconcile_pending`]): that node may still run jobs that
/// are queued in the hub's records, and another node would run them a second time
/// (protocol §7.1).
pub(crate) fn assign(core: &Core) -> Result<(), Fail> {
    let now = now_ms();
    let waiting = core.write(|tx, fx| {
        if !store::reconcile_pending(tx)?.is_empty() {
            return Ok(HashMap::new());
        }
        let caps = load_caps(core, tx)?;
        let mut states = node_states(core, tx)?;
        let mut waiting = HashMap::new();
        let mut busy = store::busy_series(tx)?;
        let mut queued = store::queued_jobs(tx)?;
        // What a job waits for is what the agent that repairs its environment, or its next setup, waits
        // for. Both are younger than the job, so it comes after them.
        let mut younger = HashSet::new();
        for job in &queued {
            if crate::setup::unfinished(tx, job)?.is_some_and(|other| other > job.id) {
                younger.insert(job.id);
            }
        }
        queued.sort_by_key(|job| younger.contains(&job.id));
        for job in queued {
            let Some(mut needs) = job_needs(tx, &job)? else {
                continue;
            };
            if let Some(setup) = crate::setup::unfinished(tx, &job)? {
                let wait = waiting_for_setup(tx, setup, &needs, &states, &mut waiting)?;
                waiting.insert(job.id, wait);
                continue;
            }
            if let Some(other) = busy.get(&job.series) {
                waiting.insert(
                    job.id,
                    WaitingFor {
                        reason: WaitReason::Series,
                        resource: None,
                        node: needs.node.clone().map(NodeName::new),
                        held_by: Some(JobId::new(*other)),
                        resets_at: None,
                        room: None,
                    },
                );
                continue;
            }
            needs.prefer_listed_model(&caps);
            let rejections = rejections(tx, job.id)?;
            if let Some(node) = awaiting_reconciliation(&rejections, &states, now) {
                waiting.insert(
                    job.id,
                    WaitingFor {
                        reason: WaitReason::Rejected,
                        resource: None,
                        node: Some(NodeName::new(node)),
                        held_by: None,
                        resets_at: None,
                        room: None,
                    },
                );
                continue;
            }
            let capable: Vec<&NodeCaps> = caps
                .iter()
                .filter(|c| c.info.is_some() && failed_requirements(c, &needs).is_empty())
                .collect();
            let mut candidates = Vec::new();
            let mut blocks = Vec::new();
            for caps in &capable {
                let Some(state) = states.get(&caps.name) else {
                    continue;
                };
                match availability(caps, state, &needs, &rejections, now) {
                    Ok(()) => candidates.push((*caps, state)),
                    Err(block) => blocks.push((caps.name.clone(), block)),
                }
            }
            rank(&mut candidates, &needs.runtime);
            if needs.setup_only {
                // The job stays where its setup ran: first a machine whose devices are free.
                let mut agent = needs.clone();
                agent.setup_only = false;
                candidates.sort_by_key(|(caps, state)| {
                    availability(caps, state, &agent, &rejections, now).is_err()
                });
            }
            let Some(chosen) = candidates.first().map(|(c, _)| c.name.clone()) else {
                waiting.insert(job.id, waiting_for(&blocks, needs.node.as_ref()));
                if let Some(node) = node_to_keep(&blocks, &capable, &states, &needs.runtime)
                    && let Some(state) = states.get_mut(&node)
                {
                    state.kept_for = Some(job.id);
                }
                continue;
            };
            // In this pass the end of its setup may have ended it.
            let now_queued = |job: &JobCore| -> Result<Option<JobCore>, Fail> {
                Ok(store::job(tx, job.id)?.filter(|job| job.state == JobState::Queued))
            };
            let Some(job) = now_queued(&job)? else {
                continue;
            };
            if let Some(why) = crate::setup::check_place(tx, &job)? {
                let ending = store::Ending {
                    error: Some(why),
                    ..store::Ending::default()
                };
                store::finish_job(tx, fx, job.id, Outcome::InfraError, &ending, now)?;
                continue;
            }
            // Which steps a setup leaves out may just have changed.
            let Some(job) = now_queued(&job)? else {
                continue;
            };
            assign_to(core, tx, fx, &job, &chosen, now)?;
            busy.insert(job.series, job.id);
            if let Some(state) = states.get_mut(&chosen) {
                state.installing |= needs.installs;
                if let Some(bytes) = needs.room(state) {
                    let claim = crate::room::Claim { job: job.id, bytes };
                    state.claims.insert(job.series, claim);
                }
                state.oldest.get_or_insert(job.id);
                if job.requires().alone {
                    state.kept_for = Some(job.id);
                }
                if needs.command || needs.setup_only {
                    state.commands += 1;
                } else {
                    state.running += 1;
                }
                for resource in &job.requires().resources {
                    state.leased.insert(resource.to_string(), job.id);
                }
            }
        }
        Ok(waiting)
    })?;
    let needs_person: Vec<u64> = {
        let Ok(mut map) = core.waiting.lock() else {
            return Ok(());
        };
        let fresh = waiting
            .iter()
            .filter(|(job, wait)| {
                let before = map.get(job).map(|w| w.reason);
                wait.reason.needs_person() && before != Some(wait.reason)
            })
            .map(|(job, _)| *job)
            .collect();
        *map = waiting;
        fresh
    };
    // After the map says so: whoever is woken by this reads it.
    if !needs_person.is_empty() {
        core.write(|tx, fx| {
            for job in &needs_person {
                crate::messages::note_attention(tx, fx, *job, AttentionKind::PersonNeeded, now)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// What a job waits for whose setup has not ended. While the setup is queued, it is what that
/// waits for. While it runs, somebody can already unlock the screen the job needs afterwards.
fn waiting_for_setup(
    tx: &Connection,
    setup: u64,
    needs: &Needs,
    states: &HashMap<String, NodeState>,
    waiting: &mut HashMap<u64, WaitingFor>,
) -> Result<WaitingFor, Fail> {
    if let Some(wait) = waiting.get(&setup).cloned() {
        if wait.reason.needs_person() {
            // One reminder is enough, for the job somebody waits for.
            waiting.remove(&setup);
        }
        return Ok(wait);
    }
    let node = store::live_attempts_of_job(tx, setup)?
        .into_iter()
        .next()
        .map(|attempt| attempt.node);
    let locked = node
        .as_ref()
        .and_then(|node| states.get(node))
        .and_then(|state| {
            let mut wanted = needs.requires.resources.iter();
            wanted.find(|resource| state.locked.contains(resource.as_str()))
        });
    Ok(WaitingFor {
        reason: match locked {
            Some(_) => WaitReason::ScreenLocked,
            None => WaitReason::Setup,
        },
        resource: locked.cloned(),
        node: node.map(NodeName::new),
        held_by: locked.is_none().then(|| JobId::new(setup)),
        resets_at: None,
        room: None,
    })
}

/// What a queued job waits for, from why each capable node cannot take it: what ends first
/// or says most. `target` is the node the dispatch named, which may not have connected yet.
fn waiting_for(blocks: &[(String, Block)], target: Option<&String>) -> WaitingFor {
    let pick = |reason: WaitReason,
                node: Option<&String>,
                resource: Option<&String>,
                held_by: Option<u64>| WaitingFor {
        reason,
        resource: resource.map(|r| ResourceName::new(r.clone())),
        node: node.map(|n| NodeName::new(n.clone())),
        held_by: held_by.map(JobId::new),
        resets_at: None,
        room: None,
    };
    if let Some((node, Block::Resource(resource, held_by))) = blocks
        .iter()
        .find(|(_, b)| matches!(b, Block::Resource(..)))
    {
        return pick(WaitReason::Resource, Some(node), Some(resource), *held_by);
    }
    if let Some((node, job)) = blocks.iter().find_map(|(node, b)| match b {
        Block::Others(job) => Some((node, *job)),
        _ => None,
    }) {
        return pick(WaitReason::MachineBusy, Some(node), None, job);
    }
    if let Some((node, _)) = blocks.iter().find(|(_, b)| *b == Block::Capacity) {
        return pick(WaitReason::Capacity, Some(node), None, None);
    }
    if let Some((node, room, job)) = blocks.iter().find_map(|(node, b)| match b {
        Block::RoomKept(room, job) => Some((node, *room, *job)),
        _ => None,
    }) {
        return WaitingFor {
            room: Some(room),
            ..pick(WaitReason::Room, Some(node), None, Some(job))
        };
    }
    if let Some((node, job)) = blocks.iter().find_map(|(node, b)| match b {
        Block::Reserved(job) => Some((node, *job)),
        _ => None,
    }) {
        return pick(WaitReason::MachineReserved, Some(node), None, Some(job));
    }
    if let Some((node, _)) = blocks.iter().find(|(_, b)| *b == Block::Rejected) {
        return pick(WaitReason::Rejected, Some(node), None, None);
    }
    // The node whose quota comes back first; one that does not say when comes last.
    if let Some((node, resets_at)) = blocks
        .iter()
        .filter_map(|(node, block)| match block {
            Block::Quota(resets_at) => Some((node, *resets_at)),
            _ => None,
        })
        .min_by_key(|(_, resets_at)| resets_at.unwrap_or(i64::MAX))
    {
        return WaitingFor {
            resets_at: resets_at.map(ts),
            ..pick(WaitReason::Quota, Some(node), None, None)
        };
    }
    // Last of what ends by itself: these need somebody at the machine.
    if let Some((node, resource)) = blocks.iter().find_map(|(node, b)| match b {
        Block::Locked(resource) => Some((node, resource)),
        _ => None,
    }) {
        return pick(WaitReason::ScreenLocked, Some(node), Some(resource), None);
    }
    if let Some((node, _)) = blocks.iter().find(|(_, b)| *b == Block::LoggedOut) {
        return pick(WaitReason::LoggedOut, Some(node), None, None);
    }
    // The one that lacks least.
    if let Some((node, room)) = blocks
        .iter()
        .filter_map(|(node, b)| match b {
            Block::Room(room) => Some((node, *room)),
            _ => None,
        })
        .min_by_key(|(_, room)| room.needed_bytes.saturating_sub(room.free_bytes))
    {
        return WaitingFor {
            room: Some(room),
            ..pick(WaitReason::DiskLow, Some(node), None, None)
        };
    }
    if let Some((node, _)) = blocks.iter().find(|(_, b)| *b == Block::DiskLow) {
        return pick(WaitReason::DiskLow, Some(node), None, None);
    }
    if !blocks.is_empty() && blocks.iter().all(|(_, b)| *b == Block::Draining) {
        let node = blocks.first().map(|(n, _)| n);
        return pick(WaitReason::Draining, node, None, None);
    }
    let node = blocks
        .iter()
        .find(|(_, b)| *b != Block::Draining)
        .map(|(n, _)| n)
        .or(target);
    pick(WaitReason::NodeOffline, node, None, None)
}

/// Creates the next attempt of `job` on `node` with a new lease epoch and its leases,
/// and queues `start_job`.
pub(crate) fn assign_to(
    core: &Core,
    tx: &Connection,
    fx: &mut Effects,
    job: &JobCore,
    node: &str,
    now: i64,
) -> Result<(), Fail> {
    let epoch = store::next_counter(tx, "lease_epoch")?;
    let attempt = job.attempts + 1;
    tx.execute(
        "INSERT INTO attempts (job, attempt, node, lease_epoch, phase, assigned_at_ms)
         VALUES (?1, ?2, ?3, ?4, 'assigned', ?5)",
        params![i64_of(job.id), attempt, node, i64_of(epoch), now],
    )?;
    for resource in &job.requires().resources {
        tx.execute(
            "INSERT INTO leases (node, resource, job, attempt, lease_epoch, acquired_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                node,
                resource.as_str(),
                i64_of(job.id),
                attempt,
                i64_of(epoch),
                now
            ],
        )?;
    }
    crate::holds::assigned(tx, job, node, now)?;
    tx.execute(
        "UPDATE jobs SET attempts = ?2 WHERE id = ?1",
        params![i64_of(job.id), attempt],
    )?;
    store::set_job_state(tx, fx, job.id, JobState::Assigned, now)?;
    store::log_event(
        tx,
        "attempt",
        &format!("{}/{attempt}", job.id),
        "assigned",
        Some(serde_json::json!({ "node": node, "leaseEpoch": epoch })),
        now,
    )?;
    let frame = store::start_job_frame(tx, job, attempt, epoch, core.config.hub.question_wait_s)?;
    fx.send(node, frame);
    fx.nodes.insert(node.to_owned());
    Ok(())
}

/// Whether any node remains that could run the job, after lasting rejections.
pub(crate) fn any_eligible_node(core: &Core, tx: &Connection, job: &JobCore) -> Result<bool, Fail> {
    let Some(needs) = job_needs(tx, job)? else {
        return Ok(false);
    };
    let caps = load_caps(core, tx)?;
    let states = node_states(core, tx)?;
    let rejections = rejections(tx, job.id)?;
    Ok(caps.iter().any(|c| {
        failed_requirements(c, &needs).is_empty()
            && !rejections.iter().any(|r| {
                r.node == c.name
                    && states
                        .get(&c.name)
                        .is_some_and(|s| lastingly_excluded(r, s))
            })
    }))
}

/// Records the attempts that `pending` reported when it showed that the hub lost state and
/// that the hub does not know, under the adoption rules, for a node that is gone: they then
/// end with its other attempts, and their jobs are never assigned again.
pub(crate) fn record_reported_attempts(
    core: &Core,
    tx: &Connection,
    fx: &mut Effects,
    pending: &store::PendingNode,
    now: i64,
) -> Result<(), Fail> {
    let facts = reconcile::ConnFacts {
        lost_state_sign: true,
        highest_lease_epoch: pending.highest_lease_epoch,
        reconciled_at_ms: 0,
        node_now: NodeNow::Gone,
    };
    for reported in &pending.running {
        let epoch = reported.lease_epoch.get();
        if store::attempt_by_epoch(tx, &pending.node, epoch)?.is_none() {
            reconcile::adopt(core, tx, fx, &pending.node, reported, &facts, now)?;
        }
    }
    Ok(())
}

/// The periodic checks: attempts on nodes offline beyond `lost_after_s` become `lost`
/// (and such a node no longer holds up new work if the hub waited to reconcile with it),
/// running jobs become quiet, and jobs past their timeout are stopped. Time the hub's machine
/// slept does not count towards `lost_after_s` ([`crate::core::AwakeClock`]).
pub(crate) fn tick(core: &Core, at: Instant) -> Result<(), Fail> {
    let now = now_ms();
    let awake = core.awake.reading(at);
    let lost_after = Duration::from_secs(core.config.hub.lost_after_s);
    let offline: Vec<String> = {
        let live = core.live();
        let mut names: Vec<String> = live
            .iter()
            .filter(|(_, n)| {
                !n.online() && awake.saturating_sub(n.offline_since_awake) >= lost_after
            })
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    };
    let known_live: HashSet<String> = core.live().keys().cloned().collect();
    core.write(|tx, fx| {
        // Nodes that never connected since the hub started count from the hub's start.
        let gone = |node: &str| {
            offline.iter().any(|n| n == node)
                || (!known_live.contains(node) && awake >= lost_after)
        };
        // A node that showed the hub lost state and then stayed offline beyond
        // `lost_after_s`, before the hub reconciled with it, may still run the attempts it
        // reported in that `authenticate`: their jobs are queued in the hub's records. They
        // are recorded now, under the adoption rules (ADRs 0022, 0024), so that they end as
        // `lost` below with the node's other attempts and are never assigned again.
        for pending in store::reconcile_pending(tx)? {
            if gone(&pending.node) {
                record_reported_attempts(core, tx, fx, &pending, now)?;
            }
        }
        let mut stmt = tx.prepare("SELECT DISTINCT node FROM attempts WHERE phase IN ('assigned', 'launching', 'running', 'stopping')")?;
        let busy: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        for node in busy {
            if !gone(&node) {
                continue;
            }
            for attempt in store::live_attempts(tx, &node)? {
                store::end_attempt_unreported(
                    tx,
                    fx,
                    &attempt,
                    store::Unreported::NodeUnreachable,
                    now,
                )?;
            }
        }
        // A node that showed the hub lost state and then stayed offline beyond
        // `lost_after_s` no longer holds up new work: its attempts, those the hub knew and
        // those it reported, ended as `lost` above and are never assigned again; without
        // this, one node that never returns would stop all work.
        for pending in store::reconcile_pending(tx)? {
            if gone(&pending.node)
                && store::give_up_reconcile_pending(core, tx, fx, &pending.node, now)?
            {
                tracing::warn!(
                    node = %pending.node,
                    "a node stayed offline beyond lost_after_s after the hub lost state: \
                     no longer waiting to reconcile with it"
                );
            }
        }
        crate::messages::note_offline(core, tx, fx, now)?;
        quiet(core, tx, fx, now)?;
        timeouts(core, tx, fx, now)?;
        crate::holds::expire(tx, fx, now)?;
        Ok(())
    })?;
    if let Ok(mut logins) = core.logins.lock() {
        logins.retain(|_, expires| *expires > now);
    }
    if let Ok(mut sessions) = core.sessions.lock() {
        sessions.retain(|_, expires| *expires > now);
    }
    Ok(())
}

/// Marks running jobs whose agent has written nothing for `quiet_after_s`, not counting the
/// time it waits for an answer. This runs every
/// second with the database locked, so it reads each attempt's last step only, not the
/// latest `received_at_ms` of all of them. (`state <> 'finished'` lets SQLite use the
/// index `jobs_unfinished`; it does not infer it from `state = 'running'`.)
fn quiet(core: &Core, tx: &Connection, fx: &mut Effects, now: i64) -> Result<(), Fail> {
    let quiet_ms = i64_of(core.config.hub.quiet_after_s.saturating_mul(1000));
    let mut stmt = tx.prepare(
        "SELECT j.id, j.quiet_since_ms, a.node, a.accepted_at_ms,
                (SELECT received_at_ms FROM steps s WHERE s.job = j.id AND s.attempt = a.attempt
                  ORDER BY s.seq DESC LIMIT 1),
                (SELECT max(coalesce(closed_at_ms, ?1)) FROM job_questions q
                  WHERE q.job = j.id AND q.attempt = a.attempt)
         FROM jobs j JOIN attempts a ON a.job = j.id AND a.attempt = j.attempts
         WHERE j.state = 'running' AND j.state <> 'finished' AND j.runtime <> 'command'",
    )?;
    type QuietRow = (
        i64,
        Option<i64>,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );
    let rows: Vec<QuietRow> = stmt
        .query_map([now], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    drop(stmt);
    let online_since: HashMap<String, i64> = core
        .live()
        .iter()
        .filter_map(|(name, n)| n.conn.as_ref().map(|c| (name.clone(), c.online_since_ms)))
        .collect();
    for (job, quiet_since, node, accepted, last_step, waited_until) in rows {
        let desired = online_since.get(&node).and_then(|since| {
            let activity = last_step
                .unwrap_or(0)
                .max(accepted.unwrap_or(0))
                .max(waited_until.unwrap_or(0))
                .max(*since);
            (now - activity >= quiet_ms).then_some(activity + quiet_ms)
        });
        if desired.is_some() != quiet_since.is_some() {
            tx.execute(
                "UPDATE jobs SET quiet_since_ms = ?2 WHERE id = ?1",
                params![job, desired],
            )?;
            if desired.is_some() {
                crate::messages::note_attention(
                    tx,
                    fx,
                    u64_of(job),
                    qarig_protocol::api::AttentionKind::Quiet,
                    now,
                )?;
            }
            fx.job(u64_of(job));
        }
    }
    Ok(())
}

/// Stops jobs past their timeout, for a node that did not. The time an agent waited for answers
/// does not count, and while it waits the node alone ends it.
fn timeouts(core: &Core, tx: &Connection, fx: &mut Effects, now: i64) -> Result<(), Fail> {
    let mut stmt = tx.prepare(
        "SELECT j.id, j.timeout_s, a.attempt, a.node, a.lease_epoch,
                a.accepted_at_ms + (SELECT coalesce(sum(waited_ms), 0) FROM job_questions q
                                     WHERE q.job = j.id AND q.attempt = a.attempt)
         FROM jobs j JOIN attempts a ON a.job = j.id AND a.attempt = j.attempts
         WHERE j.state = 'running' AND j.state <> 'finished' AND j.timeout_s IS NOT NULL AND a.accepted_at_ms IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM stop_requests s WHERE s.job = j.id AND s.resolved_at_ms IS NULL)
           AND NOT EXISTS (SELECT 1 FROM job_questions q WHERE q.job = j.id AND q.closed_at_ms IS NULL)",
    )?;
    let rows: Vec<(i64, i64, u32, String, i64, i64)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    drop(stmt);
    for (job, timeout_s, attempt, node, epoch, accepted) in rows {
        if now - accepted
            < timeout_s
                .saturating_mul(1000)
                .saturating_add(TIMEOUT_SLACK_MS)
        {
            continue;
        }
        tx.execute(
            "INSERT INTO stop_requests (job, attempt, action, reason_code, requested_by, reason, requested_at_ms, sent_at_ms)
             VALUES (?1, ?2, 'stop', 'timeout', 'timeout', 'the job exceeded its timeout', ?3, ?3)",
            params![job, attempt, now],
        )?;
        tx.execute(
            "UPDATE attempts SET phase = 'stopping', stop_requested = 1 WHERE job = ?1 AND attempt = ?2 AND phase IN ('launching', 'running')",
            params![job, attempt],
        )?;
        store::set_job_state(tx, fx, u64_of(job), JobState::Stopping, now)?;
        fx.send(
            &node,
            store::stop_job_frame(
                u64_of(job),
                attempt,
                u64_of(epoch),
                StopReason::Timeout,
                core.config.hub.stop_grace_s,
            ),
        );
    }
    Ok(())
}

/// Runs the scheduler until shutdown: an assignment pass whenever something changed, and
/// the periodic checks every second.
pub(crate) async fn run(core: std::sync::Arc<Core>, files_interval: Duration) {
    let mut shutdown = core.shutdown_rx();
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut files = crate::blobs::Housekeeping::new(files_interval);
    loop {
        let periodic = tokio::select! {
            _ = shutdown.wait_for(|down| *down) => return,
            () = core.kick.notified() => false,
            _ = interval.tick() => true,
        };
        if periodic {
            let at = Instant::now();
            if let Err(e) = tick(&core, at) {
                tracing::warn!(error = %e, "periodic checks failed");
            }
            files.tick(&core, at, now_ms());
        }
        if let Err(e) = assign(&core) {
            tracing::warn!(error = %e, "scheduling pass failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use qarig_protocol::domain::{SnapshotMcpServer, SnapshotRequirements, VerdictMode};
    use qarig_protocol::ids::RepoName;
    use qarig_protocol::node::{OsInfo, RepoInfo, ResourceInfo, RuntimeInfo, Software};

    use super::*;

    fn info(platform: Platform, resources: &[&str], roots: &[&str]) -> NodeInfo {
        NodeInfo {
            software: Software {
                name: "qarig".into(),
                version: "0".into(),
            },
            os: OsInfo {
                platform: Some(platform),
                name: "os".into(),
                version: "1".into(),
                arch: "x86_64".into(),
            },
            interactive_session: Some(true),
            runtimes: vec![RuntimeInfo {
                runtime: RuntimeId::Codex,
                installed: true,
                version: Some("0.179.0".into()),
                logged_in: Some(true),
                billing_mode: None,
                warnings: vec![],
                capabilities: None,
                models: vec![],
                automatic_model: None,
            }],
            resources: resources
                .iter()
                .map(|r| ResourceInfo {
                    name: ResourceName::new(*r),
                    description: None,
                })
                .collect(),
            labels: vec![Label::new("android")],
            max_parallel: 2,
            allowed_runtimes: vec![RuntimeId::Codex],
            max_permissions: Permissions::WorkspaceWrite,
            accepts_inline_definitions: false,
            mcp_commands: vec!["mobile-mcp".into()],
            mcp_urls: vec![],
            mcp_secrets: vec![],
            workspace_roots: roots.iter().map(|r| (*r).to_owned()).collect(),
            repos: vec![],
            user_plugins: false,
            checks: false,
            continues: true,
            files: true,
            commands: true,
            setup: true,
            series: true,
            code_changes: true,
            runs_when_full: true,
            makes_again: true,
        }
    }

    /// Of the machines that can and have room, the owner's preference comes first, not the largest disk; one
    /// that cannot take it at once comes last. Without any it is said what is wrong with each.
    #[test]
    fn a_command_that_names_no_machine_gets_one_with_room() {
        const GIB: u64 = 1 << 30;
        let mut nodes = Vec::new();
        let mut states = HashMap::new();
        for (name, priority, free, commands) in [
            ("agents", 9, 400, false),
            ("away", 9, 400, true),
            ("fast", 2, 60, true),
            ("full", 9, 14, true),
            ("slow", 1, 300, true),
        ] {
            let mut info = info(Platform::Windows, &[], &[]);
            info.commands = commands;
            info.repos = vec![RepoInfo {
                name: RepoName::new("app"),
            }];
            nodes.push(caps(name, info, priority));
            states.insert(
                name.to_owned(),
                NodeState {
                    ready: name != "away",
                    accepts: true,
                    free_bytes: Some(free * GIB),
                    ..NodeState::default()
                },
            );
        }
        let mut needs = needs(&[], None, "");
        (needs.command, needs.directory) = (true, None);
        (needs.repo, needs.own_directory) = (Some("app".into()), true);
        needs.mcp_commands.clear();
        let chosen = |states: &HashMap<_, _>, needs: &Needs, room: u32| {
            let mut needs = needs.clone();
            needs.requires.room_gib = Some(room);
            pick(&nodes, states, &needs, 0)
        };
        assert_eq!(
            chosen(&states, &needs, 15),
            Ok(("fast".into(), "60 GiB free, nothing runs there".into()))
        );
        // Something is being installed there: the other one can begin at once.
        if let Some(fast) = states.get_mut("fast") {
            (fast.installing, fast.commands) = (true, 1);
        }
        needs.installs = true;
        assert_eq!(chosen(&states, &needs, 15).map(|c| c.0), Ok("slow".into()));
        needs.installs = false;
        assert_eq!(chosen(&states, &needs, 15).map(|c| c.0), Ok("fast".into()));
        // It does not matter how much room there is: it says so, or makes no directory.
        assert_eq!(chosen(&states, &needs, 0).map(|c| c.0), Ok("full".into()));
        needs.own_directory = false;
        assert_eq!(chosen(&states, &needs, 15).map(|c| c.0), Ok("full".into()));
        needs.own_directory = true;

        let why = chosen(&states, &needs, 500).unwrap_err();
        for part in [
            "full: 14 GiB free, less than the 500",
            "slow: 300 GiB free",
            "agents: no commands `allowed`",
            "away: offline",
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
    }

    /// A job that makes a directory needs the room for it, also beside what is kept for others. One that goes on in a
    /// directory was asked already, and what makes nothing may be what clears the disk.
    #[test]
    fn a_directory_needs_room_that_nobody_else_was_promised() {
        const GIB: u64 = 1 << 30;
        let mut info = info(Platform::Windows, &[], &["C:/work"]);
        info.repos = vec![RepoInfo {
            name: RepoName::new("app"),
        }];
        let mut node = caps("n", info, 0);
        let mut state = NodeState {
            ready: true,
            accepts: true,
            free_bytes: Some(20 * GIB),
            repo_bytes: HashMap::from([("app".to_owned(), 10 * GIB)]),
            unknown_room: 15 * GIB,
            ..NodeState::default()
        };
        let mut job = needs(&[], None, "");
        (job.directory, job.repo, job.own_directory) = (None, Some("app".into()), true);
        job.of_series = Some(7);
        let can = |node: &NodeCaps, state: &NodeState, job: &Needs| {
            availability(node, state, job, &[], 0)
        };
        assert_eq!(can(&node, &state, &job), Ok(()));
        let claim = crate::room::Claim {
            job: 3,
            bytes: 12 * GIB,
        };
        state.claims.insert(3, claim);
        let room = |free: u64, kept: u64| RoomNeeded {
            needed_bytes: 12 * GIB,
            free_bytes: free * GIB,
            kept_bytes: kept * GIB,
        };
        assert_eq!(
            can(&node, &state, &job),
            Err(Block::RoomKept(room(20, 12), 3))
        );
        // Its own claim, from its setup, does not keep it away.
        job.of_series = Some(3);
        assert_eq!(can(&node, &state, &job), Ok(()));
        job.of_series = Some(7);
        state.free_bytes = Some(11 * GIB);
        assert_eq!(can(&node, &state, &job), Err(Block::Room(room(11, 12))));
        let waits = waiting_for(&[("n".into(), Block::Room(room(11, 12)))], None);
        assert_eq!(waits.reason, WaitReason::DiskLow);
        assert_eq!(waits.room, Some(room(11, 12)));

        let going_on = Needs {
            continues: true,
            ..job.clone()
        };
        let after_setup = Needs {
            setup: true,
            ..job.clone()
        };
        let small = Needs {
            command: true,
            repo: None,
            own_directory: false,
            ..job.clone()
        };
        let its_setup = Needs {
            setup_only: true,
            ..after_setup.clone()
        };
        assert!(matches!(
            can(&node, &state, &its_setup),
            Err(Block::Room(_))
        ));
        // A directory that is gone takes room like a new one, and once its setup made it no more.
        let again = Needs {
            again: true,
            ..going_on.clone()
        };
        assert!(matches!(can(&node, &state, &again), Err(Block::Room(_))));
        let again_set_up = Needs {
            setup: true,
            ..again.clone()
        };
        assert_eq!(can(&node, &state, &again_set_up), Ok(()));
        state.disk_low = true;
        assert_eq!(can(&node, &state, &again), Err(Block::DiskLow));
        for job in [&going_on, &after_setup, &small] {
            assert_eq!(can(&node, &state, job), Ok(()));
        }
        assert_eq!(can(&node, &state, &job), Err(Block::DiskLow));
        // An earlier node refuses them all, over and over.
        if let Some(info) = &mut node.info {
            info.runs_when_full = false;
        }
        for job in [&going_on, &after_setup, &small] {
            assert_eq!(can(&node, &state, job), Err(Block::DiskLow));
        }
    }

    /// A node that is offline while the hub's machine sleeps cannot come back: its jobs are
    /// lost only after the hub was awake for `lost_after_s` without it.
    #[test]
    fn a_hub_that_slept_does_not_give_up_its_nodes() -> Result<(), Box<dyn std::error::Error>> {
        let (core, _dir) = crate::blobs::tests::core()?;
        assert_eq!(core.config.hub.lost_after_s, 900);
        core.write(|tx, _| {
            tx.execute_batch(
                "UPDATE jobs SET state = 'running', outcome = NULL, finished_at_ms = NULL
                  WHERE id = 1;
                 UPDATE attempts SET phase = 'running', outcome = NULL, ended_at_ms = NULL
                  WHERE job = 1;",
            )?;
            Ok(())
        })?;
        let phase = || -> Result<String, Fail> {
            core.read(|conn| {
                Ok(conn.query_row("SELECT phase FROM attempts WHERE job = 1", [], |r| r.get(0))?)
            })
        };
        let start = Instant::now();
        let second = Duration::from_secs(1);
        core.live()
            .entry("n".into())
            .or_default()
            .offline_since_awake = core.awake.reading(start);
        tick(&core, start + second)?;
        // It slept for an hour.
        let woke = start + Duration::from_secs(3600);
        tick(&core, woke)?;
        assert_eq!(phase()?, "running");
        for i in 1..880 {
            tick(&core, woke + second * i)?;
        }
        assert_eq!(phase()?, "running");
        for i in 880..901 {
            tick(&core, woke + second * i)?;
        }
        assert_eq!(phase()?, "lost");
        Ok(())
    }

    /// A job that wants the machine to itself waits for whatever runs there, but its setup does not;
    /// nothing gets past the job a machine is kept for. It is kept only where nothing else is missing.
    #[test]
    fn a_machine_is_kept_for_a_job_that_wants_it_alone() {
        let node = caps("n", info(Platform::Windows, &["screen"], &["C:/work"]), 0);
        let mut alone = needs(&["screen"], None, "C:/work/app");
        alone.requires.alone = true;
        let ready = NodeState {
            ready: true,
            accepts: true,
            ..NodeState::default()
        };
        // More agents than may run there at once still end one day.
        let used = NodeState {
            running: 2,
            commands: 1,
            oldest: Some(4),
            ..ready.clone()
        };
        let block = |state: &NodeState, needs: &Needs| availability(&node, state, needs, &[], 0);
        assert_eq!(block(&ready, &alone), Ok(()));
        assert_eq!(block(&used, &alone), Err(Block::Others(Some(4))));
        let mut setup = alone.clone();
        setup.setup_only = true;
        assert_eq!(block(&used, &setup), Ok(()));

        // Nor is a machine with what a series keeps open there.
        let held = NodeState {
            held: HashMap::from([(
                "phone".to_owned(),
                crate::holds::Holder { series: 5, job: 6 },
            )]),
            ..ready.clone()
        };
        let mut next = alone.clone();
        next.of_series = Some(5);
        assert_eq!(block(&held, &next), Ok(()));
        next.of_series = Some(8);
        assert_eq!(
            block(&held, &next),
            Err(Block::Resource("phone".to_owned(), Some(6)))
        );

        let kept = NodeState {
            kept_for: Some(7),
            ..ready.clone()
        };
        for other in [&alone, &setup, &needs(&[], None, "C:/work/app")] {
            assert_eq!(block(&kept, other), Err(Block::Reserved(7)));
        }

        let busy = NodeState {
            leased: HashMap::from([("screen".to_owned(), 4)]),
            ..used.clone()
        };
        let keep = |states: &HashMap<String, NodeState>, names: &[&str]| {
            let nodes: Vec<NodeCaps> = names
                .iter()
                .map(|name| NodeCaps {
                    name: (*name).to_owned(),
                    ..node.clone()
                })
                .collect();
            let blocks: Vec<(String, Block)> = nodes
                .iter()
                .filter_map(|node| {
                    let state = states.get(&node.name)?;
                    let block = availability(node, state, &alone, &[], 0).err()?;
                    Some((node.name.clone(), block))
                })
                .collect();
            let nodes: Vec<&NodeCaps> = nodes.iter().collect();
            node_to_keep(&blocks, &nodes, states, &alone.runtime)
        };
        let nearly = NodeState {
            running: 1,
            ..used.clone()
        };
        let states = HashMap::from([
            ("a".to_owned(), busy),
            ("b".to_owned(), used),
            ("c".to_owned(), nearly),
        ]);
        assert_eq!(keep(&states, &["a"]), None);
        assert_eq!(keep(&states, &["a", "b", "c"]).as_deref(), Some("c"));
    }

    fn caps(name: &str, info: NodeInfo, priority: i32) -> NodeCaps {
        NodeCaps {
            name: name.into(),
            labels: info.labels.clone(),
            info: Some(info),
            priority,
        }
    }

    fn needs(resources: &[&str], platform: Option<Platform>, dir: &str) -> Needs {
        let def = ResolvedAgentDef {
            runtime: RuntimeId::Codex,
            model: None,
            effort: None,
            instructions: None,
            skills: vec![],
            mcp: BTreeMap::from([(
                "mobile".to_owned(),
                SnapshotMcpServer {
                    command: Some("mobile-mcp".into()),
                    ..SnapshotMcpServer::default()
                },
            )]),
            permissions: Permissions::WorkspaceWrite,
            requires: SnapshotRequirements::default(),
            verdict: VerdictMode::Off,
            user_plugins: false,
        };
        let requires = Requirements {
            resources: resources.iter().map(|r| ResourceName::new(*r)).collect(),
            platform,
            labels: vec![],
            alone: false,
            room_gib: None,
        };
        Needs::new(
            &def,
            requires,
            &WorkspaceSpec::Directory { path: dir.into() },
            None,
        )
    }

    #[test]
    fn paths_are_compared_by_components() {
        assert!(path_within("C:\\work\\repo", "C:/work", true));
        assert!(path_within("c:/WORK", "C:/work/", true));
        assert!(!path_within("C:/workshop", "C:/work", true));
        assert!(!path_within("/Work/x", "/work", false));
        assert!(path_within("/", "/", false));
        assert!(path_within("/a", "/", false));
        // Roots a Windows node reports in verbatim form.
        assert!(path_within("C:\\work\\repo", "\\\\?\\C:\\work", true));
        assert!(path_within(
            "\\\\server\\share\\x",
            "\\\\?\\UNC\\server\\share",
            true
        ));
        assert!(!path_within("C:\\other", "\\\\?\\C:\\work", true));
    }

    /// Only a node that says so runs an agent with its own Codex plugins; an older node
    /// reports nothing and would ignore the definition's `userPlugins`.
    #[test]
    fn user_plugins_need_a_node_that_allows_them() {
        let mut needs = needs(&[], None, "C:/work/app");
        let older = caps("older", info(Platform::Windows, &[], &["C:/work"]), 0);
        assert!(failed_requirements(&older, &needs).is_empty());
        needs.user_plugins = true;
        assert_eq!(
            failed_requirements(&older, &needs),
            [(RequirementKind::UserPlugins, "codex".to_owned())]
        );
        let mut allowing = info(Platform::Windows, &[], &["C:/work"]);
        allowing.user_plugins = true;
        assert!(failed_requirements(&caps("new", allowing, 0), &needs).is_empty());
    }

    /// The named node is compared by the name the hub knows it by, also when it never
    /// reported its information; labels a node reports do not count.
    #[test]
    fn a_named_node_is_compared_by_name_before_anything_else() {
        let mut needs = needs(&[], None, "C:/work/app");
        needs.node = Some("lab".into());
        let mut pretender = info(Platform::Windows, &[], &["C:/work"]);
        pretender.labels = vec![Label::new("lab")];
        let pretender = caps("pretender", pretender, 0);
        assert_eq!(
            failed_requirements(&pretender, &needs),
            [(RequirementKind::Node, "lab".to_owned())]
        );
        let silent = |name: &str| NodeCaps {
            name: name.into(),
            info: None,
            labels: vec![],
            priority: 0,
        };
        assert_eq!(failed_requirements(&silent("new"), &needs).len(), 1);
        assert!(failed_requirements(&silent("lab"), &needs).is_empty());
        let missing = unsatisfiable(&[pretender, silent("new")], &needs).unwrap_or_default();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].requirement, RequirementKind::Node);
        assert!(missing[0].nodes_with_it.is_empty());
    }

    /// A repository must have been reported by its name: a node of protocol 1.1 and one that
    /// never connected do not have it.
    #[test]
    fn a_repository_needs_a_node_that_reports_it() {
        use qarig_protocol::ids::RepoName;
        use qarig_protocol::node::RepoInfo;
        let mut needs = needs(&[], None, "C:/work/app");
        needs.directory = None;
        needs.repo = Some("app".into());
        let older = caps("older", info(Platform::Windows, &[], &["C:/work"]), 0);
        let missing = [(RequirementKind::Repo, "app".to_owned())];
        assert_eq!(failed_requirements(&older, &needs), missing);
        let silent = NodeCaps {
            name: "new".into(),
            info: None,
            labels: vec![],
            priority: 0,
        };
        assert_eq!(failed_requirements(&silent, &needs), missing);
        let mut registered = info(Platform::Windows, &[], &[]);
        registered.repos = vec![RepoInfo {
            name: RepoName::new("app"),
        }];
        assert!(failed_requirements(&caps("d", registered, 0), &needs).is_empty());
    }

    #[test]
    fn unsatisfiable_lists_what_is_missing_and_who_has_it() {
        let nodes = [
            caps(
                "win-laptop",
                info(Platform::Windows, &["phone"], &["C:/work"]),
                0,
            ),
            caps(
                "mac-mini",
                info(Platform::Macos, &[], &["/Users/x/work"]),
                0,
            ),
        ];
        assert!(unsatisfiable(&nodes, &needs(&["phone"], None, "C:/work/repo")).is_none());
        let missing = unsatisfiable(
            &nodes,
            &needs(&["phone"], Some(Platform::Macos), "C:/work/a"),
        )
        .unwrap_or_default();
        let kinds: Vec<_> = missing
            .iter()
            .map(|m| (m.requirement, m.value.clone()))
            .collect();
        assert!(kinds.contains(&(RequirementKind::Resource, "phone".into())));
        assert!(kinds.contains(&(RequirementKind::Platform, "macos".into())));
        let phone = missing
            .iter()
            .find(|m| m.requirement == RequirementKind::Resource)
            .map(|m| m.nodes_with_it.clone())
            .unwrap_or_default();
        assert_eq!(phone, vec![NodeName::new("win-laptop")]);
        // A directory outside every node's workspace roots.
        let missing = unsatisfiable(&nodes, &needs(&[], None, "D:/elsewhere")).unwrap_or_default();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].requirement, RequirementKind::Workspace);
        // No node at all.
        assert!(unsatisfiable(&[], &needs(&[], None, "C:/work")).is_some());
    }

    /// A node's array entry allows an MCP command only with its argument prefix (protocol
    /// 1.1); a string entry with any arguments.
    #[test]
    fn mcp_commands_match_argument_prefixes() {
        use qarig_protocol::config::McpCommandRule;
        let with_args = |args: &[&str]| {
            let mut needs = needs(&[], None, "C:/work/repo");
            needs.mcp_servers = vec![(
                "mobile-mcp".to_owned(),
                args.iter().map(|a| (*a).to_owned()).collect(),
            )];
            needs
        };
        let mut prefixed = info(Platform::Windows, &[], &["C:/work"]);
        prefixed.mcp_commands = vec![McpCommandRule::Prefix(vec![
            "mobile-mcp".into(),
            "--serial".into(),
        ])];
        let nodes = [caps("win-laptop", prefixed, 0)];
        assert!(unsatisfiable(&nodes, &with_args(&["--serial", "emulator-5554"])).is_none());
        let missing = unsatisfiable(&nodes, &with_args(&["--other"])).unwrap_or_default();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].requirement, RequirementKind::McpCommand);
        assert_eq!(missing[0].value, "mobile-mcp");
        // The plain entry of `info` allows any arguments.
        let plain = [caps(
            "win-laptop",
            info(Platform::Windows, &[], &["C:/work"]),
            0,
        )];
        assert!(unsatisfiable(&plain, &with_args(&["--other"])).is_none());
    }

    /// A URL server needs a node whose `mcpUrls` has a prefix of it (compared after
    /// parsing), and every secret a node whose `mcpSecrets` lists it; both are empty on a
    /// node that does not report them.
    #[test]
    fn mcp_urls_and_secrets_need_a_node_that_lists_them() {
        let job = {
            let mut def = ResolvedAgentDef {
                runtime: RuntimeId::Codex,
                model: None,
                effort: None,
                instructions: None,
                skills: vec![],
                mcp: BTreeMap::new(),
                permissions: Permissions::WorkspaceWrite,
                requires: SnapshotRequirements::default(),
                verdict: VerdictMode::Off,
                user_plugins: false,
            };
            def.mcp.insert(
                "issues".into(),
                SnapshotMcpServer {
                    url: Some("https://issues.example.com/mcp".into()),
                    headers: BTreeMap::from([(
                        "Authorization".into(),
                        "Bearer ${node:ISSUES_TOKEN}".into(),
                    )]),
                    ..SnapshotMcpServer::default()
                },
            );
            def.mcp.insert(
                "mobile".into(),
                SnapshotMcpServer {
                    command: Some("mobile-mcp".into()),
                    env: BTreeMap::from([("TOKEN".into(), "${node:ISSUES_TOKEN}".into())]),
                    ..SnapshotMcpServer::default()
                },
            );
            Needs::new(
                &def,
                Requirements::default(),
                &WorkspaceSpec::Directory {
                    path: "C:/work/repo".into(),
                },
                None,
            )
        };
        assert_eq!(job.mcp_urls, vec!["https://issues.example.com/mcp"]);
        assert_eq!(job.mcp_secrets, vec!["ISSUES_TOKEN"], "each secret once");
        let bare = caps("bare", info(Platform::Windows, &[], &["C:/work"]), 0);
        let missing = unsatisfiable(std::slice::from_ref(&bare), &job).unwrap_or_default();
        let kinds: Vec<_> = missing
            .iter()
            .map(|m| (m.requirement, m.value.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (RequirementKind::McpUrl, "https://issues.example.com/mcp"),
                (RequirementKind::McpSecret, "ISSUES_TOKEN")
            ]
        );
        let mut tricked = info(Platform::Windows, &[], &["C:/work"]);
        tricked.mcp_urls = vec!["https://issues.example.com.evil.example/".into()];
        tricked.mcp_secrets = vec!["ISSUES_TOKEN".into()];
        let tricked = caps("tricked", tricked, 0);
        assert_eq!(failed_requirements(&tricked, &job).len(), 1);
        let mut listing = info(Platform::Windows, &[], &["C:/work"]);
        listing.mcp_urls = vec!["https://issues.example.com/".into()];
        listing.mcp_secrets = vec!["ISSUES_TOKEN".into()];
        let listing = caps("listing", listing, 0);
        assert!(failed_requirements(&listing, &job).is_empty());
        let missing = unsatisfiable(&[bare, listing], &job);
        assert!(missing.is_none());
    }

    /// A job whose agent has skills goes only to a node whose runtime reports skills; a
    /// node of protocol 1.0 reports no capabilities and gets none.
    #[test]
    fn skills_need_a_node_that_runs_them() {
        use qarig_protocol::node::RuntimeCapabilities;
        let skilled = |mut needs: Needs| {
            needs.skills = vec!["api-kit".into(), "mobile-kit".into()];
            needs
        };
        let older = caps("old-node", info(Platform::Windows, &[], &["C:/work"]), 0);
        let mut current_info = info(Platform::Windows, &[], &["C:/work"]);
        current_info.runtimes[0].capabilities = Some(RuntimeCapabilities {
            skills: true,
            ..RuntimeCapabilities::default()
        });
        let current = caps("new-node", current_info, 0);
        let job = skilled(needs(&[], None, "C:/work/repo"));
        assert!(unsatisfiable(std::slice::from_ref(&current), &job).is_none());
        assert!(failed_requirements(&current, &job).is_empty());
        let missing = unsatisfiable(std::slice::from_ref(&older), &job).unwrap_or_default();
        let kinds: Vec<_> = missing
            .iter()
            .map(|m| (m.requirement, m.value.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (RequirementKind::Skills, "api-kit"),
                (RequirementKind::Skills, "mobile-kit")
            ]
        );
        // With both nodes the job can run, but only on the newer one.
        assert!(unsatisfiable(&[older.clone(), current], &job).is_none());
        assert_eq!(failed_requirements(&older, &job).len(), 2);
        // Skills of another runtime do not count, and a job without skills needs none.
        let mut other_runtime = info(Platform::Windows, &[], &["C:/work"]);
        other_runtime.runtimes[0].runtime = RuntimeId::ClaudeCode;
        other_runtime.runtimes[0].capabilities = Some(RuntimeCapabilities {
            skills: true,
            ..RuntimeCapabilities::default()
        });
        other_runtime
            .runtimes
            .push(info(Platform::Windows, &[], &[]).runtimes[0].clone());
        let other = caps("other-node", other_runtime, 0);
        assert_eq!(failed_requirements(&other, &job).len(), 2);
        assert!(failed_requirements(&older, &needs(&[], None, "C:/work/repo")).is_empty());
    }

    #[test]
    fn a_node_without_information_may_satisfy_anything() {
        let unknown = NodeCaps {
            name: "new".into(),
            info: None,
            labels: vec![],
            priority: 0,
        };
        assert!(
            unsatisfiable(&[unknown], &needs(&["phone"], Some(Platform::Linux), "/x")).is_none()
        );
    }

    #[test]
    fn availability_checks_capacity_leases_resources_and_rejections() {
        const NOW: i64 = 1_000;
        let node = caps(
            "win-laptop",
            info(Platform::Windows, &["phone"], &["C:/work"]),
            0,
        );
        let job = needs(&["phone"], None, "C:/work");
        let ready = NodeState {
            ready: true,
            online: true,
            accepts: true,
            last_heartbeat_ms: 100,
            info_changed_ms: 50,
            ..NodeState::default()
        };
        assert_eq!(availability(&node, &ready, &job, &[], NOW), Ok(()));
        let offline = NodeState {
            ready: false,
            ..ready.clone()
        };
        assert_eq!(
            availability(&node, &offline, &job, &[], NOW),
            Err(Block::Offline)
        );
        let full = NodeState {
            running: 2,
            ..ready.clone()
        };
        assert_eq!(
            availability(&node, &full, &job, &[], NOW),
            Err(Block::Capacity)
        );
        let leased = NodeState {
            leased: HashMap::from([("phone".to_owned(), 7)]),
            ..ready.clone()
        };
        assert_eq!(
            availability(&node, &leased, &job, &[], NOW),
            Err(Block::Resource("phone".into(), Some(7)))
        );
        let busy = NodeState {
            resources: HashMap::from([("phone".to_owned(), (ResourceState::Busy, None))]),
            ..ready.clone()
        };
        assert!(matches!(
            availability(&node, &busy, &job, &[], NOW),
            Err(Block::Resource(..))
        ));
        // A temporary rejection lasts until the next heartbeat.
        let busy_rejection = PastRejection {
            node: "win-laptop".into(),
            reason: RejectReason::ResourceBusy,
            at_ms: 100,
            in_a_row: 1,
        };
        assert_eq!(
            availability(
                &node,
                &ready,
                &job,
                std::slice::from_ref(&busy_rejection),
                NOW
            ),
            Err(Block::Rejected)
        );
        let later = NodeState {
            last_heartbeat_ms: 101,
            ..ready.clone()
        };
        assert_eq!(
            availability(&node, &later, &job, &[busy_rejection], NOW),
            Ok(())
        );
        // A lasting rejection lasts until node_info changes.
        let lasting = PastRejection {
            node: "win-laptop".into(),
            reason: RejectReason::PolicyDenied,
            at_ms: 100,
            in_a_row: 0,
        };
        assert_eq!(
            availability(&node, &later, &job, std::slice::from_ref(&lasting), NOW),
            Err(Block::Rejected)
        );
        assert!(lastingly_excluded(&lasting, &later));
        let changed = NodeState {
            info_changed_ms: 150,
            ..later
        };
        assert_eq!(availability(&node, &changed, &job, &[lasting], NOW), Ok(()));
    }

    #[test]
    fn a_setup_waits_for_what_the_agent_needs_but_not_for_what_is_only_in_use() {
        let node = caps(
            "win",
            info(Platform::Windows, &["screen", "phone"], &["C:/work"]),
            0,
        );
        let mut needs = needs(&["screen", "phone"], None, "C:/work/app");
        needs.setup = true;
        assert!(failed_requirements(&node, &needs).is_empty());
        let mut older = node.clone();
        if let Some(info) = older.info.as_mut() {
            info.setup = false;
        }
        let failed = failed_requirements(&older, &needs);
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].0, RequirementKind::Setup);

        let mut state = NodeState {
            ready: true,
            accepts: true,
            running: 2,
            ..NodeState::default()
        };
        state.leased.insert("screen".into(), 7);
        state.locked.insert("screen".into());
        let check = |state: &NodeState, needs: &Needs| availability(&node, state, needs, &[], 0);
        assert!(check(&state, &needs).is_err());
        needs.setup_only = true;
        assert_eq!(check(&state, &needs), Ok(()));
        // A phone that is not there, an account without quota: the agent could not start later.
        let mut away = state.clone();
        away.resources
            .insert("phone".into(), (ResourceState::Missing, None));
        assert_eq!(
            check(&away, &needs),
            Err(Block::Resource("phone".into(), None))
        );
        let mut spent = state.clone();
        spent.quota = quota(QuotaState::Exhausted, None);
        assert_eq!(check(&spent, &needs), Err(Block::Quota(None)));
        // Its place is among the commands.
        state.commands = MAX_COMMANDS;
        assert_eq!(check(&state, &needs), Err(Block::Capacity));
    }

    #[test]
    fn the_wait_after_temporary_rejections_in_a_row_doubles_up_to_ten_minutes() {
        let waits: Vec<i64> = (0..=10).map(retry_wait_ms).collect();
        assert_eq!(
            waits,
            vec![
                0, 0, 15_000, 30_000, 60_000, 120_000, 240_000, 480_000, 600_000, 600_000, 600_000
            ]
        );
        assert_eq!(retry_wait_ms(u32::MAX), 600_000);
    }

    #[test]
    fn repeated_temporary_rejections_keep_the_node_away_longer() {
        let node = caps("win-laptop", info(Platform::Windows, &[], &["C:/work"]), 0);
        let job = needs(&[], None, "C:/work");
        let at_ms = 1_000_000;
        let rejection = |in_a_row| PastRejection {
            node: "win-laptop".into(),
            reason: RejectReason::DiskFull,
            at_ms,
            in_a_row,
        };
        let heartbeat_at = |ms| NodeState {
            ready: true,
            online: true,
            accepts: true,
            last_heartbeat_ms: ms,
            ..NodeState::default()
        };
        let check = |in_a_row, heartbeat_ms, now| {
            availability(
                &node,
                &heartbeat_at(heartbeat_ms),
                &job,
                &[rejection(in_a_row)],
                now,
            )
        };
        // The first one lasts until the node's next heartbeat or probe result.
        assert_eq!(check(1, at_ms, at_ms + 1), Err(Block::Rejected));
        assert_eq!(check(1, at_ms + 1, at_ms + 1), Ok(()));
        // Each further one in a row also needs its wait to pass: 15 s, 30 s, ... 10 min.
        for (in_a_row, wait) in [(2, 15_000), (3, 30_000), (4, 60_000), (9, 600_000)] {
            assert_eq!(
                check(in_a_row, at_ms + 1, at_ms + wait - 1),
                Err(Block::Rejected),
                "rejection {in_a_row} in a row, before its wait"
            );
            assert_eq!(
                check(in_a_row, at_ms + 1, at_ms + wait),
                Ok(()),
                "rejection {in_a_row} in a row, after its wait"
            );
            // Without a heartbeat since the rejection the wait alone is not enough.
            assert_eq!(
                check(in_a_row, at_ms, at_ms + wait),
                Err(Block::Rejected),
                "rejection {in_a_row} in a row, no heartbeat since"
            );
        }
        assert_eq!(check(30, at_ms + 1, at_ms + 600_000), Ok(()));
    }

    #[test]
    fn temporary_rejections_are_counted_in_a_row_per_node() -> Result<(), Fail> {
        let conn = crate::db::open_in_memory().map_err(|e| Fail::Other(e.to_string()))?;
        conn.execute_batch(
            "INSERT INTO nodes (name, created_at_ms) VALUES ('node-a', 1), ('node-b', 1);
             INSERT INTO tasks (id, created_at_ms) VALUES ('cli:1', 1);
             INSERT INTO agent_defs (hash, runtime, permissions, verdict_mode, definition_json, first_used_at_ms)
                 VALUES (printf('%064d', 1), 'codex', 'workspace-write', 'none', '{}', 1);
             INSERT INTO jobs (id, task, title, agent, agent_def, runtime, prompt, workspace_json, requires_json,
                               state, queued_at_ms)
                 VALUES (1, 'cli:1', 'x', 'tester', printf('%064d', 1), 'codex', 'x',
                         '{\"kind\":\"directory\",\"path\":\"/work\"}', '{}', 'queued', 1);",
        )?;
        let attempts: [(&str, &str, Option<&str>); 9] = [
            ("node-a", "rejected", Some("resource_busy")),
            ("node-b", "rejected", Some("disk_full")),
            // Rejections by another node do not end node-a's series.
            ("node-a", "rejected", Some("disk_full")),
            ("node-a", "rejected", Some("capacity")),
            // A rejection for another reason ends it.
            ("node-a", "rejected", Some("policy_denied")),
            ("node-a", "rejected", Some("draining")),
            ("node-b", "rejected", Some("capacity")),
            // So does an attempt the node accepted.
            ("node-a", "lost", None),
            ("node-a", "rejected", Some("resource_busy")),
        ];
        for (index, (node, phase, reason)) in attempts.iter().enumerate() {
            let n = i64::try_from(index).unwrap_or(0) + 1;
            conn.execute(
                "INSERT INTO attempts (job, attempt, node, lease_epoch, phase, reject_reason, assigned_at_ms,
                                       ended_at_ms, outcome)
                 VALUES (1, ?1, ?2, ?1, ?3, ?4, ?1, ?1 * 10, CASE WHEN ?3 = 'lost' THEN 'lost' END)",
                params![n, node, phase, reason],
            )?;
        }
        let counted: Vec<(String, RejectReason, i64, u32)> = rejections(&conn, 1)?
            .into_iter()
            .map(|r| (r.node, r.reason, r.at_ms, r.in_a_row))
            .collect();
        let expected = [
            ("node-a", RejectReason::ResourceBusy, 10, 1),
            ("node-b", RejectReason::DiskFull, 20, 1),
            ("node-a", RejectReason::DiskFull, 30, 2),
            ("node-a", RejectReason::Capacity, 40, 3),
            ("node-a", RejectReason::PolicyDenied, 50, 0),
            ("node-a", RejectReason::Draining, 60, 1),
            ("node-b", RejectReason::Capacity, 70, 2),
            ("node-a", RejectReason::ResourceBusy, 90, 1),
        ]
        .map(|(node, reason, at_ms, in_a_row)| (node.to_owned(), reason, at_ms, in_a_row));
        assert_eq!(counted, expected);
        Ok(())
    }

    #[test]
    fn ranking_prefers_priority_then_fewer_running_jobs() {
        let a = caps("a", info(Platform::Linux, &[], &[]), LOCAL_DEFAULT_PRIORITY);
        let b = caps("b", info(Platform::Linux, &[], &[]), 0);
        let c = caps("c", info(Platform::Linux, &[], &[]), 0);
        let busy = NodeState {
            running: 1,
            ..NodeState::default()
        };
        let idle = NodeState::default();
        let mut list = vec![(&a, &idle), (&b, &busy), (&c, &idle)];
        rank(&mut list, &RuntimeId::Codex);
        let order: Vec<&str> = list.iter().map(|(n, _)| n.name.as_str()).collect();
        assert_eq!(order, vec!["c", "b", "a"]);
    }

    fn quota(state: QuotaState, resets_at_ms: Option<i64>) -> BTreeMap<RuntimeId, Quota> {
        BTreeMap::from([(
            RuntimeId::Codex,
            Quota {
                state,
                resets_at_ms,
            },
        )])
    }

    /// A node on credits comes after every node with quota, whatever its priority and load;
    /// not knowing the quota counts as having it.
    #[test]
    fn a_node_on_credits_is_ranked_last() {
        let on_credits = caps("a", info(Platform::Linux, &[], &[]), 50);
        let unknown = caps("b", info(Platform::Linux, &[], &[]), LOCAL_DEFAULT_PRIORITY);
        let fine = caps("c", info(Platform::Linux, &[], &[]), 0);
        let credits = NodeState {
            quota: quota(QuotaState::CreditsOnly, None),
            ..NodeState::default()
        };
        let busy = NodeState {
            running: 1,
            ..NodeState::default()
        };
        let ok = NodeState {
            quota: quota(QuotaState::Ok, None),
            ..NodeState::default()
        };
        let mut list = vec![(&on_credits, &credits), (&unknown, &busy), (&fine, &ok)];
        rank(&mut list, &RuntimeId::Codex);
        let order: Vec<&str> = list.iter().map(|(n, _)| n.name.as_str()).collect();
        assert_eq!(order, vec!["c", "b", "a"]);
        // The quota of another runtime does not matter.
        rank(&mut list, &RuntimeId::ClaudeCode);
        assert_eq!(list[0].0.name, "a");
    }

    #[test]
    fn draining_and_used_up_quota_block_a_node() {
        let node = caps("a", info(Platform::Windows, &[], &["C:/work"]), 0);
        let job = needs(&[], None, "C:/work");
        let ready = NodeState {
            ready: true,
            online: true,
            accepts: true,
            ..NodeState::default()
        };
        let availability = |state: NodeState| availability(&node, &state, &job, &[], 1000);
        for state in [QuotaState::Ok, QuotaState::CreditsOnly, QuotaState::Unknown] {
            let state = NodeState {
                quota: quota(state, None),
                ..ready.clone()
            };
            assert_eq!(availability(state), Ok(()));
        }
        assert_eq!(
            availability(NodeState {
                quota: quota(QuotaState::Exhausted, Some(9)),
                ..ready.clone()
            }),
            Err(Block::Quota(Some(9)))
        );
        // Offline for an upgrade, but it needs `node resume` as well.
        assert_eq!(
            availability(NodeState {
                draining: true,
                ready: false,
                ..ready
            }),
            Err(Block::Draining)
        );
    }

    #[test]
    fn waiting_reasons_follow_the_blocks() {
        let w = waiting_for(
            &[
                ("a".into(), Block::Offline),
                ("b".into(), Block::Resource("phone".into(), Some(3))),
            ],
            None,
        );
        assert_eq!(w.reason, WaitReason::Resource);
        assert_eq!(w.held_by, Some(JobId::new(3)));
        assert_eq!(waiting_for(&[], None).reason, WaitReason::NodeOffline);
        assert_eq!(
            waiting_for(&[("a".into(), Block::Rejected)], None).reason,
            WaitReason::Rejected
        );
        // The quota that resets first.
        let quota = |node: &str, resets_at| (node.to_owned(), Block::Quota(resets_at));
        let w = waiting_for(
            &[
                ("d".into(), Block::Draining),
                quota("a", None),
                quota("b", Some(9_000)),
                quota("c", Some(5_000)),
            ],
            None,
        );
        assert_eq!(w.reason, WaitReason::Quota);
        assert_eq!(w.node, Some(NodeName::new("c")));
        assert_eq!(w.resets_at, Some(ts(5_000)));
        // "Draining" only when nothing else would help.
        let draining = ("a".to_owned(), Block::Draining);
        let w = waiting_for(std::slice::from_ref(&draining), None);
        assert_eq!(w.reason, WaitReason::Draining);
        let w = waiting_for(&[draining, ("b".into(), Block::Offline)], None);
        assert_eq!(
            (w.reason, w.node),
            (WaitReason::NodeOffline, Some(NodeName::new("b")))
        );
        // The named node has not connected yet.
        let named = "lab".to_owned();
        assert_eq!(
            waiting_for(&[], Some(&named)).node,
            Some(NodeName::new("lab"))
        );
    }
}
