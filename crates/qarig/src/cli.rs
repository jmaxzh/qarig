//! The command line (architecture §12, `docs/api.md` §8).

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use qarig_protocol::api::{ReviewEvidence, StepKindList};
use qarig_protocol::domain::{CheckSpec, CheckStatus, Effort, JobState, Platform};
use qarig_protocol::ids::{
    AgentName, AttemptNo, CheckId, ClientRequestId, JobId, Label, NodeName, RepoName, ResourceName,
    TaskId,
};
use serde::de::DeserializeOwned;

/// How long `qarig wait` waits by default.
pub const DEFAULT_WAIT_TIMEOUT: &str = "4h";

const AFTER_HELP: &str = "\
Exit codes: 0 success; 1 internal or unknown error; 2 invalid request or payload too large; \
3 not found or unknown agent; 4 conflict; 5 unsatisfiable requirements; 6 job limit; \
7 unauthorized, forbidden or dispatch inside a job; 8 hub unavailable or unreachable; \
9 `wait` timed out with jobs still pending.";

/// One binary for a fleet of coding agents: the hub and its built-in node (`up`), the
/// CLI and the MCP server (`mcp`).
#[derive(Debug, Parser)]
#[command(name = "qarig", version, about, after_help = AFTER_HELP)]
pub struct Cli {
    /// Print the result as JSON (the API's types) on stdout, and failures as the API's
    /// error JSON on stderr.
    #[arg(long, global = true)]
    pub json: bool,

    /// The command.
    #[command(subcommand)]
    pub command: Command,
}

/// The commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the hub and the built-in local node in the foreground (Ctrl+C or Ctrl+Break
    /// stops them).
    Up(UpArgs),
    /// Stop the hub that `up --install` runs in the background and start it no longer at
    /// login. Its data stays.
    Down(UninstallArgs),
    /// Node commands.
    Node {
        /// The node command.
        #[command(subcommand)]
        command: NodeCommand,
    },
    /// Dispatch a named agent.
    Dispatch(Box<DispatchArgs>),
    /// Run a command on a machine, without an agent, and print what it printed. No shell reads
    /// it unless `--shell` is given. Ends with the command's exit code.
    Run(Box<RunCommandArgs>),
    /// Wait for jobs to finish.
    Wait(WaitArgs),
    /// Stop a job: interrupt the agent and end its process tree.
    Stop(StopArgs),
    /// Cancel a queued job.
    Cancel(StopArgs),
    /// Show jobs, one job, agents or nodes.
    Status(StatusArgs),
    /// Show a job's steps.
    Logs(LogsArgs),
    /// Show what a job, or every job of a task, found out check by check.
    Report(ReportArgs),
    /// Say what you found out about a check of a command, or change the result an agent reported,
    /// which stays recorded.
    Review(ReviewArgs),
    /// Let others use the screen or the phone that `run --hold` keeps, and close what was left open for
    /// it, before its time is up.
    Release(ReleaseArgs),
    /// Answer the question a job's agent asked.
    Answer(AnswerArgs),
    /// Tell a running job's agent something.
    Message(MessageArgs),
    /// Write what a job changed in the code you sent along (`--local`) into your checkout: every file or,
    /// when you changed one of them meanwhile, none. A copy of your files is kept first.
    Apply(ApplyArgs),
    /// Show what a job changed in the code it worked on, and fetch it, also when its directory was removed.
    Changes(ChangesArgs),
    /// Go on where an ended job stopped: a new job on its machine, in its directory, whose
    /// agent remembers it.
    Continue(Box<ContinueArgs>),
    /// Record a human evaluation of a job (not available yet).
    Label(LaterArgs),
    /// Experiments (not available yet).
    Exp(LaterArgs),
    /// Rebuild derived tables from the raw archive (not available yet).
    Reprocess(LaterArgs),
    /// Delete old data (not available yet).
    Purge(LaterArgs),
    /// Print a new one-time login link for the board (valid for 10 minutes).
    Board,
    /// Check the data directory, the session, Codex, the ports and the API.
    Doctor,
    /// Write commented starting files `qarig.toml` and `node/node.toml`.
    Init(InitArgs),
    /// Serve the MCP tools over stdio.
    Mcp,
    /// Print what an agent has to know to use this command line, or install it as a skill.
    Skill(SkillArgs),
    /// Update qarig in place (not available yet).
    SelfUpdate(LaterArgs),
}

/// `skill`.
#[derive(Debug, Args)]
pub struct SkillArgs {
    /// Write it where this client looks for your own skills (repeatable). `qarig up --install`
    /// then keeps it up to date, until you delete the line in it that says so.
    #[arg(long, value_name = "CLIENT")]
    pub install: Vec<SkillClient>,
    /// Write it into this directory of skills. Run it again after an upgrade.
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    /// Overwrite a file without that line, one of your own.
    #[arg(long)]
    pub force: bool,
}

