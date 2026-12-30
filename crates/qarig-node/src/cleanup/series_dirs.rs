//! Removing the directories of series of jobs ([`crate::series`]) after their time.
//!
//! A series goes `[node] keep_series_days` after its last job ended, its directory and its temporary
//! one together, and only when
//!
//! - none of its attempts is being prepared, runs or may still have processes, and no other job works
//!   there;
//! - what its jobs were to send back has arrived;
//! - no repository lies in it and no other disk is mounted in it: unlike in a worktree nothing says
//!   whether what is in a repository exists anywhere else;
//! - the hub knows every one of its jobs, and none that has not finished goes on from it.
//!
//! Its record stays, so that a job that goes on from it is refused instead of starting afresh.

use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_platform::paths;
use qarig_protocol::ids::LeaseEpoch;
use qarig_protocol::node::{KnownEvent, SeriesDirectoryEvent};
use rusqlite::params;

use super::asking::{self, Doubt, Use};
use super::{LastUse, ROOT_AWAY, Stays, Visit, foreign_place, keep, removed_form, same_path};
use crate::context::Context;
use crate::db::DbError;
use crate::executor::Executor;
use crate::series::{self, Series};
use crate::store::{epoch_i64, now_ms};
use crate::worktree::{self, detached, full_form, remove_tree};

/// How long a directory that was renamed is tried to be deleted at once.
const PATIENCE: Duration = Duration::from_secs(1);

pub(super) async fn clean(ctx: &Context, executor: &Executor, listed: &Series, visit: Visit) {
    let _using = ctx.worktrees.dirs.lock(&listed.path).await;
    // As it is now that no job can be about to use it.
    let row = match series::by_id(&ctx.store, listed.id) {
        Ok(Some(row)) if !row.removed => row,
        Ok(_) => return,
        Err(e) => {
            tracing::error!(error = %e, "cannot read the recorded directory of a series");
            return;
        }
    };
    if row.removing {
        let reason = go_on(ctx, &row).await;
        note(ctx, &row, reason.as_deref());
        return;
    }
    // Without a time to judge by, what the pass before found stays noted.
    let Some((now, age)) = visit.judge(ctx.config.node.keep_series_days) else {
        return;
    };
    let reason = match examine(ctx, executor, &row, now, age, visit).await {
        Ok(()) => remove(ctx, &row).await,
        Err(Stays::InTime) => visit.refusal(),
        Err(Stays::Because(reason)) => Some(reason),
        Err(Stays::Gone) => finish(ctx, &row).err().map(|e| e.to_string()),
    };
    note(ctx, &row, reason.as_deref());
}

fn note(ctx: &Context, row: &Series, reason: Option<&str>) {
    if let Some(reason) = reason {
        tracing::info!(path = %row.path.display(), reason, "directory of a series kept");
    }
    let noted = ctx.store.with_conn(|conn| {
        conn.execute(
            "UPDATE series SET checked_at_ms = ?1, kept_reason = ?2 WHERE id = ?3",
            params![now_ms(), reason, epoch_i64(row.id)],
        )
    });
    if let Err(e) = noted {
        tracing::error!(error = %e, "cannot record why the directory of a series is kept");
    }
}

/// Its directory and its temporary one.
fn both(row: &Series) -> [&Path; 2] {
    [&row.path, &row.temp]
}

async fn examine(
    ctx: &Context,
    executor: &Executor,
    row: &Series,
    now: i64,
    age: i64,
    visit: Visit,
) -> Result<(), Stays> {
    let members = series::members(&ctx.store, row.id)?;
    let uses = asking::uses_of(ctx, &both(row), &members)?;
    check_use(ctx, executor, row, &members, now, age)?;
    let there = check_place(&row.path)?;
    let temp = check_place(&row.temp)?;
    if there.is_none() && !row.emptied && !worktree::root_is_there(&row.path) {
        return Err(keep(ROOT_AWAY));
    }
    if there.is_none() && temp.is_none() {
        // One nothing was in is made again when a job needs it.
        return Err(if row.emptied {
            Stays::InTime
        } else {
            Stays::Gone
        });
    }
    let doubt = if visit == Visit::Named {
        Doubt::Goes
    } else {
        asking::check_sent_back(ctx, &uses)?;
        Doubt::Keeps
    };
    asking::check_hub(ctx, &both(row), &uses, age, doubt).await?;
    for place in [there, temp].into_iter().flatten() {
        let scanned = place.clone();
        let found = detached(move || foreign_place(&scanned, false, super::device_of)).await?;
        if let Some((what, found)) = found {
            let found = found.strip_prefix(&place).unwrap_or(&found).to_path_buf();
            return Err(keep(format!(
                "{what} lies in it: `{}`; nobody can say what of it exists elsewhere",
                found.display()
            )));
        }
    }
    // Looking may have taken minutes.
    check_use(ctx, executor, row, &members, now, age)?;
    asking::check_hub(ctx, &both(row), &uses, age, doubt).await
}

/// Its age, and who uses it or may still do.
fn check_use(
    ctx: &Context,
    executor: &Executor,
    row: &Series,
    members: &[LeaseEpoch],
    now: i64,
    age: i64,
) -> Result<(), Stays> {
    if members.iter().any(|epoch| executor.is_active(*epoch))
        || both(row).into_iter().any(|dir| executor.uses(dir))
    {
        return Err(Stays::InTime);
    }
    let last_used = match super::last_use(ctx, &both(row), members)? {
        // Nothing ever started there: `series::discard_unused` deals with it.
        LastUse::InUse | LastUse::Unknown => return Err(Stays::InTime),
        LastUse::Uncertain => return Err(keep(super::MAY_STILL_RUN)),
        LastUse::Ended(at) => at,
    };
    if now.saturating_sub(last_used) < age {
        return Err(Stays::InTime);
    }
    Ok(())
}

