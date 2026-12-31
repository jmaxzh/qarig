//! A command instead of an agent (`qarig run`, ADR 0033): the node starts a program with its
//! arguments and reports what it printed and how it ended. No model is involved, so it costs no
//! quota.
//!
//! It is a [`Runtime`] like the agents', so everything around a job is the same: the queue,
//! devices, worktrees, stopping, the raw archive, at most one execution. The "prompt" is the
//! command line as a JSON array of strings. No shell reads it: a pipe or a variable needs a shell
//! named by the caller.
//!
//! The steps of a setup ([`SetupPlan`]) run the same way, one after the other in one attempt, until
//! one fails. Which step it is at is a `plan` step: the hub reads it from there.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use qarig_platform::{AttemptMarker, ProcessTree};
use qarig_protocol::domain::{RuntimeId, SetupPlan, SetupStep};
use qarig_protocol::ids::SessionId;
use qarig_protocol::node::{ExitInfo, ProcessEnd, ProcessIdentity};
use qarig_protocol::steps::{PlanEntry, PlanEntryStatus, StepPayload, ToolKind, ToolStatus};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::RuntimeError;
use crate::approval::{AgentRequest, Decision};
use crate::archive::Direction;
use crate::info::{QuotaSnapshot, RuntimeInfo};
use crate::io::{
    SessionEvent, SessionExit, SessionIo, TurnEnd, TurnStatus, VerdictOutcome, exit_info,
};
use crate::job::{JobDir, JobSpec};
use crate::plan::{EnvValue, LaunchPlan};
use crate::runtime::{AgentSession, Artifact, Runtime, SessionRef};

/// How much of the end of the output goes with the result. The whole output is in the raw
/// archive.
const TAIL_BYTES: usize = 32 * 1024;

/// The longest part of one line that is kept.
const LINE_BYTES: usize = 8 * 1024;

/// How often the latest output is shown while the command runs.
const SHOW_INTERVAL: Duration = Duration::from_secs(10);

/// How much of it is shown.
const SHOW_BYTES: usize = 2 * 1024;

/// How long the output may stay open after the program ended: something it started may still
/// hold it.
const OUTPUT_GRACE: Duration = Duration::from_secs(2);

/// How long ending the process tree may take.
const KILL_TIMEOUT: Duration = Duration::from_secs(10);

/// The step parser's name.
const PARSER: &str = "command/1";

/// Runs commands ([`RuntimeId::Command`]).
#[derive(Debug, Clone, Default)]
pub struct CommandRuntime;

/// What `start` needs besides the command line.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionPlan {
    job: qarig_protocol::ids::JobId,
    attempt: qarig_protocol::ids::AttemptNo,
    lease_epoch: qarig_protocol::ids::LeaseEpoch,
    job_dir: PathBuf,
    /// The command line as it was given; empty for a setup.
    command: Vec<String>,
    /// The steps of a setup.
    #[serde(default)]
    setup: Option<SetupPlan>,
}

/// What a job's prompt says to run.
enum Work {
    Command(Vec<String>),
    Setup(SetupPlan),
}

fn work(prompt: &str) -> Result<Work, String> {
    if !prompt.trim_start().starts_with('{') {
        return command_line(prompt).map(Work::Command);
    }
    let plan: SetupPlan =
        serde_json::from_str(prompt).map_err(|e| format!("not the steps of a setup: {e}"))?;
    if plan.steps.is_empty() || plan.done as usize >= plan.steps.len() {
        return Err("the setup has no step to run".to_owned());
    }
    match plan.steps.iter().find_map(SetupStep::problem) {
        Some(problem) => Err(problem),
        None => Ok(Work::Setup(plan)),
    }
}