/// A program that reads skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum SkillClient {
    /// Claude Code: `~/.claude/skills`.
    Claude,
    /// Codex: `~/.agents/skills`.
    Codex,
}

/// `node` subcommands.
#[derive(Debug, Subcommand)]
pub enum NodeCommand {
    /// Run this machine's node program in the foreground, connecting to `[node] hub_url`.
    Run(RunArgs),
    /// Run this machine's node program in the background and start it at login (Windows,
    /// macOS). Copies this qarig into the data directory; run again with another version,
    /// it upgrades the node, and puts the old version back if the new one does not start.
    Install(InstallArgs),
    /// Stop the installed node program and start it no longer at login. Its data stays.
    Uninstall(UninstallArgs),
    /// Register a node on this hub and write its token to a file for that machine.
    Add(AddNodeArgs),
    /// Give a node no new jobs until `node resume`; its running jobs go on.
    Drain(DrainArgs),
    /// Let a draining node take new jobs again.
    Resume(NodeNameArgs),
    /// Remove a directory jobs left on a node that stays there after its time, as `status --nodes`
    /// lists it: also when the hub does not know its jobs or never got their files. One with changes
    /// or a repository that could be lost stays, and so does one a job uses or waits for.
    RemoveDir(RemoveDirArgs),
    /// Revoke a node's token and stop using it. Jobs still running on it end as `lost`
    /// (`node drain --wait` first lets them finish); its history stays, and the name can be
    /// added again.
    Forget(NodeNameArgs),
}

impl Cli {
    /// Whether JSON output was asked for, also when `--json` was given after the
    /// arguments of a command that a later milestone adds (they take any arguments).
    pub fn wants_json(&self) -> bool {
        let later = match &self.command {
            Command::Label(args)
            | Command::Exp(args)
            | Command::Reprocess(args)
            | Command::Purge(args)
            | Command::SelfUpdate(args) => Some(args),
            _ => None,
        };
        self.json || later.is_some_and(|args| args.args.iter().any(|a| a == "--json"))
    }
}

/// Arguments of commands that later milestones add; accepted so they can say so.
#[derive(Debug, Args)]
pub struct LaterArgs {
    #[arg(
        hide = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        num_args = 0..
    )]
    args: Vec<String>,
}

/// `node add`.
#[derive(Debug, Args)]
pub struct AddNodeArgs {
    /// The new node's name: 1-64 letters, digits, `.`, `_` or `-`.
    #[arg(value_name = "NAME")]
    pub name: NodeName,
    /// Where to write the node's token. The file must not exist; only you can read it. The
    /// token is not printed, and the hub cannot show it again.
    #[arg(long, value_name = "FILE")]
    pub token_file: PathBuf,
}

/// `node drain`.
#[derive(Debug, Args)]
pub struct DrainArgs {
    /// The node.
    #[arg(value_name = "NAME")]
    pub name: NodeName,
    /// Wait until no job runs on the node, however long that takes.
    #[arg(long)]
    pub wait: bool,
}

/// `node resume` and `node forget`.
#[derive(Debug, Args)]
pub struct NodeNameArgs {
    /// The node.
    #[arg(value_name = "NAME")]
    pub name: NodeName,
}

/// `node remove-dir`.
#[derive(Debug, Args)]
pub struct RemoveDirArgs {
    /// The node.
    #[arg(value_name = "NAME")]
    pub name: NodeName,
    /// The directory, as `status --nodes` shows it.
    #[arg(value_name = "PATH")]
    pub path: String,
}

/// `node run`.
#[derive(Debug, Args)]
pub struct RunArgs {
    /// Set by what `node install` registers: log to files, and stop when a file asks for it.
    #[arg(long, hide = true)]
    pub background: bool,
}

/// `node install`, and what `up --install` passes on.
#[derive(Debug, Default, Args)]
pub struct InstallArgs {
    /// The file with the token `qarig node add` wrote on the hub (`-`: read it from
    /// stdin). Needed the first time only.
    #[arg(long, value_name = "FILE")]
    pub token_file: Option<PathBuf>,
    /// Go on although jobs run on this machine; they end as `lost`.
    #[arg(long)]
    pub force: bool,
}

/// `node uninstall` and `down`.
#[derive(Debug, Args)]
pub struct UninstallArgs {
    /// Go on although jobs run on this machine; they end as `lost`.
    #[arg(long)]
    pub force: bool,
}

/// `up`.
#[derive(Debug, Args)]
pub struct UpArgs {
    /// Run the hub and its local node in the background and start them at login (Windows,
    /// macOS). Copies this qarig into the data directory; run again with another version,
    /// it upgrades them. `qarig down` undoes it.
    #[arg(long)]
    pub install: bool,
    /// With `--install`: go on although jobs run on this machine; they end as `lost`.
    #[arg(long, requires = "install")]
    pub force: bool,
    /// Set by what `--install` registers: log to files, and stop when a file asks for it.
    #[arg(long, hide = true, conflicts_with_all = ["install", "after_restore"])]
    pub background: bool,
    /// Start once like this after restoring the data directory from a backup. Jobs from
    /// before the backup that may have run since are not run again: new work waits until
    /// every node reported what it runs, then the jobs that are still queued from before end
    /// as `lost`.
    #[arg(long, conflicts_with = "install")]
    pub after_restore: bool,
}

