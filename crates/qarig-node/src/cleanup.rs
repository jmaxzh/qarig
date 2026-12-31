//! Removing worktrees and job directories that are no longer needed, when the node starts
//! and every hour (ADR 0025). Only directories recorded in `node.db` are ever touched, and
//! launch records are never removed: they are what keeps an attempt from running twice.
//!
//! A worktree an agent used is removed `[node] keep_worktrees_days` after the last job that
//! used it ended, and only when nothing in it would be lost ([`examine`]). Whatever cannot
//! be determined keeps it, and the reason is recorded for `qarig doctor`
//! and the board ([`kept`]). A job directory is removed after `[node] keep_job_dirs_days` once
//! the hub has its files, or after [`KEEP_UNSAVED_DAYS`] without, with a notice on the job; one
//! with evidence or files to send back that the hub never took stays. The directories of a series
//! go `[node] keep_series_days` after its last job ([`series_dirs`]).
//! What attempts that never started left is removed at once.
//!
//! Before anything goes for its age the hub is asked whether a job that has not finished needs it
//! ([`asking`]). Without an answer it stays.
//!
//! Ages are judged with an [`AgeClock`]: something is old when two passes an hour apart both
//! find it old, so a clock that jumps ahead for a moment removes nothing. The first pass after
//! a start therefore removes nothing by age.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use qarig_platform::{AgeClock, paths};
use qarig_protocol::ids::{AttemptNo, JobId, LeaseEpoch};
use qarig_protocol::node::NoticeLevel;
use rusqlite::{OptionalExtension, params};

use crate::code::{self, Given};
use crate::context::Context;
use crate::db::DbError;
use crate::executor::{AttemptIds, Executor};
use crate::readahead::read_ahead;
use crate::repos::{Git, GitCommand, GitError, known_below, local_refs, object_id};
use crate::series;
use crate::store::{NewEvent, epoch_i64, now_ms};
use crate::worktree::{self, State, Worktree, detached, full_form, remove_tree};

pub(crate) mod asking;
pub(crate) mod kept;
mod series_dirs;

pub(crate) use series_dirs::go_on;

use asking::Doubt;

/// How often the node looks for directories to remove.
pub(crate) const INTERVAL: Duration = Duration::from_secs(3600);

/// How long a job directory with files the hub never took is kept at least.
pub(crate) const KEEP_UNSAVED_DAYS: u32 = 14;

const DAY_MS: i64 = 24 * 3600 * 1000;

/// How long one git command may take that looks at a whole worktree.
const EXAMINE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The most output read of a command that lists every file of a worktree; more keeps it.
const LIST_LIMIT: usize = 256 * 1024 * 1024;

/// Why nothing in a worktree root counts as gone.
const ROOT_AWAY: &str =
    "the worktree root or its file `.qarig-worktrees` is missing: its disk may not be mounted";

/// What keeps a directory whose jobs' processes the node could not end.
const MAY_STILL_RUN: &str = "processes of a job in it could not be ended and may still run; it stays until the \
     machine restarts";

/// What the name of a worktree being deleted ends in.
const REMOVED_SUFFIX: &str = ".rm";

/// How many commits are looked up at once (Windows limits a command line to 32,767
/// characters).
const COMMITS_PER_COMMAND: usize = 200;

/// Cleans up now and every `interval` ([`INTERVAL`] outside tests), until it is dropped.
pub(crate) async fn run(ctx: Arc<Context>, executor: Arc<Executor>, interval: Duration) {
    let mut clock = AgeClock::new(interval);
    loop {
        let judged_at = clock.reading(Instant::now(), now_ms());
        pass(&ctx, &executor, judged_at).await;
        executor.put_away_rest(Vec::new()).await;
        kept::measure(&ctx, &executor).await;
        ctx.hub.storage_due.notify_one();
        let next = tokio::time::sleep(interval);
        tokio::pin!(next);
        loop {
            tokio::select! {
                () = &mut next => break,
                // How much a job left is asked for right after it, not in an hour.
                () = ctx.directory_used.notified() => {
                    kept::measure(&ctx, &executor).await;
                    ctx.hub.storage_due.notify_one();
                }
            }
        }
    }
}

/// One pass over everything recorded. Ages are judged as of `now` (milliseconds since the
/// Unix epoch); with `None` nothing is old.
pub(crate) async fn pass(ctx: &Context, executor: &Executor, now: Option<i64>) {
    match worktree::all(&ctx.store) {
        Ok(rows) => {
            for row in rows {
                clean_worktree(ctx, executor, &row, Visit::Hourly(now)).await;
            }
        }
        Err(e) => tracing::error!(error = %e, "cannot read the recorded worktrees"),
    }
    if let Some((now, age)) = now.zip(days(ctx.config.node.keep_code_days))
        && let Err(e) = code::expire(&ctx.store, now.saturating_sub(age))
    {
        tracing::error!(error = %e, "cannot read which copies of changed code are old");
    }
    match job_dirs(ctx) {
        Ok(rows) => {
            for row in rows {
                clean_job_dir(ctx, executor, &row, Visit::Hourly(now)).await;
            }
        }
        Err(e) => tracing::error!(error = %e, "cannot read the recorded job directories"),
    }
    match series::unused(&ctx.store) {
        Ok(epochs) => {
            for epoch in epochs {
                series::discard_unused(ctx, executor, epoch).await;
            }
        }
        Err(e) => tracing::error!(error = %e, "cannot read the recorded directories of jobs"),
    }
    match series::all(&ctx.store) {
        Ok(rows) => {
            for row in rows {
                series_dirs::clean(ctx, executor, &row, Visit::Hourly(now)).await;
            }
        }
        Err(e) => tracing::error!(error = %e, "cannot read the recorded directories of series"),
    }
}

/// Why a directory is looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Visit {
    /// For its age, as of this time; with `None` nothing is old.
    Hourly(Option<i64>),
    /// Because a person named it, one that stayed after its time: also when the hub does not know its jobs
    /// or has not got their files. It may have been used since, so its age counts still.
    Named,
}

impl Visit {
    /// The time to judge by and the age to have, if anything can be removed at all.
    fn judge(self, keep_days: u32) -> Option<(i64, i64)> {
        match self {
            Self::Hourly(now) => now.zip(days(keep_days)),
            Self::Named => Some(now_ms()).zip(days(keep_days)),
        }
    }