/// The command line in a job's prompt.
pub fn command_line(prompt: &str) -> Result<Vec<String>, String> {
    let command: Vec<String> = serde_json::from_str(prompt)
        .map_err(|e| format!("the command is not a JSON array of strings: {e}"))?;
    if command.first().is_none_or(|program| program.is_empty()) {
        return Err("the command is empty".to_owned());
    }
    if command.iter().any(|part| part.contains('\0')) {
        return Err("the command contains a NUL character".to_owned());
    }
    Ok(command)
}

/// The program `name` stands for: a path as it is, relative ones in `cwd`; a plain name is
/// looked for on `PATH`, on Windows also with the endings of `PATHEXT` (`pnpm` is `pnpm.cmd`),
/// which starting a process does not do by itself.
fn find_program(name: &str, cwd: &Path) -> Option<PathBuf> {
    let given = Path::new(name);
    let endings: Vec<String> = if cfg!(windows) {
        let list = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
        let list = list.split(';').filter(|e| !e.is_empty()).map(str::to_owned);
        match given.extension() {
            Some(_) => std::iter::once(String::new()).chain(list).collect(),
            None => list.collect(),
        }
    } else {
        vec![String::new()]
    };
    let with_endings = |base: PathBuf| {
        endings.iter().find_map(|ending| {
            let mut path = base.clone().into_os_string();
            path.push(ending);
            let path = PathBuf::from(path);
            path.is_file().then_some(path)
        })
    };
    if given.components().count() > 1 || given.is_absolute() {
        return with_endings(cwd.join(given));
    }
    // What an earlier job installed is found without starting the node again.
    std::env::split_paths(&qarig_platform::search_path().or_else(|| std::env::var_os("PATH"))?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| with_endings(dir.join(given)))
}

#[async_trait]
impl Runtime for CommandRuntime {
    fn id(&self) -> RuntimeId {
        RuntimeId::Command
    }

    async fn detect(&self) -> RuntimeInfo {
        RuntimeInfo {
            installed: true,
            ..RuntimeInfo::not_installed(self.id())
        }
    }

    async fn quota(&self) -> Option<QuotaSnapshot> {
        None
    }

    async fn prepare(&self, job: &JobSpec, dir: &JobDir) -> Result<LaunchPlan, RuntimeError> {
        let cwd = qarig_platform::paths::plain(&job.working_dir);
        let places = job.places.as_ref().filter(|_| job.names_places);
        let fill = |command: Vec<String>| match places {
            Some(places) => command
                .iter()
                .map(|part| places.fill(part))
                .collect::<Result<Vec<_>, _>>()
                .map_err(RuntimeError::InvalidPlan),
            None => Ok(command),
        };
        let (command, setup) = match work(&job.prompt).map_err(RuntimeError::InvalidPlan)? {
            Work::Command(command) => (fill(command)?, None),
            Work::Setup(mut plan) => {
                for step in &mut plan.steps {
                    step.command = fill(std::mem::take(&mut step.command))?;
                }
                (Vec::new(), Some(plan))
            }
        };
        let program = match &setup {
            None => find_program(&command[0], &cwd)
                .ok_or_else(|| RuntimeError::InvalidPlan(no_program(&command[0])))?,
            // Each step looks for its own when its turn comes: an earlier one may install it.
            Some(plan) => PathBuf::from(&plan.steps[plan.done as usize].command[0]),
        };
        let session = SessionPlan {
            job: job.job,
            attempt: job.attempt,
            lease_epoch: job.lease_epoch,
            job_dir: dir.path().to_path_buf(),
            command: command.clone(),
            setup,
        };
        Ok(LaunchPlan {
            runtime: self.id(),
            program,
            args: command.get(1..).unwrap_or_default().to_vec(),
            env: job
                .base_env()
                .into_iter()
                .chain(job.places.iter().flat_map(|places| temporary(&places.temp)))
                .collect(),
            mcp_env: Default::default(),
            env_remove: Vec::new(),
            cwd,
            files: Vec::new(),
            copies: Vec::new(),
            session: serde_json::to_value(session)
                .map_err(|e| RuntimeError::InvalidPlan(e.to_string()))?,
        })
    }