/// `dispatch`.
#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("input").required(true).args(["prompt", "prompt_file"]))]
pub struct DispatchArgs {
    /// The agent definition (`[agents.<name>]`; see `status --agents`).
    #[arg(long, short)]
    pub agent: AgentName,
    /// The prompt.
    #[arg(long, short)]
    pub prompt: Option<String>,
    /// Read the prompt from this file (`-` for stdin).
    #[arg(long, value_name = "FILE")]
    pub prompt_file: Option<PathBuf>,
    /// A short title for the board (default: the prompt's first line).
    #[arg(long)]
    pub title: Option<String>,
    /// The task to join (default: the dispatching Claude Code session, or a new task).
    #[arg(long)]
    pub task: Option<TaskId>,
    /// A title for the task if this dispatch creates it.
    #[arg(long)]
    pub task_title: Option<String>,
    /// An idempotency key, best a UUID.
    #[arg(long)]
    pub client_request_id: Option<ClientRequestId>,
    /// The working directory on the node (default: the current directory). It must lie
    /// under one of the node's `workspace_roots`.
    #[arg(long, short)]
    pub workspace: Option<PathBuf>,
    /// Run in this git repository, by the name the nodes register it under (`[repos.<name>]`
    /// in node.toml), in a new worktree of the job's own.
    #[arg(long, value_name = "NAME", conflicts_with = "workspace", value_parser = parse_checked::<RepoName>)]
    pub repo: Option<RepoName>,
    /// The branch of the remote, tag or commit to check out (default: the remote's default
    /// branch).
    #[arg(long = "ref", value_name = "REF", requires = "repo")]
    pub git_ref: Option<String>,
    /// Run in the node's checkout of the repository itself, as it is, without a worktree; for
    /// jobs that change no code.
    #[arg(long, requires = "repo", conflicts_with = "git_ref")]
    pub no_worktree: bool,
    /// Run the job on this node only (see `status --nodes`), and wait while it is offline,
    /// busy, draining or out of quota. Default: the hub chooses.
    #[arg(long, value_name = "NAME")]
    pub node: Option<NodeName>,
    /// An extra exclusive resource, for example `phone` (repeatable).
    #[arg(long = "resource", value_name = "NAME", value_parser = parse_checked::<ResourceName>)]
    pub resources: Vec<ResourceName>,
    /// Run nothing else of qarig on the machine while the agent runs, for example for a measurement
    /// of time or memory: it waits until what runs there has ended, and other jobs wait for it.
    #[arg(long)]
    pub alone: bool,
    /// How much room its new directory needs, with all that gets installed and built. Default: what directories with the
    /// repository took on the machine before, and a fifth more.
    #[arg(long = "room", value_name = "GIB")]
    pub room_gib: Option<u32>,
    /// An extra node label (repeatable).
    #[arg(long = "label", value_name = "LABEL", value_parser = parse_checked::<Label>)]
    pub labels: Vec<Label>,
    /// The platform the node must run: windows, macos or linux.
    #[arg(long, value_parser = parse_enum::<Platform>)]
    pub platform: Option<Platform>,
    /// Timeout in seconds (default: `[hub] default_timeout_s`).
    #[arg(long, value_name = "SECONDS")]
    pub timeout_s: Option<u64>,
    /// Something to find out, as `ID=TITLE`, for example `A1=Close the tab and open it again:
    /// still signed in` (repeatable). The agent reports each result with its evidence; see
    /// `report`.
    #[arg(long = "check", value_name = "ID=TITLE", value_parser = parse_check)]
    pub checks: Vec<CheckSpec>,
    /// The model for this job (default: the definition's, or else the newest suitable one; see
    /// `status --nodes`).
    #[arg(long, value_name = "NAME")]
    pub model: Option<String>,
    /// How hard the agent thinks, for example low, medium or high (default: the definition's,
    /// or else the model's own).
    #[arg(long, value_name = "LEVEL")]
    pub effort: Option<Effort>,
    /// Test the code of the current directory (or `--local=DIR`) as it is now, with commits
    /// that are not pushed and changes that are not committed, instead of a `--ref`. Ignored
    /// files stay out. Nothing in the directory changes.
    #[arg(long, value_name = "DIR", num_args = 0..=1, require_equals = true, default_missing_value = ".",
          requires = "repo", conflicts_with_all = ["git_ref", "no_worktree"])]
    pub local: Option<PathBuf>,
    /// A file or directory of this machine the agent gets, for example an installer or test
    /// scripts (repeatable).
    #[arg(
        long = "file",
        value_name = "PATH",
        requires = "repo",
        conflicts_with = "no_worktree"
    )]
    pub files: Vec<PathBuf>,
    #[command(flatten)]
    pub setup: SetupArgs,
}