    /// Why one that is in use or not old enough stays, for whoever named it.
    fn refusal(self) -> Option<String> {
        (self == Self::Named).then(|| "a job uses it, or did lately".to_owned())
    }
}

/// `days` in milliseconds; `None` for 0, which keeps for good.
pub(crate) fn days(days: u32) -> Option<i64> {
    (days > 0).then(|| i64::from(days) * DAY_MS)
}

// ---- worktrees ----

/// Why a worktree is not removed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stays {
    /// Its time has not come, or a job uses it.
    InTime,
    /// It is old enough, but there is this reason to keep it.
    Because(String),
    /// It does not: it is gone already.
    Gone,
}

fn keep(reason: impl Into<String>) -> Stays {
    Stays::Because(reason.into())
}

/// What cannot be found out keeps a worktree.
fn unchecked(error: impl std::fmt::Display) -> Stays {
    keep(format!("it cannot be checked: {error}"))
}

impl From<DbError> for Stays {
    fn from(error: DbError) -> Self {
        unchecked(error)
    }
}

impl From<GitError> for Stays {
    fn from(error: GitError) -> Self {
        unchecked(error)
    }
}

impl From<io::Error> for Stays {
    fn from(error: io::Error) -> Self {
        unchecked(error)
    }
}

async fn clean_worktree(ctx: &Context, executor: &Executor, listed: &Worktree, visit: Visit) {
    let _using = ctx.worktrees.dirs.lock(&listed.path).await;
    // As it is now that no job can be about to use it.
    let row = match worktree::of_epoch(&ctx.store, listed.epoch) {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(e) => {
            tracing::error!(error = %e, "cannot read a recorded worktree");
            return;
        }
    };
    if row.state == State::Removing {
        let reason = continue_removal(ctx, &row).await;
        note(ctx, &row, reason.as_deref());
        return;
    }
    if !row.used {
        if !executor.is_active(row.epoch) && !worktree::discard_locked(ctx, row.epoch).await {
            note(
                ctx,
                &row,
                Some("no agent ever used it, but it cannot be deleted yet"),
            );
        }
        return;
    }
    // Without a time to judge by, what the pass before found stays noted.
    let Some((now, age)) = visit.judge(ctx.config.node.keep_worktrees_days) else {
        return;
    };
    let examined = match &row.given {
        Some(given) => examine_code(ctx, executor, &row, given, now, age, visit)
            .await
            .map(|()| None),
        None => examine(ctx, executor, &row, now, age, visit)
            .await
            .map(Some),
    };
    let reason = match examined {
        Ok(git_dir) => remove(ctx, &row, git_dir.as_deref()).await,
        Err(Stays::InTime) => visit.refusal(),
        Err(Stays::Because(reason)) => Some(reason),
        Err(Stays::Gone) => {
            // git's own record stays with git, which drops it in time: it may still name
            // commits made there.
            if let Err(e) = worktree::forget(ctx, &row).await {
                tracing::error!(error = %e, "a worktree that is gone is not forgotten yet");
            }
            return;
        }
    };
    note(ctx, &row, reason.as_deref());
}

/// Records why a worktree stays (`None`: its age), for `doctor`.
fn note(ctx: &Context, row: &Worktree, reason: Option<&str>) {
    if let Some(reason) = reason {
        tracing::info!(path = %row.path.display(), reason, "worktree kept");
    }
    let noted = ctx.store.with_conn(|conn| {
        conn.execute(
            "UPDATE worktrees SET checked_at_ms = ?1, kept_reason = ?2 WHERE lease_epoch = ?3",
            params![now_ms(), reason, epoch_i64(row.epoch)],
        )
    });
    if let Err(e) = noted {
        tracing::error!(error = %e, "cannot record why a worktree is kept");
    }
}

/// Decides about a worktree an agent used, with its lock held. It may go only when
///
/// - `age` has passed since the last attempt in it ended, and none is active, being
///   prepared or still has processes there;
/// - the hub knows them all, no job that has not finished goes on from one or names the directory,
///   and what they were to send back has arrived;
/// - it is still the worktree git knows at this place, of the repository registered under the
///   name it was made for, not locked by its owner, with no operation (a rebase, a merge) half
///   done;
/// - it has no submodules, no repository or worktree lies in it, and no other disk is mounted
///   in it;
/// - what only it has was kept, and the hub was told ([`own_work`], [`code::keep_worktree`]).
///
/// Returns its repository's git directory, which removing it needs. The stages run in this
/// order: an agent can rewrite the `.git` file, so no command that reads files, and could run a
/// filter the repository's configuration names, runs before [`check_owner`].
async fn examine(
    ctx: &Context,
    executor: &Executor,
    row: &Worktree,
    now: i64,
    age: i64,
    visit: Visit,
) -> Result<PathBuf, Stays> {
    check_use(ctx, executor, &row.path, now, age)?;
    let uses = asking::uses_of(ctx, &[&row.path], &[])?;
    let doubt = if visit == Visit::Named {
        Doubt::Goes
    } else {
        asking::check_sent_back(ctx, &uses)?;
        Doubt::KeepsIfAsked
    };
    asking::check_hub(ctx, &[&row.path], &uses, age, doubt).await?;
    let place = check_place(&row.path)?;
    let look = Look {
        git: &ctx.worktrees.git,
        path: &row.path,
    };
    let owner = check_owner(ctx, &look, row, &place).await?;
    check_registration(&look, &place, &owner).await?;
    check_files(&look, &place, &owner).await?;
    let own = own_work(ctx, &look, row).await?;
    let kept = match (own, ctx.config.repos.get(&row.repo)) {
        (Some(own), Some(registered)) => Some(
            code::keep_worktree(ctx, &row.place(&registered.path), own)
                .await
                .map_err(|why| keep(format!("what only it has cannot be kept: {why}")))?,
        ),
        _ => None,
    };
    // Checking may have taken minutes.
    if executor.uses(&row.path) {
        return Err(Stays::InTime);
    }
    if kept.is_none() {
        asking::check_hub(ctx, &[&row.path], &uses, age, doubt).await?;
    }
    if let Some((from, changes)) = kept {
        // Whoever looks for them asks the hub, so it has to know the jobs, also when a person named the directory.
        asking::check_hub(ctx, &[&row.path], &uses, age, Doubt::KeepsIfAsked)
            .await
            .map_err(not_found_again)?;
        let told: Vec<AttemptIds> = uses
            .iter()
            .filter(|used| !used.is_foreign())
            .map(|used| AttemptIds {
                job: used.by.job,
                attempt: used.by.attempt,
                epoch: used.by.lease_epoch,
            })
            .collect();
        executor
            .say_kept(&told, &from, &changes)
            .await
            .map_err(keep)?;
    }
    Ok(paths::plain(&owner.common_dir))
}