    async fn start(
        &self,
        plan: LaunchPlan,
        io: SessionIo,
    ) -> Result<Box<dyn AgentSession>, RuntimeError> {
        let session: SessionPlan = serde_json::from_value(plan.session.clone())
            .map_err(|e| RuntimeError::InvalidPlan(format!("not a command's plan: {e}")))?;
        let marker = plan
            .env
            .get(qarig_platform::ATTEMPT_MARKER_ENV_VAR)
            .and_then(|value| match value {
                EnvValue::Literal(value) => Some(AttemptMarker::from_value(value.clone())),
                _ => None,
            });
        let tree = match &session.setup {
            None => Some(spawn(plan.command()?, marker.as_ref(), &io).await?),
            // Its programs are started, and reported, one by one.
            Some(_) => None,
        };
        // One execution, one id: there is nothing to go on from.
        let session_id = SessionId::new(format!(
            "command-{}-{}",
            session.job.get(),
            session.lease_epoch.get()
        ));
        io.events
            .emit(SessionEvent::SessionStarted {
                session_id: session_id.clone(),
                runtime_version: None,
                transcript: None,
            })
            .await?;
        let reference = SessionRef {
            runtime: plan.runtime.clone(),
            job: session.job,
            attempt: session.attempt,
            lease_epoch: session.lease_epoch,
            session_id,
            job_dir: session.job_dir,
            working_dir: plan.cwd.clone(),
            transcript: None,
            runtime_version: None,
        };
        let (stop, stopped) = mpsc::unbounded_channel();
        let exit = Arc::new(Mutex::new(None));
        let running = match (tree, session.setup) {
            (Some(tree), _) => {
                tokio::spawn(run(tree, session.command, io, stopped, Arc::clone(&exit)))
            }
            (None, Some(setup)) => {
                let programs = Programs { plan, marker };
                tokio::spawn(run_setup(programs, setup, io, stopped, Arc::clone(&exit)))
            }
            (None, None) => return Err(RuntimeError::InvalidPlan("nothing to run".to_owned())),
        };
        Ok(Box::new(CommandSession {
            reference,
            stop,
            exit,
            running: Some(running),
        }))
    }

    async fn collect(&self, _session: &SessionRef) -> Result<Vec<Artifact>, RuntimeError> {
        Ok(Vec::new())
    }
}

/// The variables programs look for their temporary directory in. An agent keeps its own: its
/// plugins talk to other programs through files there.
fn temporary(dir: &Path) -> impl Iterator<Item = (String, EnvValue)> {
    let mut dir = dir.to_string_lossy().into_owned();
    if cfg!(target_os = "macos") {
        // As the system writes it: scripts append names to it.
        dir.push('/');
    }
    ["TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .filter(|name| cfg!(windows) || *name == "TMPDIR" || std::env::var_os(name).is_some())
        .map(move |name| (name.to_owned(), EnvValue::Literal(dir.clone())))
}

fn no_program(name: &str) -> String {
    format!(
        "there is no program `{name}` here. If it is a tool that is missing: install it on this machine (`qarig run --installs`), \
         then run this again. The next jobs here have it too"
    )
}

/// Starts a program and reports its process.
async fn spawn(
    mut command: tokio::process::Command,
    marker: Option<&AttemptMarker>,
    io: &SessionIo,
) -> Result<ProcessTree, RuntimeError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut tree = ProcessTree::spawn(command)?;
    if let Some(marker) = marker {
        tree = tree.with_marker(marker.clone());
    }
    let identity = tree.identity();
    io.events
        .emit(SessionEvent::Spawned {
            process: ProcessIdentity {
                pid: identity.pid,
                start_time: identity.start_time,
            },
        })
        .await?;
    Ok(tree)
}

/// The end of the output.
#[derive(Default)]
struct Tail {
    lines: VecDeque<String>,
    bytes: usize,
    cut: bool,
}