/// Steps that run before the agent starts, for `dispatch` and `continue`.
#[derive(Debug, Default, Args)]
pub struct SetupArgs {
    /// Steps to run in the job's directory before the agent starts: a JSON file with a list like
    /// `[{"name": "install", "command": ["pnpm", "install"], "dir": "web"}]` (`dir` can be left
    /// out; `-`: stdin). The agent starts when all have passed.
    #[arg(long, value_name = "FILE", conflicts_with = "setup_of")]
    pub setup: Option<PathBuf>,
    /// The same steps as those of an earlier job.
    #[arg(long, value_name = "JOB")]
    pub setup_of: Option<JobId>,
    /// How long the steps may take together, in seconds (default: two hours).
    #[arg(long, value_name = "SECONDS")]
    pub setup_timeout_s: Option<u64>,
    /// End the job at once when a step fails. By default an agent with full access is started to
    /// repair what kept the step from passing, and the steps go on.
    #[arg(long)]
    pub no_setup_repair: bool,
}

/// `changes`.
#[derive(Debug, Args)]
pub struct ChangesArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// Write them into this directory, as a git bundle.
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
}

/// `apply`.
#[derive(Debug, Args)]
pub struct ApplyArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// A directory in the checkout to write to (default: the current directory).
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
}

/// `run`.
#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("place").required(true).multiple(true).args(["workspace", "repo", "in_job", "local"]))]
pub struct RunCommandArgs {
    /// The machine (see `status --nodes`). Default: one that has the repository and room on its disk.
    #[arg(long, value_name = "NAME", conflicts_with = "in_job")]
    pub node: Option<NodeName>,
    /// Go on from this ended job: on its machine, in its directory as it is, with the files it got.
    /// With `--local`, your code as it is now replaces the code there; what git ignores stays, such as
    /// installed dependencies.
    #[arg(long = "in", value_name = "JOB", conflicts_with_all = ["git_ref", "repo", "workspace"])]
    pub in_job: Option<JobId>,
    /// Run it on the code of the current directory (or `--local=DIR`) as it is now, also what is not
    /// pushed or not committed, in the same directory there. Ignored files stay out. Nothing can be
    /// pushed from there.
    #[arg(long, value_name = "DIR", num_args = 0..=1, require_equals = true, default_missing_value = ".",
          conflicts_with_all = ["git_ref", "workspace"])]
    pub local: Option<PathBuf>,
    /// Write what the command changed in the code into your checkout when it has ended by itself, as
    /// `qarig apply` does.
    #[arg(long, requires = "local", conflicts_with = "detach")]
    pub apply: bool,
    /// It installs something on the machine, such as a missing tool: one such command runs at a time there,
    /// and `status --nodes` lists it.
    #[arg(long)]
    pub installs: bool,
    /// Run nothing else of qarig on the machine meanwhile, for example for a measurement of time or
    /// memory: it waits until what runs there has ended, and other jobs wait for it. What needs the
    /// screen as well still names it.
    #[arg(long)]
    pub alone: bool,
    /// How much room its new directory needs, with all that gets installed and built. Default: what directories with the
    /// repository took on the machine before, and a fifth more.
    #[arg(long = "room", value_name = "GIB")]
    pub room_gib: Option<u32>,
    /// A file or directory of this machine to send along (repeatable). The command finds it in
    /// `{files}`, also `QARIG_FILES`.
    #[arg(long = "file", value_name = "PATH")]
    pub files: Vec<PathBuf>,
    /// A file or directory to send back when the command has ended, also when it failed
    /// (repeatable), for example '{out}/result.json' (quoted for PowerShell): `{out}`, also `QARIG_OUT`, is a directory for
    /// what it makes. `{out:12}` is that of job 12, which this one goes on from.
    #[arg(long, value_name = "PATH")]
    pub save: Vec<String>,
    /// Write the files sent back into this directory, over files of the same names. Without it, fetch them later with
    /// `qarig report JOB --out DIR`.
    #[arg(long, value_name = "DIR", requires = "save", conflicts_with = "detach")]
    pub out: Option<PathBuf>,
    /// The directory on that machine it runs in, under one of its `workspace_roots`.
    #[arg(long, short, value_name = "DIR")]
    pub workspace: Option<String>,
    /// Run it in the machine's checkout of this repository, as it is, or with `--ref` or `--local` in a
    /// directory of its own. With `--local` the default is the name of the remote's repository.
    #[arg(long, value_name = "NAME", conflicts_with = "workspace", value_parser = parse_checked::<RepoName>)]
    pub repo: Option<RepoName>,
    /// The branch, tag or commit to check out in a new worktree.
    #[arg(long = "ref", value_name = "REF", requires = "repo")]
    pub git_ref: Option<String>,
    /// An exclusive resource it needs, for example `screen` (repeatable).
    #[arg(long = "resource", value_name = "NAME", value_parser = parse_checked::<ResourceName>)]
    pub resources: Vec<ResourceName>,
    /// Keep what `--resource` names, and open what the command leaves running, for the commands that
    /// go on from it (`--in`): the window is still there and nobody else takes the screen while you
    /// look at the result. Without it everything a command started ends with it. It is over 15
    /// minutes after the last of them ended, or with `qarig release`.
    #[arg(long)]
    pub hold: bool,
    /// Something to find out with it, as `ID=TITLE` (repeatable). The exit code decides nothing: look at
    /// the result, then say for each what you found with `qarig review`.
    #[arg(long = "check", value_name = "ID=TITLE", value_parser = parse_check)]
    pub checks: Vec<CheckSpec>,
    /// When to end it, in seconds (default: `[hub] default_timeout_s`).
    #[arg(long, value_name = "SECONDS")]
    pub timeout_s: Option<u64>,
    /// A short title for the board (default: the command).
    #[arg(long)]
    pub title: Option<String>,
    /// The task to join.
    #[arg(long)]
    pub task: Option<TaskId>,
    /// Print the job and do not wait for its end.
    #[arg(long)]
    pub detach: bool,
    /// Let the machine's own shell read COMMAND, which is then one quoted string: Windows PowerShell
    /// 5.1 on Windows (no `&&`), `sh` elsewhere. For pipes, variables or several commands. The exit
    /// code is that of the last one; in Windows PowerShell a program inside `( )`, `& { }` or a
    /// function only counts with `exit $LASTEXITCODE` after it.
    #[arg(long)]
    pub shell: bool,
    /// The program and its arguments, after `--`.
    #[arg(value_name = "COMMAND", required = true, trailing_var_arg = true)]
    pub command: Vec<String>,
}