/// The form of a directory for file operations below it, `None` when it is not there. An error when
/// it is not where it was made.
fn check_place(path: &Path) -> Result<Option<PathBuf>, Stays> {
    let Some(full) = full_form(path)? else {
        return Ok(None);
    };
    let resolved = paths::plain(&paths::resolve(path)?);
    let parent = path.parent().map(paths::resolve).transpose()?;
    let made = parent
        .zip(path.file_name())
        .map(|(parent, name)| paths::plain(&parent).join(name));
    if !made.is_some_and(|made| same_path(&made, &resolved)) {
        return Err(keep(format!(
            "its path leads to `{}` now",
            resolved.display()
        )));
    }
    Ok(Some(full))
}

fn mark(ctx: &Context, row: &Series, removing: bool) -> Result<(), DbError> {
    ctx.store.with_conn(|conn| {
        conn.execute(
            "UPDATE series SET removing_at_ms = ?1 WHERE id = ?2",
            params![removing.then(now_ms), epoch_i64(row.id)],
        )
    })?;
    Ok(())
}

fn unmark(ctx: &Context, row: &Series) {
    if let Err(e) = mark(ctx, row, false) {
        tracing::error!(error = %e, "cannot record that the directory of a series stays");
    }
}

fn there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Removes an examined series: marks it, renames both directories, deletes them. Renaming fails on
/// Windows while a program uses something in one, and then neither goes. Returns why it stays, if it
/// does.
async fn remove(ctx: &Context, row: &Series) -> Option<String> {
    let (path, temp) = (removed_form(&row.path), removed_form(&row.temp));
    if let Some(way) = [&path, &temp].into_iter().find(|form| there(form)) {
        return Some(format!("`{}` is in the way", way.display()));
    }
    if let Err(e) = mark(ctx, row, true) {
        return Some(format!("its removal cannot be recorded: {e}"));
    }
    // The directory itself last: `go_on` reads from it whether both were renamed.
    let mut renamed: Vec<(&PathBuf, &PathBuf)> = Vec::new();
    for (from, to) in [(&row.temp, &temp), (&row.path, &path)] {
        if !there(from) {
            continue;
        }
        if let Err(e) = std::fs::rename(from, to) {
            for (from, to) in renamed {
                if let Err(e) = std::fs::rename(to, from) {
                    // The mark stays, and with it the removal.
                    return Some(format!(
                        "its removal is not finished, `{}` is left: {e}",
                        to.display()
                    ));
                }
            }
            unmark(ctx, row);
            return Some(format!("it is in use: {e}"));
        }
        renamed.push((from, to));
    }
    finish_removal(ctx, row).await
}

/// Goes on with a removal a crash or an error interrupted. The caller holds its lock.
pub(crate) async fn go_on(ctx: &Context, row: &Series) -> Option<String> {
    if !row.emptied && !worktree::root_is_there(&row.path) {
        return Some(format!("its removal is not finished, and {ROOT_AWAY}"));
    }
    if there(&row.path) || (there(&row.temp) && !there(&removed_form(&row.path))) {
        // The directory itself is renamed last, so it was not decided yet: what was renamed goes
        // back, and it is examined again next time.
        let temp = removed_form(&row.temp);
        if there(&temp)
            && !there(&row.temp)
            && let Err(e) = std::fs::rename(&temp, &row.temp)
        {
            return Some(format!("`{}` cannot be put back: {e}", temp.display()));
        }
        unmark(ctx, row);
        return None;
    }
    finish_removal(ctx, row).await
}

async fn finish_removal(ctx: &Context, row: &Series) -> Option<String> {
    for renamed in [removed_form(&row.path), removed_form(&row.temp)] {
        if let Err(e) = remove_tree(&renamed, PATIENCE).await {
            return Some(format!(
                "its removal is not finished, `{}` is left: {e}",
                renamed.display()
            ));
        }
    }
    if let Err(e) = finish(ctx, row) {
        return Some(format!("its removal cannot be recorded: {e}"));
    }
    tracing::info!(path = %row.path.display(), "directory of a series removed");
    None
}

/// Records that a series is gone, and tells the hub.
fn finish(ctx: &Context, row: &Series) -> Result<(), DbError> {
    let last = asking::all_uses(ctx)?;
    let members = series::members(&ctx.store, row.id)?;
    let event = last
        .iter()
        .rev()
        .find(|used| members.contains(&used.by.lease_epoch))
        .filter(|used| !used.is_foreign())
        .map(|used| said_gone(row, used));
    // One nothing was in stays as it was: only its temporary files are gone.
    ctx.store.commit(event.into_iter().collect(), |tx, _| {
        tx.execute(
            "UPDATE series SET removing_at_ms = NULL, bytes = 0,
                    removed_at_ms = CASE WHEN emptied = 1 THEN NULL ELSE ?1 END
              WHERE id = ?2",
            params![now_ms(), epoch_i64(row.id)],
        )
    })?;
    Ok(())
}

fn said_gone(row: &Series, used: &Use) -> crate::store::NewEvent {
    KnownEvent::SeriesDirectory(SeriesDirectoryEvent {
        job: used.by.job,
        attempt: used.by.attempt,
        lease_epoch: used.by.lease_epoch,
        path: row.path.to_string_lossy().into_owned(),
        bytes: 0,
        remove_after: None,
    })
    .into()
}