impl Tail {
    fn push(&mut self, line: String) {
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        while self.bytes > TAIL_BYTES && self.lines.len() > 1 {
            if let Some(gone) = self.lines.pop_front() {
                self.bytes -= gone.len() + 1;
                self.cut = true;
            }
        }
    }

    /// The last lines that fit into `max` bytes, whole.
    fn text(&self, max: usize) -> String {
        let mut size = 0;
        let kept = self
            .lines
            .iter()
            .rev()
            .take_while(|line| {
                size += line.len() + 1;
                size <= max
            })
            .count()
            .max(1);
        let skipped = self.lines.len().saturating_sub(kept);
        let lines: Vec<&str> = self
            .lines
            .iter()
            .skip(skipped)
            .map(String::as_str)
            .collect();
        lines.join("\n")
    }
}

/// Archives a stream line by line and hands the lines on as text, without colours. After `leave`
/// it only empties the stream: a program that goes on would fail to print otherwise.
async fn read<R: AsyncRead + Unpin>(
    stream: Option<R>,
    direction: Direction,
    io: Arc<SessionIo>,
    lines: mpsc::Sender<String>,
    mut leave: watch::Receiver<bool>,
) {
    let Some(stream) = stream else { return };
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = Vec::new();
        let read = tokio::select! {
            biased;
            _ = leave.wait_for(|left| *left) => None,
            read = reader.read_until(b'\n', &mut line) => Some(read),
        };
        match read {
            None => break,
            Some(Ok(0) | Err(_)) => return,
            Some(Ok(_)) => {}
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        let _ = io.archive.append(direction, &line);
        // A progress bar rewrites its line: only what it left there counts.
        let shown = line.rsplit(|b| *b == b'\r').next().unwrap_or(&line);
        let shown = &shown[..shown.len().min(LINE_BYTES)];
        let text = io.redactor.redact(shown).into_owned();
        if lines
            .send(without_escapes(&qarig_platform::console_text(&text)))
            .await
            .is_err()
        {
            break;
        }
    }
    // The session's events only end when nobody holds them any more.
    drop((io, lines));
    let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
}

/// `text` without terminal control sequences.
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// How a program ended.
struct Ran {
    info: ExitInfo,
    was_stopped: bool,
    tail: Tail,
}

impl Ran {
    fn good(&self) -> bool {
        self.info.code == Some(0) && !self.was_stopped
    }

    /// `exit code 1`.
    fn ended(&self) -> String {
        match (&self.info.code, &self.info.signal) {
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(signal)) => format!("ended by {signal}"),
            (None, None) => "no exit code".to_owned(),
        }
    }

    /// The end of the output, below `first`.
    fn report(&self, first: &str) -> String {
        let note = if self.tail.cut {
            " (the end of the output)"
        } else {
            ""
        };
        format!("{first}{note}\n\n{}", self.tail.text(TAIL_BYTES))
    }
}