/// Decides about a directory with a repository of its own ([`code`]), with its lock held. It may go
/// under the same conditions as a worktree as far as its age and the hub are concerned, when no
/// repository or disk lies in it that is not its own, and once everything in it was kept that git
/// does not ignore. Unlike a worktree, one with changes does not stay: they are kept elsewhere.
async fn examine_code(
    ctx: &Context,
    executor: &Executor,
    row: &Worktree,
    given: &Given,
    now: i64,
    age: i64,
    visit: Visit,
) -> Result<(), Stays> {
    check_use(ctx, executor, &row.path, now, age)?;
    let uses = asking::uses_of(ctx, &[&row.path], &[])?;
    let doubt = if visit == Visit::Named {
        Doubt::Goes
    } else {
        asking::check_sent_back(ctx, &uses)?;
        Doubt::KeepsIfAsked
    };
    asking::check_hub(ctx, &[&row.path], &uses, age, doubt).await?;
    let Some(full) = full_form(&row.path)? else {
        return Err(if worktree::root_is_there(&row.path) {
            Stays::Gone
        } else {
            keep(ROOT_AWAY)
        });
    };
    let scanned = full.clone();
    if let Some((what, found)) = detached(move || foreign_place(&scanned, true, device_of)).await? {
        let found = found.strip_prefix(&full).unwrap_or(&found);
        return Err(keep(format!("{what} lies in it: `{}`", found.display())));
    }
    let Some(registered) = ctx.config.repos.get(&row.repo) else {
        return Err(keep(format!(
            "its repository `{}` is not registered any more",
            row.repo
        )));
    };
    let place = row.place(&registered.path);
    let kept = async {
        let changes = code::keep(ctx, &place, given, None).await?;
        code::check_kept(ctx, &place, &changes).await?;
        Ok(changes)
    };
    let changes = kept
        .await
        .map_err(|why: String| keep(format!("what is in it cannot be kept: {why}")))?;
    if executor.uses(&row.path) {
        return Err(Stays::InTime);
    }
    if changes.bundle.is_none() {
        return asking::check_hub(ctx, &[&row.path], &uses, age, doubt).await;
    }
    // Whoever looks for them asks the hub, so it has to know the jobs, also when a person named the directory.
    asking::check_hub(ctx, &[&row.path], &uses, age, Doubt::KeepsIfAsked)
        .await
        .map_err(not_found_again)
}

/// Why changes keep a directory whose jobs the hub does not vouch for.
fn not_found_again(stays: Stays) -> Stays {
    match stays {
        Stays::Because(why) => keep(format!(
            "it has changes, and nobody would find them again: {why}"
        )),
        other => other,
    }
}

/// Whether a worktree is still one of the repository it was made from: git in it reads that
/// repository's configuration and no other.
pub(crate) async fn is_own(ctx: &Context, row: &Worktree) -> bool {
    if row.given.is_some() {
        // Its repository is the job's.
        return false;
    }
    let Ok(place) = check_place(&row.path) else {
        return false;
    };
    let look = Look {
        git: &ctx.worktrees.git,
        path: &row.path,
    };
    check_owner(ctx, &look, row, &place).await.is_ok()
}

/// Whether another version may be checked out in a worktree an agent used, before git reads a
/// file there: it is still the worktree it was made as (an agent can rewrite its `.git` file, and
/// a repository of the agent's could name a filter that would run as the node), nobody holds it,
/// and no file git knows is changed, not even one git was told not to look at. The error says
/// why not. The caller holds its lock.
pub(crate) async fn check_switch(ctx: &Context, row: &Worktree) -> Result<(), String> {
    let checked: Result<(), Stays> = async {
        let look = owned_look(ctx, row).await?;
        let files = look
            .git
            .run(
                look.command(&["ls-files", "-v", "--stage", "-z"])
                    .limit(LIST_LIMIT),
            )
            .await?;
        if let Some(reason) = hidden_file(&files, &row.path) {
            return Err(keep(reason));
        }
        let status = look
            .git
            .output(look.command(&[
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--ignore-submodules=none",
                "--no-renames",
            ]))
            .await?;
        if !status.success || !status.stderr.is_empty() {
            return Err(keep(format!("`git status` says: {}", status.stderr)));
        }
        let changed: Vec<&str> = status.stdout.lines().map(str::trim).collect();
        if !changed.is_empty() {
            let shown = changed[..changed.len().min(MAX_LISTED_CHANGES)].join(", ");
            let more = changed.len().saturating_sub(MAX_LISTED_CHANGES);
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            return Err(keep(format!(
                "it has changes that are not committed: {shown}{more}"
            )));
        }
        Ok(())
    }
    .await;
    said(checked)
}

/// Whether a worktree an agent used is still the one it was made as.
pub(crate) async fn check_own(ctx: &Context, row: &Worktree) -> Result<(), String> {
    said(owned_look(ctx, row).await.map(|_| ()))
}

/// Whether every commit that was checked out in a worktree is also elsewhere, so that git's record
/// of it may go.
pub(crate) async fn check_all_commits(ctx: &Context, row: &Worktree) -> Result<(), String> {
    let checked: Result<(), Stays> = async {
        let look = owned_look(ctx, row).await?;
        let (_, lost) = lost_commits(&look, &local_refs(&row.path, row.epoch)).await?;
        match lost.first() {
            None => Ok(()),
            Some(commit) => Err(keep(format!(
                "commit {} is on no branch, tag or remote",
                commit.get(..12).unwrap_or(commit)
            ))),
        }
    }
    .await;
    said(checked)
}