/// `report`.
#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("of").required(true).args(["job", "task"]))]
pub struct ReportArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: Option<JobId>,
    /// Every job of this task that has checks.
    #[arg(long)]
    pub task: Option<TaskId>,
    /// Write `report.md` and the evidence into this directory; of a command, the files it sent
    /// back.
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
}

/// `review`.
#[derive(Debug, Args)]
pub struct ReviewArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// The check's id.
    #[arg(value_name = "CHECK", value_parser = parse_checked::<CheckId>)]
    pub check: CheckId,
    /// The result it should have: passed, failed, blocked or not_tested.
    #[arg(value_name = "RESULT", value_parser = parse_enum::<CheckStatus>)]
    pub status: CheckStatus,
    /// Why; for a check of a command, what you saw.
    #[arg(long)]
    pub reason: String,
    /// For a check of a command: what it asks for and you did not try. Needed for `passed`; '' when
    /// you tried all of it.
    #[arg(long, value_name = "TEXT")]
    pub untested: Option<String>,
    /// For a check of a command: a file it sent back (`--save`) that shows it, by its name in `qarig
    /// status JOB` (repeatable). `12:shot.png` is one of job 12 in the same directory.
    #[arg(long, value_name = "FILE", value_parser = parse_evidence)]
    pub evidence: Vec<ReviewEvidence>,
}

/// `release`.
#[derive(Debug, Args)]
pub struct ReleaseArgs {
    /// One of the commands that go on from each other (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
}

/// `answer`.
#[derive(Debug, Args)]
pub struct AnswerArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// The answer (`-` reads it from stdin).
    #[arg(value_name = "TEXT")]
    pub text: String,
    /// Which question it answers (default: the one the agent waits with now).
    #[arg(long, value_name = "NUMBER")]
    pub question: Option<u32>,
}

/// `message`.
#[derive(Debug, Args)]
pub struct MessageArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// What to tell the agent (`-` reads it from stdin).
    #[arg(value_name = "TEXT")]
    pub text: String,
}