/// Waits for a program, showing its output meanwhile, and ends what it leaves running, or hands it
/// over ([`SessionIo::left`]). In the steps it is the tool call `call_id`.
async fn watch(
    mut tree: ProcessTree,
    call_id: &str,
    title: String,
    command: &[String],
    io: &Arc<SessionIo>,
    stopped: &mut mpsc::UnboundedReceiver<()>,
) -> Result<Ran, RuntimeError> {
    let started = std::time::Instant::now();
    let _ = io
        .events
        .step(
            None,
            PARSER,
            StepPayload::ToolCall {
                call_id: call_id.to_owned(),
                tool_kind: ToolKind::Command,
                title,
                input: serde_json::json!({ "command": command }),
                status: ToolStatus::InProgress,
                mcp_server: None,
            },
        )
        .await;
    let (sender, mut lines) = mpsc::channel(256);
    let (leave, left) = watch::channel(false);
    let readers = [
        tokio::spawn(read(
            tree.take_stdout(),
            Direction::Recv,
            Arc::clone(io),
            sender.clone(),
            left.clone(),
        )),
        tokio::spawn(read(
            tree.take_stderr(),
            Direction::Stderr,
            Arc::clone(io),
            sender,
            left,
        )),
    ];
    let mut tail = Tail::default();
    let mut fresh = false;
    let mut open = true;
    let mut was_stopped = false;
    let mut show = tokio::time::interval(SHOW_INTERVAL);
    show.reset();
    let mut look = tokio::time::interval(Duration::from_millis(50));
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut drain_until: Option<tokio::time::Instant> = None;
    let mut status = None;
    loop {
        tokio::select! {
            line = lines.recv(), if open => match line {
                Some(line) => { tail.push(line); fresh = true; }
                None => open = false,
            },
            _ = show.tick() => if fresh {
                fresh = false;
                let _ = io.events.step(None, PARSER, StepPayload::Message { markdown: tail.text(SHOW_BYTES) }).await;
            },
            Some(()) = stopped.recv(), if !was_stopped => {
                was_stopped = true;
                let _ = tree.start_kill();
            }
            _ = look.tick() => {
                if status.is_none() {
                    status = tree.root_try_wait()?;
                    if status.is_some() {
                        drain_until = Some(tokio::time::Instant::now() + OUTPUT_GRACE);
                    }
                }
            }
        }
        if status.is_some()
            && (!open || drain_until.is_some_and(|until| tokio::time::Instant::now() >= until))
        {
            break;
        }
    }
    let keep = match &io.left {
        Some(place) if !was_stopped && tree.descendants_alive().unwrap_or(false) => Some(place),
        _ => None,
    };
    if let Some(place) = keep {
        leave.send_replace(true);
        place.put(tree);
    } else {
        // What it left running holds the output; nothing of a job outlives it.
        let _ = tree.kill_tree(KILL_TIMEOUT).await;
        for reader in readers {
            reader.abort();
        }
    }
    while let Ok(line) = lines.try_recv() {
        tail.push(line);
    }
    let end = if was_stopped {
        ProcessEnd::Killed
    } else {
        ProcessEnd::Exited
    };
    let info = status.map_or(
        ExitInfo {
            code: None,
            signal: None,
            end,
        },
        |status| exit_info(status, end),
    );
    let ran = Ran {
        info,
        was_stopped,
        tail,
    };
    let _ = io
        .events
        .step(
            None,
            PARSER,
            StepPayload::ToolResult {
                call_id: call_id.to_owned(),
                status: if ran.good() {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Failed
                },
                output: ran.tail.text(TAIL_BYTES),
                exit_code: ran.info.code.and_then(|code| i32::try_from(code).ok()),
                duration_ms: u64::try_from(started.elapsed().as_millis()).ok(),
            },
        )
        .await;
    Ok(ran)
}

/// Runs a command and reports how it ended.
async fn run(
    tree: ProcessTree,
    command: Vec<String>,
    io: SessionIo,
    mut stopped: mpsc::UnboundedReceiver<()>,
    exit: Arc<Mutex<Option<ExitInfo>>>,
) -> Result<(), RuntimeError> {
    let io = Arc::new(io);
    let title = command.join(" ");
    let ran = watch(tree, "command", title, &command, &io, &mut stopped).await?;
    *exit.lock().unwrap_or_else(PoisonError::into_inner) = Some(ran.info.clone());
    let ended = ran.ended();
    finish(
        &io,
        ran.report(&ended),
        (!ran.was_stopped).then_some((ran.good(), ended)),
    )
    .await
}

/// How the programs of a setup are started.
struct Programs {
    /// Everything but the program, its arguments and its directory.
    plan: LaunchPlan,
    marker: Option<AttemptMarker>,
}