fn said(checked: Result<(), Stays>) -> Result<(), String> {
    checked.map_err(|stays| match stays {
        Stays::Because(reason) => reason,
        Stays::Gone => "it is gone".to_owned(),
        Stays::InTime => "a job uses it".to_owned(),
    })
}

async fn owned_look<'a>(ctx: &'a Context, row: &'a Worktree) -> Result<Look<'a>, Stays> {
    let place = check_place(&row.path)?;
    let look = Look {
        git: &ctx.worktrees.git,
        path: &row.path,
    };
    let owner = check_owner(ctx, &look, row, &place).await?;
    check_registration(&look, &place, &owner).await?;
    Ok(look)
}

/// How many changed files a refusal names.
const MAX_LISTED_CHANGES: usize = 10;

/// Runs git in a worktree without changing anything there.
struct Look<'a> {
    git: &'a Git,
    path: &'a Path,
}

impl Look<'_> {
    fn command(&self, args: &[&str]) -> GitCommand<'_> {
        let mut command = GitCommand::new(self.path, args)
            .timeout(EXAMINE_TIMEOUT)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        for setting in [
            "core.untrackedCache=false",
            "core.splitIndex=false",
            "core.checkStat=default",
            // Otherwise git skips what lies below long paths, with a warning only.
            "core.longpaths=true",
        ] {
            command = command.setting(setting);
        }
        command
    }

    async fn run(&self, args: &[&str]) -> Result<String, GitError> {
        self.git.run(self.command(args)).await
    }

    /// Whether `git status` shows a change to a tracked file, by the worktree's own index or
    /// by `index`.
    async fn changed(&self, index: Option<&Path>) -> Result<bool, Stays> {
        let mut command = self.command(&[
            "status",
            "--porcelain",
            "--untracked-files=no",
            "--ignore-submodules=none",
            "--no-renames",
        ]);
        if let Some(index) = index {
            command = command.env("GIT_INDEX_FILE", index);
        }
        let status = self.git.output(command).await?;
        if !status.success || !status.stderr.is_empty() {
            return Err(keep(format!("`git status` says: {}", status.stderr)));
        }
        Ok(!status.stdout.is_empty())
    }
}

/// Its age, and who uses it or may still do.
fn check_use(
    ctx: &Context,
    executor: &Executor,
    path: &Path,
    now: i64,
    age: i64,
) -> Result<(), Stays> {
    let last_used = match last_use(ctx, &[path], &[])? {
        LastUse::InUse => return Err(Stays::InTime),
        LastUse::Ended(at) => at,
        LastUse::Unknown => return Err(keep("no job is recorded that used it")),
        LastUse::Uncertain => {
            return Err(keep(MAY_STILL_RUN));
        }
    };
    if now.saturating_sub(last_used) < age || executor.uses(path) {
        return Err(Stays::InTime);
    }
    Ok(())
}

/// Where a worktree is.
struct Place {
    /// The form for file operations below it ([`full_form`]).
    full: PathBuf,
    /// The form for comparisons ([`paths::resolve`]).
    resolved: PathBuf,
}

/// The directory itself: there, not a link, and where it was made.
fn check_place(path: &Path) -> Result<Place, Stays> {
    let Some(full) = full_form(path)? else {
        return Err(if worktree::root_is_there(path) {
            Stays::Gone
        } else {
            keep(ROOT_AWAY)
        });
    };
    let resolved = paths::resolve(path)?;
    if !same_path(&paths::plain(&resolved), path) {
        return Err(keep(format!(
            "its path leads to `{}` now",
            paths::plain(&resolved).display()
        )));
    }
    let dot_git = full.join(".git").symlink_metadata();
    if !dot_git.is_ok_and(|m| m.is_file()) {
        return Err(keep("its `.git` file was replaced or removed"));
    }
    Ok(Place { full, resolved })
}

/// What git has of a worktree, in the owner's repository.
struct Owner {
    /// git's record of the worktree (`<common_dir>/worktrees/<name>`).
    git_dir: PathBuf,
    /// The repository's git directory.
    common_dir: PathBuf,
}

/// Whose worktree it is: still one of the repository registered under the name it was made
/// for. Runs only commands that read no files.
async fn check_owner(
    ctx: &Context,
    look: &Look<'_>,
    row: &Worktree,
    place: &Place,
) -> Result<Owner, Stays> {
    let dirs = look
        .run(&[
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
        ])
        .await?;
    let mut dirs = dirs.lines().map(|line| look.path.join(line));
    let (Some(top), Some(git_dir), Some(common)) = (dirs.next(), dirs.next(), dirs.next()) else {
        return Err(keep("git does not say what it belongs to"));
    };
    let (top, git_dir, common_dir) = (
        paths::resolve(&top)?,
        paths::resolve(&git_dir)?,
        paths::resolve(&common)?,
    );
    if !same_path(&top, &place.resolved)
        || same_path(&git_dir, &common_dir)
        || !paths::is_within(&git_dir, &common_dir)
        || !names_worktree(&git_dir, &place.resolved)
    {
        return Err(keep("it is not a worktree of a repository any more"));
    }
    let Some(registered) = ctx.config.repos.get(&row.repo) else {
        return Err(keep(format!(
            "its repository `{}` is not registered any more",
            row.repo
        )));
    };
    let expected = look
        .git
        .run(
            GitCommand::new(&registered.path, ["rev-parse", "--git-common-dir"])
                .timeout(EXAMINE_TIMEOUT),
        )
        .await?;
    let expected = paths::resolve(&std::fs::canonicalize(
        registered.path.join(expected.trim_end()),
    )?)?;
    if !same_path(&common_dir, &expected) {
        return Err(keep(format!(
            "its `.git` file names another repository than `{}`",
            row.repo
        )));
    }
    Ok(Owner {
        git_dir,
        common_dir,
    })
}

