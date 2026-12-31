//! What the CLI prints: the API's JSON with `--json`, short text for people otherwise.
//! Text produced by agents is marked as untrusted.

use std::fmt::Write as _;

use qarig_protocol::api::{
    AgentView, AttentionKind, AttentionView, DiskView, DispatchResponse, EarlierDirectory,
    JobActionResponse, JobView, MadeAgain, NodeView, QuestionView, QuotaState, RoomNeeded,
    SeriesView, SetupView, StepView, StorageView, TaskView, TunnelState, WaitReason,
};
use qarig_protocol::domain::{JobFile, JobState, LocalChanges, LocalCode, Verdict};
use qarig_protocol::steps::StepPayload;
use serde::Serialize;
use serde_json::Value;

use crate::failure::Failure;

/// Where results go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    /// Whether `--json` was given.
    pub json: bool,
}

impl Output {
    /// Prints `value` as JSON on stdout.
    pub fn print_json(&self, value: &impl Serialize) {
        match serde_json::to_string_pretty(value) {
            Ok(text) => println!("{text}"),
            Err(e) => eprintln!("qarig: cannot print the result: {e}"),
        }
    }

    /// Prints a failure on stderr: the error JSON with `--json`, a line of text otherwise.
    pub fn print_failure(&self, failure: &Failure) {
        if self.json {
            match serde_json::to_string(&failure.to_json()) {
                Ok(text) => eprintln!("{text}"),
                Err(_) => eprintln!("{}", failure.error.message),
            }
        } else {
            eprintln!("qarig: {failure}");
            for line in failure_details(failure) {
                eprintln!("  {line}");
            }
        }
    }
}