/// `continue`.
#[derive(Debug, Args)]
pub struct ContinueArgs {
    /// The ended job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// What to do now.
    #[arg(long, short)]
    pub prompt: Option<String>,
    /// Read the prompt from this file (`-` for stdin).
    #[arg(long, value_name = "FILE")]
    pub prompt_file: Option<PathBuf>,
    /// Check out this branch, tag or commit first (only a job with a worktree of its own).
    #[arg(long = "ref", value_name = "REF")]
    pub git_ref: Option<String>,
    /// Check out the code of the current directory (or `--local=DIR`) as it is now, with
    /// commits that are not pushed and changes that are not committed, instead of a `--ref`.
    #[arg(long, value_name = "DIR", num_args = 0..=1, require_equals = true, default_missing_value = ".",
          conflicts_with = "git_ref")]
    pub local: Option<PathBuf>,
    /// A file or directory of this machine the agent gets (repeatable). One with the name of
    /// an earlier one replaces it.
    #[arg(long = "file", value_name = "PATH")]
    pub files: Vec<PathBuf>,
    #[command(flatten)]
    pub setup: SetupArgs,
    /// `unfinished`: take over only the checks that have not passed.
    #[arg(long, value_name = "WHICH", value_parser = ["unfinished"])]
    pub only: Option<String>,
    /// Start a new agent session in the same directory; it is told how the earlier job ended.
    #[arg(long)]
    pub fresh: bool,
    /// Another agent definition (needs `--fresh`).
    #[arg(long, short, requires = "fresh")]
    pub agent: Option<AgentName>,
    /// Another model (needs `--fresh`).
    #[arg(long, value_name = "NAME", requires = "fresh")]
    pub model: Option<String>,
    /// How hard the agent thinks (default: as the earlier job's).
    #[arg(long, value_name = "LEVEL")]
    pub effort: Option<Effort>,
    /// A short title for the board (default: the earlier job's).
    #[arg(long)]
    pub title: Option<String>,
    /// Timeout in seconds (default: the earlier job's).
    #[arg(long, value_name = "SECONDS")]
    pub timeout_s: Option<u64>,
    /// An idempotency key, best a UUID.
    #[arg(long)]
    pub client_request_id: Option<ClientRequestId>,
}

/// `wait`.
#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("target").required(true).args(["jobs", "task"]))]
pub struct WaitArgs {
    /// The jobs (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub jobs: Vec<JobId>,
    /// Wait for the task's jobs that are unfinished now.
    #[arg(long)]
    pub task: Option<TaskId>,
    /// Return when any of the jobs has finished (the default).
    #[arg(long, conflicts_with = "all")]
    pub any: bool,
    /// Return when all of the jobs have finished.
    #[arg(long)]
    pub all: bool,
    /// Return as well when a job needs you: its agent asks something, it has been quiet for long,
    /// or its machine went away. To go on waiting, pass the `attentionCursor` of the result
    /// (`--attention=5`), so that the same thing does not wake you again.
    #[arg(long, value_name = "CURSOR", num_args = 0..=1, require_equals = true, default_missing_value = "0")]
    pub attention: Option<u64>,
    /// How long to wait at most, for example `90s`, `30m`, `4h` or seconds.
    #[arg(long, default_value = DEFAULT_WAIT_TIMEOUT, value_parser = parse_duration)]
    pub timeout: Duration,
}

/// `stop` and `cancel`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// Why, for the record.
    #[arg(long)]
    pub reason: Option<String>,
    /// End it although another session dispatched it, whose result somebody waits for. `qarig status`
    /// marks the jobs of this session with `(yours)`.
    #[arg(long)]
    pub other_session: bool,
}

/// `status`.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// One job (`12` or `#12`).
    #[arg(value_name = "JOB", conflicts_with_all = ["agents", "nodes", "task", "state", "limit", "before"])]
    pub job: Option<JobId>,
    /// List the agent definitions.
    #[arg(long, conflicts_with_all = ["nodes", "task", "state", "limit", "before"])]
    pub agents: bool,
    /// List the nodes.
    #[arg(long, conflicts_with_all = ["task", "state", "limit", "before"])]
    pub nodes: bool,
    /// Only jobs of this task.
    #[arg(long)]
    pub task: Option<TaskId>,
    /// Only jobs in this state: queued, assigned, running, stopping or finished.
    #[arg(long, value_parser = parse_enum::<JobState>)]
    pub state: Option<JobState>,
    /// At most this many jobs (default 50).
    #[arg(long)]
    pub limit: Option<u32>,
    /// Only jobs with a smaller id (paging).
    #[arg(long, value_name = "JOB")]
    pub before: Option<JobId>,
}

/// `logs`.
#[derive(Debug, Args)]
pub struct LogsArgs {
    /// The job (`12` or `#12`).
    #[arg(value_name = "JOB")]
    pub job: JobId,
    /// The attempt (default: the latest).
    #[arg(long, value_parser = parse_attempt)]
    pub attempt: Option<AttemptNo>,
    /// Only the last N steps.
    #[arg(long, value_name = "N")]
    pub tail: Option<u32>,
    /// Only steps of these kinds, comma-separated (for example `message,error`).
    #[arg(long)]
    pub kinds: Option<StepKindList>,
    /// Only steps after this sequence number.
    #[arg(long, value_name = "SEQ")]
    pub after_seq: Option<u64>,
    /// At most this many steps (default 200).
    #[arg(long)]
    pub limit: Option<u32>,
}

/// `init`.
#[derive(Debug, Args)]
pub struct InitArgs {
    /// A directory jobs may run in, written to `[policy] workspace_roots` (repeatable).
    #[arg(long = "workspace-root", value_name = "DIR")]
    pub workspace_roots: Vec<PathBuf>,
    /// Overwrite existing files.
    #[arg(long)]
    pub force: bool,
}