/// What git's record of it holds: no lock, no unfinished operation, no refs of its own.
async fn check_registration(look: &Look<'_>, place: &Place, owner: &Owner) -> Result<(), Stays> {
    if owner.git_dir.join("locked").symlink_metadata().is_ok() {
        return Err(keep("it is locked (`git worktree lock`)"));
    }
    let list = look.run(&["worktree", "list", "--porcelain"]).await?;
    if let Some(reason) = registration_problem(&list, &place.resolved) {
        return Err(keep(reason));
    }
    if let Some(operation) = unfinished_operation(&owner.git_dir) {
        return Err(keep(format!("a git operation is unfinished ({operation})")));
    }
    let own_refs = look
        .run(&[
            "for-each-ref",
            "refs/worktree",
            "refs/bisect",
            "refs/rewritten",
        ])
        .await?;
    if !own_refs.trim().is_empty() {
        return Err(keep("it has refs of its own, which would go with it"));
    }
    Ok(())
}

/// Its files: no submodule, nothing foreign, and none whose changes git does not show.
async fn check_files(look: &Look<'_>, place: &Place, owner: &Owner) -> Result<(), Stays> {
    // Submodules, and files `git status` is told not to look at.
    if place.full.join(".gitmodules").symlink_metadata().is_ok()
        || owner.git_dir.join("modules").exists()
    {
        return Err(keep("it has submodules"));
    }
    let files = look
        .git
        .run(
            look.command(&["ls-files", "-v", "--stage", "-z"])
                .limit(LIST_LIMIT),
        )
        .await?;
    if let Some(reason) = hidden_file(&files, &place.full) {
        return Err(keep(reason));
    }

    let scanned = place.full.clone();
    if let Some((what, found)) = detached(move || foreign_place(&scanned, true, device_of)).await? {
        let found = found.strip_prefix(&place.full).unwrap_or(&found);
        return Err(keep(format!("{what} lies in it: `{}`", found.display())));
    }
    Ok(())
}

/// What would be lost with a worktree, if anything:
///
/// - files that are untracked, apart from those the `.gitignore` files ignore, or that `git status` shows as
///   changed, or whose content is not that of the commit, whatever their size and time say;
/// - commits that were checked out in it and that no branch, tag or remote-tracking branch leads to, unless they
///   came along with a job (the dispatching machine has them).
async fn own_work(
    ctx: &Context,
    look: &Look<'_>,
    row: &Worktree,
) -> Result<Option<code::Own>, Stays> {
    let (head, commits) = lost_commits(look, &local_refs(&row.path, row.epoch)).await?;
    let index = ctx.data_dir.join(format!("index-{}", row.epoch.get()));
    let differs = files_differ(look).await? || contents_differ(look, &index).await?;
    if !differs && commits.is_empty() {
        return Ok(None);
    }
    Ok(Some(code::Own {
        known: known_below(look.git, look.path, &head).await?,
        head,
        commits,
    }))
}

/// Whether a file is untracked or shown as changed.
async fn files_differ(look: &Look<'_>) -> Result<bool, Stays> {
    // By the `.gitignore` files alone: what the user's or the repository's private lists hide
    // (`core.excludesFile`, `.git/info/exclude`) is there to lose.
    let untracked = look.command(&[
        "ls-files",
        "--others",
        "--exclude-per-directory=.gitignore",
        "-z",
    ]);
    match look.git.output(untracked).await {
        Ok(list) if list.success && list.stderr.is_empty() && list.stdout.is_empty() => {}
        Ok(list) if !list.stderr.is_empty() => {
            // A warning can mean that git left a directory out.
            return Err(keep(format!("`git ls-files` says: {}", list.stderr)));
        }
        Ok(_) | Err(GitError::TooLong(_)) => return Ok(true),
        Err(e) => return Err(e.into()),
    }
    look.changed(None).await
}

/// The commit that is checked out, and those that were ever checked out and are on no branch, tag or
/// remote, nor below `local`, where the code that came along with its jobs is.
async fn lost_commits(look: &Look<'_>, local: &str) -> Result<(String, Vec<String>), Stays> {
    let mut commits = BTreeSet::new();
    let reflog = look.run(&["rev-list", "--walk-reflogs", "HEAD"]).await?;
    for line in reflog.lines() {
        match object_id(line) {
            Some(id) => commits.insert(id),
            None => return Err(keep("the commits checked out in it cannot be read")),
        };
    }
    if commits.is_empty() {
        return Err(keep("which commits were checked out in it is not known"));
    }
    let head = look
        .run(&["rev-parse", "--verify", "HEAD^{commit}"])
        .await?;
    let Some(head) = object_id(&head) else {
        return Err(keep("which commit is checked out in it is not known"));
    };
    commits.insert(head.clone());
    let commits: Vec<String> = commits.into_iter().collect();
    let mut lost = Vec::new();
    for chunk in commits.chunks(COMMITS_PER_COMMAND) {
        let mut command = look.command(&["rev-list"]).limit(LIST_LIMIT);
        for commit in chunk {
            command = command.arg(commit);
        }
        // Not `--all`: that includes this worktree's own HEAD, which goes with it.
        for arg in ["--not", "--branches", "--tags", "--remotes"] {
            command = command.arg(arg);
        }
        command = command.arg(format!("--glob={local}/*")).arg("--");
        let unreachable = look.git.run(command).await?;
        let unreachable: BTreeSet<&str> = unreachable.lines().collect();
        lost.extend(
            chunk
                .iter()
                .filter(|commit| unreachable.contains(commit.as_str()))
                .cloned(),
        );
    }
    Ok((head, lost))
}

/// Whether the content of a file is not the commit's. With `index`, a file of its own that knows no
/// sizes and times, git compares contents. Last, because it reads every file.
async fn contents_differ(look: &Look<'_>, index: &Path) -> Result<bool, Stays> {
    let clear = || {
        for path in [index.to_path_buf(), index.with_extension("lock")] {
            let _ = std::fs::remove_file(path);
        }
    };
    clear();
    let read = look
        .git
        .run(
            look.command(&["read-tree", "HEAD"])
                .env("GIT_INDEX_FILE", index),
        )
        .await;
    let list = look.command(&["ls-files", "-z"]).limit(LIST_LIMIT);
    let changed = match read {
        Ok(_) => {
            // Only to be quicker.
            if let Ok(files) = look.git.run(list.env("GIT_INDEX_FILE", index)).await {
                read_ahead(look.path, &files).await;
            }
            look.changed(Some(index)).await
        }
        Err(e) => Err(e.into()),
    };
    clear();
    changed
}

fn same_path(a: &Path, b: &Path) -> bool {
    paths::is_within(a, b) && paths::is_within(b, a)
}