/// The details of a failure that the text line leaves out: which requirement no node
/// meets, which agents exist, which field is wrong.
pub fn failure_details(failure: &Failure) -> Vec<String> {
    use qarig_protocol::api::{ErrorDetail, RequirementKind};
    match &failure.error.detail {
        ErrorDetail::UnsatisfiableRequirements { missing } => {
            let mut lines: Vec<String> = missing
                .iter()
                .map(|m| {
                    let nodes = if m.nodes_with_it.is_empty() {
                        "no node has it".to_owned()
                    } else {
                        format!(
                            "nodes with it: {}",
                            m.nodes_with_it
                                .iter()
                                .map(|n| n.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    format!("{} `{}`: {nodes}", wire(&m.requirement), m.value)
                })
                .collect();
            if missing
                .iter()
                .any(|m| m.requirement == RequirementKind::Workspace)
            {
                lines.push(
                    "the workspace (by default the current directory) must lie under a node's \
                     `workspace_roots` in node.toml; pass --workspace to choose another"
                        .to_owned(),
                );
            }
            lines
        }
        ErrorDetail::UnknownAgent { known, .. } => vec![if known.is_empty() {
            "no agents are defined (qarig.toml `[agents.<name>]`)".to_owned()
        } else {
            format!(
                "known agents: {}",
                known
                    .iter()
                    .map(|a| a.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }],
        ErrorDetail::InvalidRequest { field: Some(field) } => vec![format!("field: {field}")],
        _ => Vec::new(),
    }
}

/// The wire spelling of a serde enum value, for example `agent_error`.
pub fn wire<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        Ok(other) => other.to_string(),
        Err(_) => "?".to_owned(),
    }
}

fn opt<T: Serialize>(value: Option<&T>) -> String {
    value.map(wire).unwrap_or_else(|| "-".to_owned())
}

/// One line per job: id, state or outcome, verdict, agent, node, title.
pub fn job_line(job: &JobView) -> String {
    let state = match &job.outcome {
        Some(outcome) => wire(outcome),
        None if job.question.is_some() => format!("{} (asks)", wire(&job.state)),
        None if job.quiet_since.is_some() => format!("{} (quiet)", wire(&job.state)),
        None => wire(&job.state),
    };
    format!(
        "{:<6} {:<16} {:<8} {:<14} {:<10} {}",
        job.id.to_string(),
        state,
        opt(job.verdict.as_ref()),
        job.agent.as_str(),
        job.node.as_ref().map(|n| n.as_str()).unwrap_or("-"),
        job.title
    )
}

/// The header of [`job_line`] tables.
pub const JOB_HEADER: &str = "JOB    STATE            VERDICT  AGENT          NODE       TITLE";

/// A job in detail.
pub fn job_detail(job: &JobView) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} {}", job.id, job.title);
    let _ = writeln!(out, "  task:      {}", job.task);
    let _ = writeln!(
        out,
        "  agent:     {} ({}{})",
        job.agent,
        job.runtime,
        job.model
            .as_deref()
            .map(|m| format!(", {m}"))
            .unwrap_or_default()
    );
    let _ = writeln!(
        out,
        "  node:      {}",
        job.node.as_ref().map(|n| n.as_str()).unwrap_or("-")
    );
    if let Some(target) = &job.target_node
        && job.node.as_ref() != Some(target)
    {
        let _ = writeln!(out, "  only on:   {target}");
    }
    if let Some(directory) = &job.working_directory {
        let _ = writeln!(out, "  directory: {directory}");
    }
    if let Some(commit) = &job.commit {
        let _ = writeln!(out, "  commit:    {commit}");
    }
    if let Some(changes) = &job.local {
        let _ = writeln!(out, "  code:      {}", local_code(changes));
        for file in &changes.changed_files {
            let _ = writeln!(out, "    {file}");
        }
    }
    if !job.files.is_empty() {
        let _ = writeln!(out, "  files:     {}", file_names(&job.files));
    }
    for file in &job.saved {
        let name = file.path.as_deref().unwrap_or(&file.asked);
        let why = file.problem.as_ref().map(|why| format!(": {why}"));
        let _ = writeln!(
            out,
            "  saved:     {name} ({}{})",
            wire(&file.state),
            why.unwrap_or_default()
        );
    }
    if let Some(line) = job.code_changes.as_ref().and_then(crate::changes::line) {
        let _ = writeln!(out, "  changed:   {line}");
    }
    if let Some(line) = held_line(job) {
        let _ = writeln!(out, "  holds:     {line}");
    }
    if let Some(left) = &job.series {
        let _ = writeln!(out, "  left:      {} ({})", left.path, left_size(left));
    }
    if let Some(line) = job.disk.as_ref().and_then(disk_line) {
        let _ = writeln!(out, "  disk:      {line}");
    }
    let _ = writeln!(out, "  state:     {}", wire(&job.state));
    let _ = writeln!(out, "  outcome:   {}", opt(job.outcome.as_ref()));
    if let Some(node_outcome) = &job.node_outcome {
        let _ = writeln!(out, "  node says: {}", wire(node_outcome));
    }
    let _ = writeln!(out, "  verdict:   {}", opt(job.verdict.as_ref()));
    if let Some(checks) = &job.checks {
        let _ = writeln!(
            out,
            "  checks:    {} of {} passed, {} reported (qarig report {})",
            checks.passed,
            checks.total,
            checks.reported,
            job.id.get()
        );
    }
    let _ = writeln!(out, "  attempts:  {}", job.attempts);
    let _ = writeln!(out, "  queued:    {} (hub clock)", job.queued_at);
    if let Some(at) = &job.started_at {
        let _ = writeln!(out, "  started:   {at} (node clock)");
    }
    if let Some(at) = &job.finished_at {
        let _ = writeln!(out, "  finished:  {at} (hub clock)");
    }
    if let Some(ms) = job.duration_ms {
        let _ = writeln!(out, "  duration:  {:.1} s", ms as f64 / 1000.0);
    }
    if let Some(earlier) = &job.continues {
        let how = if earlier.new_session {
            " (in a new session)"
        } else {
            ""
        };
        let _ = writeln!(out, "  continues: {}{how}", earlier.job);
    }
    if let Some(setup) = &job.setup {
        let _ = writeln!(out, "  setup:     {}", setup_text(setup));
    }
    if let Some(job) = &job.setup_for {
        let _ = writeln!(out, "  setup for: {job}");
    }
    if let Some(job) = &job.repair_for {
        let _ = writeln!(out, "  repairs:   the environment for {job}");
    }
    if let Some(question) = &job.question {
        out.push_str(&question_text(question));
    }
    if let Some(at) = &job.quiet_since {
        let _ = writeln!(out, "  quiet since {at} (hub clock)");
    }
    if let Some(tokens) = &job.tokens {
        let _ = writeln!(out, "  tokens:    {}", tokens.total());
    }
    if let Some(waiting) = &job.waiting_for {
        let node = waiting
            .node
            .as_ref()
            .map(|node| format!(" ({node})"))
            .unwrap_or_default();
        let until = waiting
            .resets_at
            .map(|at| format!(", resets {at}"))
            .unwrap_or_default();
        let holder = waiting
            .held_by
            .map(|job| format!(", held by {job}"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  waiting:   {}{node}{holder}{until}{}",
            wire(&waiting.reason),
            waiting
                .room
                .as_ref()
                .map(|room| format!(": {}", room_text(room)))
                .unwrap_or_default()
        );
    }
    if let Some(rejection) = &job.last_rejection {
        let _ = writeln!(
            out,
            "  rejected:  by {} ({}{})",
            rejection.node,
            wire(&rejection.reason),
            rejection
                .detail
                .as_deref()
                .map(|d| format!(": {d}"))
                .unwrap_or_default()
        );
    }
    if let Some(stop) = &job.stop {
        let _ = writeln!(out, "  stop:      requested by {}", stop.requested_by);
    }
    let untrusted = &job.untrusted;
    let texts = [
        ("now doing", untrusted.now_doing.as_deref()),
        ("verdict summary", untrusted.verdict_summary.as_deref()),
        ("error", untrusted.error.as_deref()),
        ("final message", untrusted.final_message.as_deref()),
    ];
    for (label, text) in texts {
        if let Some(text) = text {
            let _ = writeln!(out, "  {label} (agent text, untrusted):");
            for line in text.lines() {
                let _ = writeln!(out, "    {line}");
            }
        }
    }
    if untrusted.final_message_truncated {
        let _ = writeln!(out, "    [cut; see `qarig logs {}`]", job.id.get());
    }
    out
}

/// What the caller of a command still has to do: say what it found, and let go of what it holds.
pub fn after_command(job: &JobView) -> String {
    let mut out = String::new();
    let id = job.id.get();
    if let Some(checks) = job.checks.as_ref().filter(|c| c.reported < c.total) {
        let _ = writeln!(
            out,
            "{} of {} checks have no result yet. Look at what it made, then for each: qarig review {id} CHECK \
             passed|failed|blocked --reason \"what you saw\" --untested \"what you did not try\" [--evidence FILE]",
            checks.total - checks.reported,
            checks.total
        );
    }
    if let Some(line) = held_line(job) {
        let _ = writeln!(
            out,
            "{line}, with the programs left open there; go on with: qarig run --in {id} -- COMMAND, or let go of it \
             and close them: qarig release {id}"
        );
    }
    out
}

/// `screen on win-laptop stays with this job and those that go on from it until 15:20`.
fn held_line(job: &JobView) -> Option<String> {
    let hold = job.hold.as_ref()?;
    let names: Vec<&str> = hold.resources.iter().map(|r| r.as_str()).collect();
    let node = job.node.as_ref().map(|node| format!(" on {node}"));
    let until = hold.until.map(|at| format!(" until {at} (hub clock)"));
    Some(format!(
        "{}{} stays with this job and those that go on from it{}",
        names.join(", "),
        node.unwrap_or_default(),
        until.unwrap_or_default()
    ))
}

/// `job #7: step 2 of 3 (build), running`.
fn setup_text(setup: &SetupView) -> String {
    let how = match (setup.state, setup.verdict) {
        (JobState::Finished, Some(Verdict::Passed)) => "passed",
        (JobState::Finished, Some(_)) => "failed",
        (JobState::Finished, None) => "ended",
        (JobState::Queued, _) => "queued",
        _ => "running",
    };
    let mut text = match (setup.step, &setup.name) {
        (Some(step), Some(name)) => format!(
            "job {}: step {step} of {} ({name}), {how}",
            setup.job, setup.steps
        ),
        _ => format!("job {}: {} steps, {how}", setup.job, setup.steps),
    };
    if let Some(last) = setup.repairs.last() {
        let what = if setup.repairing {
            "repairing the environment"
        } else {
            "repaired by"
        };
        text.push_str(&format!("; {what}: job {last}"));
    }
    text
}

/// A question an agent waits with, in text of its own.
fn question_text(question: &QuestionView) -> String {
    let mut out = format!(
        "  the agent asks (question {}, until {}; untrusted):\n",
        question.question, question.expires_at
    );
    for line in question.untrusted_text.lines() {
        let _ = writeln!(out, "    {line}");
    }
    if let Some(tried) = &question.untrusted_tried {
        out.push_str("  it tried:\n");
        for line in tried.lines() {
            let _ = writeln!(out, "    {line}");
        }
    }
    out
}

/// Why a job needs whoever waits for it.
pub fn attention_line(item: &AttentionView) -> String {
    match (item.kind, &item.question) {
        (AttentionKind::Question, Some(question)) => format!(
            "{} waits for an answer: qarig answer {} \"...\"\n{}",
            item.job,
            item.job.get(),
            question_text(question).trim_end()
        ),
        (AttentionKind::PersonNeeded, _) => {
            let waiting = item.waiting_for.as_ref();
            let machine = waiting
                .and_then(|w| w.node.as_ref())
                .map_or("a machine", |node| node.as_str());
            let what = match waiting.map(|w| w.reason) {
                Some(WaitReason::LoggedOut) => {
                    format!("the agent is not logged in on {machine}: log in there")
                }
                Some(WaitReason::DiskLow) => match waiting.and_then(|w| w.room.as_ref()) {
                    Some(room) => format!(
                        "{machine} has too little room ({}): make room (qarig status --nodes), or dispatch it again with \
                         `--room GIB` when it needs less",
                        room_text(room)
                    ),
                    None => format!(
                        "the disk of {machine} is nearly full: make room (qarig status --nodes)"
                    ),
                },
                _ => format!("the screen of {machine} is locked: unlock it"),
            };
            format!("{} waits: {what}, and it starts by itself", item.job)
        }
        (AttentionKind::DiskLow, _) => {
            let (node, left) = match &item.disk {
                Some(disk) => (
                    disk.node.as_str(),
                    format!(", {} left", bytes_text(disk.free_bytes)),
                ),
                None => ("its machine", String::new()),
            };
            format!(
                "{} goes on, but the disk of {node} is nearly full{left}: have its agent remove what can be made again (qarig \
                 message), stop a job of yours there, or leave it. qarig status --nodes shows what jobs left",
                item.job
            )
        }
        (AttentionKind::Offline, _) => {
            format!(
                "{} runs on a machine that went away at {}",
                item.job, item.at
            )
        }
        _ => format!(
            "{} has been quiet for long: see qarig logs {}",
            item.job,
            item.job.get()
        ),
    }
}

/// How code of the dispatching machine differs from what was pushed, in a line.
pub fn local_code(changes: &LocalChanges) -> String {
    let base = changes.base.get(..10).unwrap_or(&changes.base);
    let branch = changes
        .branch
        .as_deref()
        .map(|branch| format!(" ({branch})"))
        .unwrap_or_default();
    let mut text = format!("local, at {base}{branch}");
    for (count, one, many) in [
        (
            changes.unpushed_commits,
            "commit not pushed",
            "commits not pushed",
        ),
        (
            changes.changed_count,
            "file not committed",
            "files not committed",
        ),
    ] {
        if count > 0 {
            let what = if count == 1 { one } else { many };
            let _ = write!(text, ", {count} {what}");
        }
    }
    text
}

/// `1.4 GB`.
pub fn bytes_text(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["bytes", "KB", "MB"] {
        if size < 1000.0 {
            return match unit {
                "bytes" => format!("{bytes} bytes"),
                _ => format!("{size:.1} {unit}"),
            };
        }
        size /= 1000.0;
    }
    format!("{size:.1} GB")
}

/// How much a series has left, and how long it stays at least.
pub fn left_size(left: &SeriesView) -> String {
    let until = left
        .remove_after
        .map(|at| format!(", removed after {at} unless a job goes on"))
        .unwrap_or_default();
    format!("{}{until}", bytes_text(left.bytes))
}

fn file_names(files: &[JobFile]) -> String {
    let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
    names.join(", ")
}

/// What was sent along with a job, for whoever dispatched it.
pub fn sent_along(local: Option<&LocalCode>, files: &[JobFile]) -> String {
    let mut out = String::new();
    if let Some(local) = local {
        let _ = writeln!(out, "  code: {}", local_code(&local.changes));
    }
    if !files.is_empty() {
        let _ = writeln!(out, "  files: {}", file_names(files));
    }
    out
}

/// The text of a dispatch result.
pub fn dispatch_line(response: &DispatchResponse, command: bool) -> String {
    let dedup = if response.deduplicated {
        " (deduplicated: an earlier dispatch with this key)"
    } else {
        ""
    };
    let earlier = response
        .earlier
        .as_ref()
        .map(|earlier| format!("\n  {}", earlier_line(earlier, command)));
    let again = response
        .made_again
        .as_ref()
        .map(|again| format!("\n  {}", again_line(again)));
    format!(
        "{} {} in task {}{dedup}{}{}",
        response.job,
        wire(&response.state),
        response.task,
        earlier.unwrap_or_default(),
        again.unwrap_or_default()
    )
}

/// That the directory the job goes on in was gone, and what is in it now.
fn again_line(again: &MadeAgain) -> String {
    let with = match &again.git_ref {
        Some(git_ref) => format!("at {git_ref}"),
        None => "with the code sent along".to_owned(),
    };
    let steps = match again.steps {
        0 => "; what was installed and built there is gone".to_owned(),
        1 => "; its setup step runs again".to_owned(),
        n => format!("; all {n} setup steps run again"),
    };
    let missing = if again.missing_files.is_empty() {
        String::new()
    } else {
        format!(
            "; no longer kept, send them again if they are needed: {}",
            again.missing_files.join(", ")
        )
    };
    format!(
        "the directory of {} was removed for its age and is made again {with}{steps}{missing}",
        again.job
    )
}

/// That the task has a directory already, so that this job would not have needed a new one.
pub fn earlier_line(earlier: &EarlierDirectory, command: bool) -> String {
    let job = earlier.job.get();
    let size = earlier
        .bytes
        .map(|bytes| format!(" ({})", bytes_text(bytes)))
        .unwrap_or_default();
    let how = if command {
        format!("qarig run --in {job}")
    } else {
        format!("qarig continue {job}")
    };
    format!(
        "the task has a directory on {} already{size}, with what {} installed there: next time go on in it with `{how}`",
        earlier.node, earlier.job
    )
}

/// How a job changed the free space of its node, and what it left in its directory.
fn disk_line(disk: &DiskView) -> Option<String> {
    let mut parts = Vec::new();
    if let Some((before, after)) = disk.free_before.zip(disk.free_after) {
        parts.push(format!(
            "{} free, {} {} than before it",
            bytes_text(after),
            bytes_text(before.abs_diff(after)),
            if after > before { "more" } else { "less" }
        ));
    }
    if let Some(bytes) = disk.directory_bytes {
        parts.push(format!("{} in its directory", bytes_text(bytes)));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// Why a job has no room: `9.0 GB needed, 7.1 GB free`.
fn room_text(room: &RoomNeeded) -> String {
    let kept = match room.kept_bytes {
        0 => String::new(),
        bytes => format!(", {} of that kept for jobs before it", bytes_text(bytes)),
    };
    format!(
        "{} needed for its directory, {} free{kept}",
        bytes_text(room.needed_bytes),
        bytes_text(room.free_bytes)
    )
}

/// The text of a stop or cancel result.
pub fn action_line(response: &JobActionResponse) -> String {
    let changed = if response.changed {
        ""
    } else {
        " (nothing to do)"
    };
    format!("{}{changed}", job_line(&response.job))
}

/// Agent definitions.
pub fn agents_table(agents: &[AgentView]) -> String {
    let mut out = String::from("AGENT            RUNTIME       MODEL            PERMISSIONS\n");
    for agent in agents {
        let _ = writeln!(
            out,
            "{:<16} {:<13} {:<16} {}",
            agent.name.as_str(),
            agent.runtime.to_string(),
            agent.model.as_deref().unwrap_or("(newest)"),
            wire(&agent.permissions)
        );
    }
    out
}

/// Nodes.
pub fn nodes_table(nodes: &[NodeView]) -> String {
    let mut out = String::from("NODE         ONLINE  RUNNING  RUNTIMES\n");
    for node in nodes {
        let runtimes: Vec<String> = node
            .runtimes
            .iter()
            .map(|r| {
                let version = r.version.as_deref().unwrap_or("?");
                if r.installed {
                    format!("{} {version}", r.runtime)
                } else {
                    format!("{} (not installed)", r.runtime)
                }
            })
            .collect();
        let _ = writeln!(
            out,
            "{:<12} {:<7} {:>3}/{:<4} {}{}",
            node.name.as_str(),
            if node.online { "yes" } else { "no" },
            node.running,
            node.max_parallel,
            runtimes.join(", "),
            node_notes(node)
        );
        if let Some(storage) = &node.storage {
            storage_lines(&mut out, node, storage);
        }
        for installed in &node.installed {
            let _ = writeln!(
                out,
                "  installed: {} (job {}, {})",
                installed.title,
                installed.job.get(),
                installed.at
            );
        }
    }
    out
}

/// What jobs left on a node's disk, and what of it stays after its time.
fn storage_lines(out: &mut String, node: &NodeView, storage: &StorageView) {
    let free = storage
        .free_bytes
        .map_or_else(|| "?".to_owned(), bytes_text);
    let _ = writeln!(
        out,
        "  {}: {free} free{}, {} left by jobs",
        storage.root,
        match storage.reserved_bytes {
            0 => String::new(),
            bytes => format!(" ({} of it kept for jobs that run)", bytes_text(bytes)),
        },
        bytes_text(storage.used_bytes)
    );
    for dir in &storage.kept {
        let size = dir
            .bytes
            .map(|bytes| format!(" ({})", bytes_text(bytes)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  stays: {}{size}, job {}: {}",
            dir.path,
            dir.job.get(),
            dir.reason
        );
    }
    if storage.more > 0 {
        let _ = writeln!(out, "  ... and {} more", storage.more);
    }
    if !storage.kept.is_empty() {
        let _ = writeln!(
            out,
            "  what nobody needs: qarig node remove-dir {} <directory>",
            node.name
        );
    }
}

/// What is wrong with a node's tunnel, and why it gets no new jobs, or only the last ones:
/// draining, its quota used up.
fn node_notes(node: &NodeView) -> String {
    let mut notes = Vec::new();
    if let Some(tunnel) = &node.tunnel {
        let error = tunnel
            .last_error
            .as_ref()
            .map(|e| format!(": {e}"))
            .unwrap_or_default();
        match tunnel.state {
            TunnelState::Up if node.online => {}
            TunnelState::Up => {
                notes.push("tunnel up, but its node program is not connected".to_owned());
            }
            _ => notes.push(format!("tunnel {}{error}", wire(&tunnel.state))),
        }
    }
    if node.draining {
        notes.push("draining".to_owned());
    }
    if node.storage.as_ref().is_some_and(|storage| storage.low) {
        notes.push("disk nearly full, gets no job that needs a new directory".to_owned());
    }
    for quota in &node.quota {
        let state = match quota.state {
            QuotaState::Exhausted => "quota used up",
            QuotaState::CreditsOnly => "quota used up, runs on credits",
            _ => continue,
        };
        let until = quota
            .resets_at
            .map(|at| format!(", resets {at}"))
            .unwrap_or_default();
        notes.push(format!("{}: {state}{until}", quota.runtime));
    }
    if notes.is_empty() {
        String::new()
    } else {
        format!(" [{}]", notes.join("; "))
    }
}

/// A task header line.
pub fn task_line(task: &TaskView) -> String {
    match &task.title {
        Some(title) => format!("task {} - {title}", task.id),
        None => format!("task {}", task.id),
    }
}

/// One step: sequence number, kind and its text (agent text, untrusted).
pub fn step_text(step: &StepView) -> String {
    let kind = step.untrusted.kind().as_str();
    let body = match &step.untrusted {
        StepPayload::Thinking { text } => text.clone(),
        StepPayload::Message { markdown } => markdown.clone(),
        StepPayload::ToolCall { title, status, .. } => format!("{title} [{}]", wire(status)),
        StepPayload::ToolResult {
            status,
            output,
            exit_code,
            ..
        } => {
            let code = exit_code.map(|c| format!(" exit {c}")).unwrap_or_default();
            format!("[{}{code}] {output}", wire(status))
        }
        StepPayload::FileChange { path, change, .. } => format!("{} {path}", wire(change)),
        StepPayload::Plan { entries } => entries
            .iter()
            .map(|e| format!("[{}] {}", wire(&e.status), e.content))
            .collect::<Vec<_>>()
            .join("\n"),
        StepPayload::Usage { tokens, model } => format!(
            "{} tokens{}",
            tokens.total(),
            model
                .as_deref()
                .map(|m| format!(" ({m})"))
                .unwrap_or_default()
        ),
        StepPayload::Error { message, code } => match code {
            Some(code) => format!("{code}: {message}"),
            None => message.clone(),
        },
        StepPayload::Lifecycle { event, text } => match text {
            Some(text) => format!("{event}: {text}"),
            None => event.clone(),
        },
        _ => String::new(),
    };
    let cut = if step.truncated { " [cut]" } else { "" };
    let mut out = format!("[{}] {kind}{cut}", step.seq);
    for line in body.lines() {
        let _ = write!(out, "\n    {line}");
    }
    out
}

#[cfg(test)]
mod tests {
    use qarig_protocol::api::{LowDisk, WaitingFor};
    use qarig_protocol::ids::{JobId, NodeName};

    use super::*;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn what_a_job_did_to_the_disk_is_one_line() {
        let line = |before: Option<u64>, after: Option<u64>, directory: Option<u64>| {
            disk_line(&DiskView {
                free_before: before.map(|gb| gb * GB),
                free_after: after.map(|gb| gb * GB),
                directory_bytes: directory.map(|gb| gb * GB),
            })
        };
        assert_eq!(
            line(Some(20), Some(13), Some(6)).as_deref(),
            Some("13.0 GB free, 7.0 GB less than before it; 6.0 GB in its directory")
        );
        assert_eq!(
            line(Some(13), Some(20), None).as_deref(),
            Some("20.0 GB free, 7.0 GB more than before it")
        );
        assert_eq!(line(Some(13), None, None), None);
    }

    #[test]
    fn a_directory_made_again_says_what_is_in_it_and_what_is_not() {
        let mut again = MadeAgain {
            job: JobId::new(4),
            git_ref: Some("abc".to_owned()),
            steps: 2,
            missing_files: vec!["setup.exe".to_owned()],
        };
        let said = again_line(&again);
        for part in ["at abc", "all 2 setup steps run again", "setup.exe"] {
            assert!(said.contains(part), "{said}");
        }
        (again.git_ref, again.steps) = (None, 0);
        again.missing_files.clear();
        let said = again_line(&again);
        assert!(
            said.ends_with("what was installed and built there is gone"),
            "{said}"
        );
        assert!(said.contains("with the code sent along"), "{said}");
    }

    /// Whoever reads it has to know what to do, without asking again.
    #[test]
    fn a_lack_of_room_says_how_much_and_what_helps() {
        let mut item = AttentionView {
            job: JobId::new(4),
            kind: AttentionKind::PersonNeeded,
            at: qarig_protocol::Timestamp::now(),
            question: None,
            waiting_for: Some(WaitingFor {
                reason: WaitReason::DiskLow,
                resource: None,
                node: Some(NodeName::new("n")),
                held_by: None,
                resets_at: None,
                room: Some(RoomNeeded {
                    needed_bytes: 9 * GB,
                    free_bytes: 7 * GB,
                    kept_bytes: 0,
                }),
            }),
            disk: None,
        };
        let said = attention_line(&item);
        for part in ["9.0 GB needed for its directory, 7.0 GB free", "--room GIB"] {
            assert!(said.contains(part), "{said}");
        }
        item.kind = AttentionKind::DiskLow;
        item.disk = Some(LowDisk {
            node: NodeName::new("n"),
            free_bytes: 4 * GB,
        });
        let said = attention_line(&item);
        assert!(
            said.contains("the disk of n is nearly full, 4.0 GB left"),
            "{said}"
        );
        let earlier = EarlierDirectory {
            job: JobId::new(3),
            node: NodeName::new("n"),
            bytes: Some(6 * GB),
        };
        assert!(earlier_line(&earlier, true).contains("`qarig run --in 3`"));
        assert!(earlier_line(&earlier, false).contains("(6.0 GB)"));
    }
}