impl Programs {
    /// Starts the program of a step. The error is why it cannot be started.
    async fn start(&self, step: &SetupStep, io: &SessionIo) -> Result<ProcessTree, String> {
        let cwd = match &step.dir {
            Some(dir) => self.plan.cwd.join(dir),
            None => self.plan.cwd.clone(),
        };
        if !cwd.is_dir() {
            return Err(format!("there is no directory `{}`", cwd.display()));
        }
        let program =
            find_program(&step.command[0], &cwd).ok_or_else(|| no_program(&step.command[0]))?;
        let plan = LaunchPlan {
            program,
            args: step.command[1..].to_vec(),
            cwd,
            ..self.plan.clone()
        };
        let command = plan.command().map_err(|e| e.to_string())?;
        spawn(command, self.marker.as_ref(), io)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Runs the steps of a setup until one fails.
async fn run_setup(
    programs: Programs,
    setup: SetupPlan,
    io: SessionIo,
    mut stopped: mpsc::UnboundedReceiver<()>,
    exit: Arc<Mutex<Option<ExitInfo>>>,
) -> Result<(), RuntimeError> {
    let io = Arc::new(io);
    let total = setup.steps.len();
    let mut last = None;
    for (at, step) in setup.steps.iter().enumerate().skip(setup.done as usize) {
        // Before the step starts: should the node end now, the hub knows which one it was.
        let _ = io
            .events
            .step(None, PARSER, progress(&setup.steps, at))
            .await;
        let number = at + 1;
        if stopped.try_recv().is_ok() {
            *exit.lock().unwrap_or_else(PoisonError::into_inner) = Some(ExitInfo {
                code: None,
                signal: None,
                end: ProcessEnd::Killed,
            });
            let text = format!("stopped before step {number} of {total} ({})", step.name);
            return finish(&io, text, None).await;
        }
        let tree = match programs.start(step, &io).await {
            Ok(tree) => tree,
            Err(why) => {
                *exit.lock().unwrap_or_else(PoisonError::into_inner) = Some(ExitInfo {
                    code: None,
                    signal: None,
                    end: ProcessEnd::Exited,
                });
                let text = format!("step {number} of {total} ({}) failed: {why}", step.name);
                return finish(&io, text.clone(), Some((false, text))).await;
            }
        };
        let title = format!("{}: {}", step.name, step.command.join(" "));
        let call = format!("step-{number}");
        let ran = watch(tree, &call, title, &step.command, &io, &mut stopped).await?;
        *exit.lock().unwrap_or_else(PoisonError::into_inner) = Some(ran.info.clone());
        if !ran.good() {
            let how = if ran.was_stopped {
                "stopped".to_owned()
            } else {
                format!("failed: {}", ran.ended())
            };
            let text = format!("step {number} of {total} ({}) {how}", step.name);
            return finish(
                &io,
                ran.report(&text),
                (!ran.was_stopped).then_some((false, text)),
            )
            .await;
        }
        last = Some(ran);
    }
    let _ = io
        .events
        .step(None, PARSER, progress(&setup.steps, total))
        .await;
    let text = format!("{total} of {total} steps passed");
    let report = last.map_or_else(|| text.clone(), |ran| ran.report(&text));
    finish(&io, report, Some((true, text))).await
}

/// The steps of a setup with the one at `at` running and those before it done.
fn progress(steps: &[SetupStep], at: usize) -> StepPayload {
    StepPayload::Plan {
        entries: steps
            .iter()
            .enumerate()
            .map(|(i, step)| PlanEntry {
                content: step.name.clone(),
                status: match i.cmp(&at) {
                    std::cmp::Ordering::Less => PlanEntryStatus::Completed,
                    std::cmp::Ordering::Equal => PlanEntryStatus::InProgress,
                    std::cmp::Ordering::Greater => PlanEntryStatus::Pending,
                },
            })
            .collect(),
    }
}

/// Reports the end: the last message and, unless it was stopped, whether it was good, with one
/// line about it.
async fn finish(
    io: &SessionIo,
    message: String,
    verdict: Option<(bool, String)>,
) -> Result<(), RuntimeError> {
    if !message.is_empty() {
        let _ = io
            .events
            .step(None, PARSER, StepPayload::Message { markdown: message })
            .await;
    }
    let stopped = verdict.is_none();
    if let Some((good, summary)) = verdict {
        let verdict = serde_json::json!({
            "verdict": if good { "passed" } else { "failed" },
            "summary": summary,
        });
        let _ = io
            .events
            .emit(SessionEvent::Verdict(VerdictOutcome::parse(Some(
                &verdict.to_string(),
            ))))
            .await;
    }
    io.events
        .emit(SessionEvent::TurnEnded(TurnEnd {
            turn_id: None,
            status: if stopped {
                TurnStatus::Interrupted
            } else {
                TurnStatus::Completed
            },
            error: None,
        }))
        .await
}

/// A command that runs or ran.
struct CommandSession {
    reference: SessionRef,
    stop: mpsc::UnboundedSender<()>,
    exit: Arc<Mutex<Option<ExitInfo>>>,
    running: Option<JoinHandle<Result<(), RuntimeError>>>,
}

#[async_trait]
impl AgentSession for CommandSession {
    fn session_id(&self) -> &SessionId {
        &self.reference.session_id
    }

    fn session_ref(&self) -> SessionRef {
        self.reference.clone()
    }

    /// It runs since it was started.
    async fn send(&mut self, _prompt: &str) -> Result<(), RuntimeError> {
        Ok(())
    }

    async fn interrupt(&mut self) -> Result<(), RuntimeError> {
        let _ = self.stop.send(());
        Ok(())
    }

    async fn on_request(&mut self, _request: AgentRequest) -> Result<Decision, RuntimeError> {
        Err(RuntimeError::NotImplemented("a command asks nothing"))
    }

    async fn dispose(mut self: Box<Self>, _grace: Duration) -> Result<SessionExit, RuntimeError> {
        let _ = self.stop.send(());
        if let Some(mut running) = self.running.take()
            && tokio::time::timeout(KILL_TIMEOUT + OUTPUT_GRACE, &mut running)
                .await
                .is_err()
        {
            // Dropping the tree ends it as well.
            running.abort();
            let _ = running.await;
        }
        let exit = self
            .exit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        exit.map(|exit| SessionExit { exit })
            .ok_or(RuntimeError::SessionEnded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_is_a_list_of_strings() {
        assert_eq!(
            command_line(r#"["git","log","-1 | sort"]"#).ok(),
            Some(vec!["git".into(), "log".into(), "-1 | sort".into()])
        );
        for bad in ["git log", "[]", r#"[""]"#, "[1]", "[\"a\\u0000b\"]"] {
            assert!(command_line(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_tail_keeps_whole_lines_and_says_that_it_was_cut() {
        let mut tail = Tail::default();
        for n in 0..10_000 {
            tail.push(format!("line {n}"));
        }
        assert!(tail.cut && tail.bytes <= TAIL_BYTES);
        assert!(tail.text(TAIL_BYTES).ends_with("line 9998\nline 9999"));
        assert_eq!(tail.text(20), "line 9998\nline 9999");
        assert_eq!(Tail::default().text(20), "");
    }

    #[test]
    fn colours_and_control_characters_are_left_out() {
        assert_eq!(
            without_escapes("\u{1b}[32mok\u{1b}[0m\u{7}\tdone"),
            "ok\tdone"
        );
        assert_eq!(without_escapes("\u{1b}"), "");
    }

    #[test]
    fn programs_are_found_as_a_shell_would() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let name = if cfg!(windows) { "tool.cmd" } else { "tool" };
        std::fs::write(dir.path().join(name), "").unwrap_or_else(|e| panic!("{e}"));
        assert!(find_program("./tool", dir.path()).is_some());
        assert!(find_program("git", dir.path()).is_some());
        assert_eq!(find_program("no-such-program-anywhere", dir.path()), None);
        // Not from the working directory, whose content is what is tested.
        assert_eq!(find_program("tool", dir.path()), None);
    }
}