/// Whether git's record of a worktree (`<repository>/worktrees/<name>`) is that of the
/// worktree at `path`: a `.git` file taken from another one would let the checks look at that
/// one's commits.
fn names_worktree(git_dir: &Path, path: &Path) -> bool {
    std::fs::read_to_string(git_dir.join("gitdir")).is_ok_and(|text| {
        // The worktree's `.git` file; git can write it relative to its record.
        let dot_git = paths::plain(git_dir).join(text.trim_end());
        dot_git
            .parent()
            .and_then(|dir| std::fs::canonicalize(dir).ok())
            .is_some_and(|dir| same_path(&dir, path))
    })
}

/// When jobs last used a directory.
enum LastUse {
    /// An attempt in it has not ended.
    InUse,
    /// One has ended, but the node could not end its processes. Which of them still run cannot
    /// be told for certain: one can have left its process group and dropped its environment.
    /// Only a restart of the machine settles it.
    Uncertain,
    /// The latest end of an attempt in it.
    Ended(i64),
    Unknown,
}

/// The attempts whose working directory was one of `dirs` or lies in one, and `members`, wherever they
/// worked. For attempts that have not ended and processes that may still run, also those above it.
fn last_use(ctx: &Context, dirs: &[&Path], members: &[LeaseEpoch]) -> Result<LastUse, DbError> {
    let boot = ctx.store.boot_id().as_str();
    // Nothing started before the machine did still runs.
    let launches: Vec<(Option<String>, Option<i64>, bool, i64)> = ctx.store.with_conn(|conn| {
        conn.prepare(
            "SELECT working_dir, ended_at_ms, coalesce(tree_gone, 0) = 1 OR boot_id <> ?1, lease_epoch
               FROM launches WHERE accepted_at_ms IS NOT NULL",
        )?
        .query_map([boot], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect()
    })?;
    let mut last = None;
    let mut uncertain = false;
    for (working_dir, ended_at, tree_gone, epoch) in launches {
        let working_dir = working_dir.map(PathBuf::from);
        let member = members.iter().any(|member| epoch_i64(*member) == epoch);
        let near = |is: fn(&Path, &Path) -> bool| {
            member
                || working_dir
                    .as_ref()
                    .is_some_and(|used| dirs.iter().any(|dir| is(used, dir)))
        };
        if !near(paths::overlaps) {
            continue;
        }
        if ended_at.is_none() {
            return Ok(LastUse::InUse);
        }
        uncertain |= !tree_gone;
        if near(paths::is_within) {
            last = last.max(ended_at);
        }
    }
    if uncertain {
        return Ok(LastUse::Uncertain);
    }
    Ok(last.map_or(LastUse::Unknown, LastUse::Ended))
}

/// Why the output of `git worktree list --porcelain` speaks against removing the worktree
/// at `path`: git does not know it, or another one lies in it.
fn registration_problem(list: &str, path: &Path) -> Option<String> {
    let mut known = false;
    for line in list.lines() {
        if let Some(other) = line.strip_prefix("worktree ") {
            let Ok(other) = paths::resolve(Path::new(other)) else {
                continue;
            };
            let current_is_this = same_path(&other, path);
            known |= current_is_this;
            if !current_is_this && paths::is_within(&other, path) {
                return Some(format!(
                    "another worktree lies in it: `{}`",
                    paths::plain(&other).display()
                ));
            }
        }
    }
    (!known).then(|| "git does not list it as a worktree".to_owned())
}

/// The file in a worktree's git directory that says an operation is half done; such an
/// operation may hold changes nothing else names (`rebase --autostash`).
fn unfinished_operation(git_dir: &Path) -> Option<&'static str> {
    [
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "MERGE_HEAD",
        "MERGE_AUTOSTASH",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
    ]
    .into_iter()
    .find(|name| git_dir.join(name).symlink_metadata().is_ok())
}

/// Reads `git ls-files -v --stage -z`: a submodule, or a file whose changes `git status`
/// does not show (`update-index --assume-unchanged`, `--skip-worktree`).
fn hidden_file(list: &str, worktree: &Path) -> Option<String> {
    for entry in list.split('\0').filter(|entry| !entry.is_empty()) {
        let Some((facts, name)) = entry.split_once('\t') else {
            return Some("its files cannot be listed".to_owned());
        };
        let mut facts = facts.split(' ');
        let (tag, mode) = (facts.next().unwrap_or_default(), facts.next());
        if mode == Some("160000") {
            return Some("it has submodules".to_owned());
        }
        // `S` alone: a sparse checkout left the file out.
        let hidden = tag.chars().any(|c| c.is_ascii_lowercase())
            || (tag == "S" && worktree.join(name).symlink_metadata().is_ok());
        if hidden {
            return Some(format!("git is told not to look for changes in `{name}`"));
        }
    }
    None
}

/// The device a directory lies on; the same for all where that cannot matter: on Windows a
/// disk mounted in a directory is a link, which is not followed.
fn device_of(dir: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(dir.symlink_metadata()?.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(0)
    }
}

/// The first place below `root` that is not the worktree's own: a repository (also a bare
/// one) or another worktree, or a directory on another device than `root`, such as a mounted
/// disk. With `own` the root is a worktree, whose `.git` does not count. Links are not followed: what they lead to
/// stays. Any directory that cannot be read is an error.
fn foreign_place(
    root: &Path,
    own: bool,
    device: impl Fn(&Path) -> io::Result<u64>,
) -> io::Result<Option<(&'static str, PathBuf)>> {
    const REPOSITORY: &str = "another repository or worktree";
    let home = device(root)?;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if device(&dir)? != home {
            return Ok(Some(("another disk", dir)));
        }
        let (mut head, mut objects, mut refs) = (false, false, false);
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let is_dir = entry.file_type()?.is_dir();
            if name.eq_ignore_ascii_case(".git") {
                if !own || dir != root {
                    return Ok(Some((REPOSITORY, dir)));
                }
                continue;
            }
            head |= name == "HEAD" && !is_dir;
            objects |= name == "objects" && is_dir;
            refs |= name == "refs" && is_dir;
            if is_dir {
                pending.push(entry.path());
            }
        }
        if head && objects && refs {
            return Ok(Some((REPOSITORY, dir)));
        }
    }
    Ok(None)
}