/// Parses a value of a `snake_case` (or `lowercase`) serde enum, for example a job state.
pub fn parse_enum<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .map_err(|_| format!("unknown value `{text}`"))
}

fn parse_checked<T: std::str::FromStr>(text: &str) -> Result<T, String>
where
    T::Err: std::fmt::Display,
{
    text.parse().map_err(|e: T::Err| e.to_string())
}

/// Parses `ID=TITLE`.
fn parse_check(text: &str) -> Result<CheckSpec, String> {
    let (id, title) = text
        .split_once('=')
        .ok_or("expected ID=TITLE, for example `A1=The page opens`")?;
    Ok(CheckSpec {
        id: id.trim().parse().map_err(|e| format!("{e}"))?,
        title: title.trim().to_owned(),
    })
}

/// Parses `FILE` or `JOB:FILE`.
fn parse_evidence(text: &str) -> Result<ReviewEvidence, String> {
    let (job, path) = match text.split_once(':') {
        Some((job, path)) if job.parse::<JobId>().is_ok() => (job.parse().ok(), path),
        _ => (None, text),
    };
    if path.trim().is_empty() {
        return Err("expected the name of a file, for example `shot.png`".to_owned());
    }
    Ok(ReviewEvidence {
        path: path.to_owned(),
        job,
        description: None,
    })
}

fn parse_attempt(text: &str) -> Result<AttemptNo, String> {
    match text.parse::<u32>() {
        Ok(0) | Err(_) => Err(format!("`{text}` is not an attempt number (1, 2, ...)")),
        Ok(n) => Ok(AttemptNo::new(n)),
    }
}