fn removed_form(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(REMOVED_SUFFIX);
    path.with_file_name(name)
}

/// Marks a worktree as being removed, or as `ready` again.
fn mark_removing(ctx: &Context, row: &Worktree, removing: bool) -> Result<(), DbError> {
    let (state, at) = if removing {
        ("removing", Some(now_ms()))
    } else {
        ("ready", None)
    };
    ctx.store.with_conn(|conn| {
        conn.execute(
            "UPDATE worktrees SET state = ?1, removing_at_ms = ?2 WHERE lease_epoch = ?3",
            params![state, at, epoch_i64(row.epoch)],
        )
    })?;
    Ok(())
}

/// Puts directories out of the way before they are deleted, all of them or none: marks them (`mark`), so that after a
/// crash a renamed one is known to be the node's, and renames them, which fails on Windows while a program uses something
/// in one. Returns why they stay, if they do.
fn take_away(dirs: &[&Path], mark: impl Fn(bool) -> Result<(), DbError>) -> Option<String> {
    let there = |path: &Path| path.symlink_metadata().is_ok();
    let forms: Vec<(&Path, PathBuf)> = dirs.iter().map(|dir| (*dir, removed_form(dir))).collect();
    if let Some((_, way)) = forms.iter().find(|(_, form)| there(form)) {
        return Some(format!("`{}` is in the way", way.display()));
    }
    if let Err(e) = mark(true) {
        return Some(format!("its removal cannot be recorded: {e}"));
    }
    let present: Vec<_> = forms.iter().filter(|(dir, _)| there(dir)).collect();
    for (done, (from, to)) in present.iter().enumerate() {
        let Err(e) = std::fs::rename(from, to) else {
            continue;
        };
        for (from, to) in &present[..done] {
            if let Err(e) = std::fs::rename(to, from) {
                // The mark stays, and with it the removal.
                return Some(unfinished(to, &e));
            }
        }
        // Should this fail, the next pass sees that nothing was renamed.
        if let Err(e) = mark(false) {
            tracing::error!(error = %e, "cannot record that a directory stays");
        }
        return Some(format!("it is in use: {e}"));
    }
    None
}

fn unfinished(left: &Path, error: &io::Error) -> String {
    format!(
        "its removal is not finished, `{}` is left: {error}",
        left.display()
    )
}

/// Deletes what [`take_away`] renamed. Returns why not, if it cannot.
async fn delete(dirs: &[&Path]) -> Option<String> {
    for dir in dirs {
        let renamed = removed_form(dir);
        if let Err(e) = remove_tree(&renamed, Duration::from_secs(1)).await {
            return Some(unfinished(&renamed, &e));
        }
    }
    None
}

/// Removes an examined worktree, then git's record. Returns why it stays, if it does.
async fn remove(ctx: &Context, row: &Worktree, git_dir: Option<&Path>) -> Option<String> {
    if let Some(why) = take_away(&[&row.path], |removing| mark_removing(ctx, row, removing)) {
        return Some(why);
    }
    finish_removal(ctx, row, git_dir).await
}

/// Goes on with a removal a crash or an error interrupted.
async fn continue_removal(ctx: &Context, row: &Worktree) -> Option<String> {
    if !worktree::root_is_there(&row.path) {
        return Some(format!("its removal is not finished, and {ROOT_AWAY}"));
    }
    let renamed = removed_form(&row.path);
    if renamed.symlink_metadata().is_err() && row.path.symlink_metadata().is_ok() {
        // Marked, but not renamed. Someone may have used it since: examined again next time.
        if let Err(e) = mark_removing(ctx, row, false) {
            tracing::error!(error = %e, "cannot record that a worktree stays");
        }
        return None;
    }
    finish_removal(ctx, row, None).await
}

async fn finish_removal(ctx: &Context, row: &Worktree, git_dir: Option<&Path>) -> Option<String> {
    if let Some(why) = delete(&[&row.path]).await {
        return Some(why);
    }
    let registered = ctx.config.repos.get(&row.repo).map(|r| r.path.as_path());
    if let Some(repo) = git_dir.or(registered) {
        worktree::forget_in_git(&ctx.worktrees.git, repo, &row.path).await;
    }
    if let Err(e) = worktree::forget(ctx, row).await {
        return Some(e);
    }
    tracing::info!(path = %row.path.display(), "worktree removed");
    None
}

// ---- job directories ----

/// A job directory that was not removed yet, with what its launch record says.
#[derive(Debug, Clone)]
struct JobDirRow {
    path: PathBuf,
    ids: AttemptIds,
    /// The kinds of files that were not uploaded.
    pending: Vec<&'static str>,
    /// Whether the attempt was accepted and its agent may have started.
    started: bool,
    ended_at: Option<i64>,
    /// Whether it belongs to an earlier registration of the node, whose hub or name no
    /// longer hears of it.
    foreign: bool,
}

/// What of a job directory nothing can make again.
const EVIDENCE: &str = "evidence";

const JOB_DIRS: &str = "SELECT d.path, d.lease_epoch, d.job, d.attempt, d.raw_output_state,
        d.transcript_state, d.otel_state, d.evidence_state,
        l.accepted_at_ms IS NOT NULL AND coalesce(l.process_end, '') <> 'not_started',
        l.ended_at_ms, coalesce(l.foreign_attempt, 0)
   FROM job_dirs d LEFT JOIN launches l ON l.lease_epoch = d.lease_epoch
  WHERE d.removed_at_ms IS NULL";

fn job_dir_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobDirRow> {
    let mut pending = Vec::new();
    for (column, what) in [
        (4, "raw output"),
        (5, "transcript"),
        (6, "telemetry"),
        (7, EVIDENCE),
    ] {
        if row.get::<_, String>(column)? == "pending" {
            pending.push(what);
        }
    }
    let number = |i: i64| u64::try_from(i).unwrap_or_default();
    Ok(JobDirRow {
        path: PathBuf::from(row.get::<_, String>(0)?),
        ids: AttemptIds {
            epoch: LeaseEpoch::new(number(row.get(1)?)),
            job: JobId::new(number(row.get(2)?)),
            attempt: AttemptNo::new(row.get(3)?),
        },
        pending,
        started: row.get(8)?,
        ended_at: row.get(9)?,
        foreign: row.get(10)?,
    })
}

/// The job directories that were not removed yet, oldest first.
fn job_dirs(ctx: &Context) -> Result<Vec<JobDirRow>, DbError> {
    ctx.store.with_conn(|conn| {
        conn.prepare(&format!("{JOB_DIRS} ORDER BY d.lease_epoch"))?
            .query_map([], job_dir_row)?
            .collect()
    })
}

fn job_dir_of(ctx: &Context, epoch: LeaseEpoch) -> Result<Option<JobDirRow>, DbError> {
    ctx.store.with_conn(|conn| {
        conn.query_row(
            &format!("{JOB_DIRS} AND d.lease_epoch = ?1"),
            [epoch_i64(epoch)],
            job_dir_row,
        )
        .optional()
    })
}

/// Records that a job directory was removed, together with `events`.
fn note_removed(ctx: &Context, epoch: LeaseEpoch, events: Vec<NewEvent>) {
    let marked = ctx.store.commit(events, |tx, _| {
        tx.execute(
            "UPDATE job_dirs SET removed_at_ms = ?1 WHERE lease_epoch = ?2",
            params![now_ms(), epoch_i64(epoch)],
        )
    });
    if let Err(e) = marked {
        tracing::error!(error = %e, "cannot record that a job directory was removed");
    }
}

async fn clean_job_dir(ctx: &Context, executor: &Executor, row: &JobDirRow, visit: Visit) {
    if !row.started {
        discard_job_dir(ctx, executor, row.ids.epoch).await;
        return;
    }
    let (Some((now, age)), Some(ended_at)) = (
        visit.judge(ctx.config.node.keep_job_dirs_days),
        row.ended_at,
    ) else {
        return;
    };
    if now.saturating_sub(ended_at) < age || executor.is_active(row.ids.epoch) {
        return;
    }
    if visit != Visit::Named && !row.pending.is_empty() {
        if row.pending.contains(&EVIDENCE) {
            // Nothing can make it again.
            note_job_dir(
                ctx,
                row.ids.epoch,
                Some("the hub never took evidence or files to send back that are in it"),
            );
            return;
        }
        if now.saturating_sub(ended_at) < i64::from(KEEP_UNSAVED_DAYS) * DAY_MS {
            return;
        }
    }
    // A job that has not finished may still send files from here.
    if let Err(stays) = asked_for_job_dir(ctx, row, age).await {
        if let Stays::Because(reason) = stays {
            note_job_dir(ctx, row.ids.epoch, Some(&reason));
        }
        return;
    }
    // No upload reads from it meanwhile.
    let Some(_collecting) = executor.begin_collect(row.ids.epoch, &[]) else {
        return;
    };
    let _using = ctx.worktrees.dirs.lock(&row.path).await;
    if let Err(why) = delete_job_dir(ctx, &row.path).await {
        note_job_dir(ctx, row.ids.epoch, Some(&why));
        return;
    }
    // After the deletion: should the node stop in between, the next pass finds nothing to
    // delete and says it then.
    let events = if row.pending.is_empty() || row.foreign {
        Vec::new()
    } else {
        vec![executor.notice(
            NoticeLevel::Warning,
            "files_not_saved",
            &format!(
                "the job directory was removed {} days after the job ended, although the hub never \
                 took these files, which are lost: {}",
                now_ms().saturating_sub(ended_at) / DAY_MS,
                row.pending.join(", ")
            ),
            Some(row.ids),
        )]
    };
    note_removed(ctx, row.ids.epoch, events);
}

/// Whether the hub lets a job directory go. One whose job it does not know goes, as nobody can go
/// on from it.
async fn asked_for_job_dir(ctx: &Context, row: &JobDirRow, age: i64) -> Result<(), Stays> {
    let mut uses = asking::all_uses(ctx)?;
    uses.retain(|used| used.by.lease_epoch == row.ids.epoch);
    asking::check_hub(ctx, &[&row.path], &uses, age, Doubt::Goes).await
}

/// Records why a job directory stays although it is old enough.
fn note_job_dir(ctx: &Context, epoch: LeaseEpoch, reason: Option<&str>) {
    let noted = ctx.store.with_conn(|conn| {
        conn.execute(
            "UPDATE job_dirs SET kept_reason = ?1 WHERE lease_epoch = ?2",
            params![reason, epoch_i64(epoch)],
        )
    });
    if let Err(e) = noted {
        tracing::error!(error = %e, "cannot record why a job directory is kept");
    }
}

/// Removes the job directory of an attempt whose agent never started; nothing of it is
/// uploaded. Anything else stays.
pub(crate) async fn discard_job_dir(ctx: &Context, executor: &Executor, epoch: LeaseEpoch) {
    let row = match job_dir_of(ctx, epoch) {
        Ok(row) => row,
        Err(e) => {
            tracing::error!(error = %e, "cannot read the recorded job directories");
            return;
        }
    };
    let Some(row) = row.filter(|row| !row.started) else {
        return;
    };
    let _using = ctx.worktrees.dirs.lock(&row.path).await;
    // The hub may have sent the attempt again after a restart of the node.
    if executor.is_active(epoch) || delete_job_dir(ctx, &row.path).await.is_err() {
        return;
    }
    note_removed(ctx, epoch, Vec::new());
}

/// Deletes a recorded job directory, which must lie in the node's `jobs/`.
async fn delete_job_dir(ctx: &Context, path: &Path) -> Result<(), String> {
    let jobs = ctx.data_dir.join(qarig_runtimes::JobDir::JOBS_DIR_NAME);
    let in_jobs = path.parent().is_some_and(|parent| {
        matches!((paths::resolve(parent), paths::resolve(&jobs)), (Ok(a), Ok(b)) if same_path(&a, &b))
    });
    if !in_jobs {
        tracing::warn!(path = %path.display(), "a recorded job directory lies elsewhere; it stays");
        return Err("it does not lie where the node makes job directories".to_owned());
    }
    remove_tree(path, Duration::from_secs(1)).await.map_err(|e| {
        tracing::warn!(error = %e, path = %path.display(), "a job directory cannot be removed yet");
        format!("its removal is not finished: {e}")
    })
}

#[cfg(test)]
mod tests;