/// Parses `90s`, `30m`, `4h`, `1d` or a number of seconds.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let (number, unit) = match text.find(|c: char| !c.is_ascii_digit()) {
        Some(at) => text.split_at(at),
        None => (text, "s"),
    };
    let value: u64 = number
        .parse()
        .map_err(|_| format!("`{text}` is not a duration such as 90s, 30m or 4h"))?;
    let factor = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return Err(format!("`{text}` is not a duration such as 90s, 30m or 4h")),
    };
    value
        .checked_mul(factor)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("`{text}` is too long"))
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use qarig_protocol::steps::StepKind;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("qarig").chain(args.iter().copied()))
    }

    fn ok(args: &[&str]) -> Cli {
        parse(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn an_unknown_option_of_run_is_no_program() {
        // It would be sent to the machine, which looks for a program of that name.
        let wrong = [
            "run",
            "--local",
            "--timeout",
            "40m",
            "--",
            "git",
            "--version",
        ];
        let error = parse(&wrong).err().map(|e| e.to_string());
        assert!(error.is_some_and(|e| e.contains("--timeout-s")));
        for args in [
            &["run", "--repo", "app", "--", "git", "--timeout", "-x"][..],
            &["run", "--repo", "app", "git", "--timeout", "-x"],
        ] {
            let Command::Run(run) = ok(args).command else {
                panic!("not run");
            };
            assert_eq!(run.command, ["git", "--timeout", "-x"]);
        }
    }

    #[test]
    fn dispatch() {
        let cli = ok(&[
            "dispatch",
            "--agent",
            "tester",
            "-p",
            "run the tests",
            "--task",
            "t1",
            "--resource",
            "phone",
            "--label",
            "android",
            "--platform",
            "windows",
            "--node",
            "win-laptop",
            "--timeout-s",
            "600",
            "--json",
        ]);
        assert!(cli.json);
        let Command::Dispatch(args) = cli.command else {
            panic!("not dispatch");
        };
        assert_eq!(args.agent.as_str(), "tester");
        assert_eq!(args.prompt.as_deref(), Some("run the tests"));
        assert_eq!(args.task, Some(TaskId::new("t1")));
        assert_eq!(args.resources, vec![ResourceName::new("phone")]);
        assert_eq!(args.platform, Some(Platform::Windows));
        assert_eq!(args.node, Some(NodeName::new("win-laptop")));
        assert_eq!(args.timeout_s, Some(600));
        // A prompt is required, from the command line or a file, not both.
        assert!(parse(&["dispatch", "--agent", "a"]).is_err());
        assert!(parse(&["dispatch", "--agent", "a", "-p", "x", "--prompt-file", "f"]).is_err());
        assert!(
            parse(&[
                "dispatch",
                "--agent",
                "a",
                "-p",
                "x",
                "--resource",
                "Phone!"
            ])
            .is_err()
        );
        assert!(parse(&["dispatch", "--agent", "a", "-p", "x", "--platform", "beos"]).is_err());
    }

    #[test]
    fn dispatch_in_a_repository() {
        let args = |extra: &[&str]| {
            let mut all = vec!["dispatch", "--agent", "a", "-p", "x"];
            all.extend(extra);
            parse(&all).map(|cli| match cli.command {
                Command::Dispatch(args) => args,
                _ => panic!("not dispatch"),
            })
        };
        let given =
            args(&["--repo", "app", "--ref", "feature/x"]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(given.repo, Some(RepoName::new("app")));
        assert_eq!(given.git_ref.as_deref(), Some("feature/x"));
        assert!(args(&["--repo", "app", "--no-worktree"]).is_ok_and(|a| a.no_worktree));
        for bad in [
            &["--repo", "app", "--workspace", "/w"][..],
            &["--ref", "main"],
            &["--no-worktree"],
            &["--repo", "app", "--ref", "main", "--no-worktree"],
            &["--repo", "../app"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn wait() {
        let Command::Wait(args) = ok(&["wait", "#3", "4", "--all"]).command else {
            panic!("not wait");
        };
        assert_eq!(args.jobs, vec![JobId::new(3), JobId::new(4)]);
        assert!(args.all);
        assert_eq!(args.timeout, Duration::from_secs(4 * 3600));
        let Command::Wait(args) = ok(&["wait", "--task", "t", "--timeout", "90s"]).command else {
            panic!("not wait");
        };
        assert_eq!(args.task, Some(TaskId::new("t")));
        assert_eq!(args.timeout, Duration::from_secs(90));
        assert!(parse(&["wait"]).is_err());
        assert!(parse(&["wait", "1", "--task", "t"]).is_err());
        assert!(parse(&["wait", "1", "--any", "--all"]).is_err());
        assert!(parse(&["wait", "x"]).is_err());
    }

    #[test]
    fn status_and_logs() {
        let Command::Status(args) = ok(&["status", "12"]).command else {
            panic!("not status");
        };
        assert_eq!(args.job, Some(JobId::new(12)));
        let Command::Status(args) = ok(&["status", "--state", "running", "--task", "t"]).command
        else {
            panic!("not status");
        };
        assert_eq!(args.state, Some(JobState::Running));
        assert!(parse(&["status", "12", "--agents"]).is_err());
        assert!(parse(&["status", "--agents", "--nodes"]).is_err());
        assert!(parse(&["status", "--state", "done"]).is_err());

        let Command::Logs(args) =
            ok(&["logs", "7", "--tail", "5", "--kinds", "message,error"]).command
        else {
            panic!("not logs");
        };
        assert_eq!(args.tail, Some(5));
        assert_eq!(
            args.kinds,
            Some(StepKindList(vec![StepKind::Message, StepKind::Error]))
        );
        assert!(parse(&["logs", "7", "--kinds", "nonsense"]).is_err());
        assert!(parse(&["logs", "7", "--attempt", "0"]).is_err());
    }

    #[test]
    fn node_commands() {
        let command = |args: &[&str]| match ok(args).command {
            Command::Node { command } => command,
            other => panic!("{other:?}"),
        };
        assert!(matches!(
            command(&["node", "add", "mac-mini", "--token-file", "t"]),
            NodeCommand::Add(args) if args.name.as_str() == "mac-mini"
        ));
        // Where the token goes must be said: it is never printed.
        assert!(parse(&["node", "add", "mac-mini"]).is_err());
        assert!(matches!(
            command(&["node", "drain", "mac-mini", "--wait"]),
            NodeCommand::Drain(DrainArgs { wait: true, .. })
        ));
        assert!(matches!(
            command(&["node", "resume", "mac-mini"]),
            NodeCommand::Resume(_)
        ));
        assert!(parse(&["node", "forget"]).is_err());
        let Command::Up(args) = ok(&["up", "--after-restore"]).command else {
            panic!("not up");
        };
        assert!(args.after_restore);
        assert!(parse(&["up", "--install", "--after-restore"]).is_err());
        assert!(parse(&["up", "--force"]).is_err());
        assert!(matches!(
            command(&["node", "install", "--token-file", "-"]),
            NodeCommand::Install(args) if args.token_file == Some(PathBuf::from("-"))
        ));
        // What the scheduled task and the LaunchAgent start.
        use qarig_platform::service::BackgroundProgram;
        assert!(matches!(
            command(BackgroundProgram::Node.arguments()),
            NodeCommand::Run(RunArgs { background: true })
        ));
        assert!(matches!(
            ok(BackgroundProgram::Hub.arguments()).command,
            Command::Up(UpArgs {
                background: true,
                ..
            })
        ));
    }

    #[test]
    fn later_commands_accept_any_arguments() {
        assert!(matches!(
            ok(&["label", "12", "passed", "--note", "x"]).command,
            Command::Label(_)
        ));
        assert!(matches!(
            ok(&["self-update"]).command,
            Command::SelfUpdate(_)
        ));
        assert!(matches!(
            ok(&["exp", "create", "x"]).command,
            Command::Exp(_)
        ));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("30m"), Ok(Duration::from_secs(1800)));
        assert_eq!(parse_duration("2d"), Ok(Duration::from_secs(172_800)));
        assert!(parse_duration("4 hours").is_err());
        assert!(parse_duration("h").is_err());
    }
}
