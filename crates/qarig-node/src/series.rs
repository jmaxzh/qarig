//! The directories of a series of jobs (ADR 0036): a job and those that go on from it, each on
//! this node, share
//!
//! ```text
//! <worktree_root>/j-<first job>-<lease epoch>/
//! ├─ files/        what came along with the jobs
//! └─ out/<job>/    what each job makes
//! <system's temporary directory>/qarig-<node>-<lease epoch>/
//! ```
//!
//! They are not in a worktree: a repository a job makes there would keep the worktree for good,
//! and a build that removes untracked files would take what came along. Every job has an `out` of its own, so
//! what a job that broke off did not make is missing, not that of the job before.
//!
//! Like worktrees they are recorded before they exist, and a directory without a record is never
//! touched. Nothing here removes a directory with something in it that a job may have made.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_platform::paths;
use qarig_protocol::Timestamp;
use qarig_protocol::domain::RuntimeId;
use qarig_protocol::ids::LeaseEpoch;
use qarig_protocol::node::{KnownEvent, RejectReason, SeriesDirectoryEvent, StartJob};
use qarig_runtimes::Places;
use rusqlite::{OptionalExtension, params};

use crate::cleanup;
use crate::context::Context;
use crate::db::DbError;
use crate::executor::{AttemptIds, Executor};
use crate::files::real_dir;
use crate::policy::{self, Rejection};
use crate::repos::temporary;
use crate::store::{Store, epoch_i64, now_ms};
use crate::worktree::{self, detached, remove_tree};

/// The directory of the files that came along.
const FILES: &str = "files";

/// The directory of the jobs' own directories.
const OUT: &str = "out";

/// Where files are while they arrive.
pub(crate) const INCOMING: &str = "incoming";

/// How long an unused directory is tried to be deleted at once.
const DISCARD_PATIENCE: Duration = Duration::from_secs(1);

/// How many characters of the node's id are in the name of a temporary directory: several nodes
/// can share the system's.
const NODE_CHARS: usize = 6;

/// A recorded series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Series {
    /// The lease epoch of its first attempt.
    pub id: LeaseEpoch,
    /// Its directory.
    pub path: PathBuf,
    /// Its temporary directory.
    pub temp: PathBuf,
    /// Whether it was removed because nothing was in it.
    pub emptied: bool,
    /// Whether its removal has begun ([`crate::cleanup`]).
    pub removing: bool,
    /// Whether it was removed.
    pub removed: bool,
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Series> {
    Ok(Series {
        id: LeaseEpoch::new(u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default()),
        path: PathBuf::from(row.get::<_, String>(1)?),
        temp: PathBuf::from(row.get::<_, String>(2)?),
        emptied: row.get(3)?,
        removing: row.get(4)?,
        removed: row.get(5)?,
    })
}

const SELECT: &str = "SELECT s.id, s.path, s.temp_path, s.emptied, s.removing_at_ms IS NOT NULL,
        s.removed_at_ms IS NOT NULL FROM series s";

/// The series that were not removed, oldest first.
pub(crate) fn all(store: &Store) -> Result<Vec<Series>, DbError> {
    store.with_conn(|conn| {
        conn.prepare(&format!(
            "{SELECT} WHERE s.removed_at_ms IS NULL ORDER BY s.id"
        ))?
        .query_map([], from_row)?
        .collect()
    })
}

/// The series `id`.
pub(crate) fn by_id(store: &Store, id: LeaseEpoch) -> Result<Option<Series>, DbError> {
    store.with_conn(|conn| {
        conn.query_row(
            &format!("{SELECT} WHERE s.id = ?1"),
            [epoch_i64(id)],
            from_row,
        )
        .optional()
    })
}

/// The attempts of the series `id`, oldest first.
pub(crate) fn members(store: &Store, id: LeaseEpoch) -> Result<Vec<LeaseEpoch>, DbError> {
    store.with_conn(|conn| {
        conn.prepare("SELECT lease_epoch FROM series_uses WHERE series = ?1 ORDER BY lease_epoch")?
            .query_map([epoch_i64(id)], |row| {
                Ok(LeaseEpoch::new(
                    u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default(),
                ))
            })?
            .collect()
    })
}

/// The series the attempt `epoch` belongs to.
pub(crate) fn of_epoch(store: &Store, epoch: LeaseEpoch) -> Result<Option<Series>, DbError> {
    store.with_conn(|conn| {
        conn.query_row(
            &format!("{SELECT} JOIN series_uses u ON u.series = s.id WHERE u.lease_epoch = ?1"),
            [epoch_i64(epoch)],
            from_row,
        )
        .optional()
    })
}

/// The `out` directories of a series' jobs, by job, and that of the attempt `epoch`.
fn outs(
    store: &Store,
    series: &Series,
    epoch: LeaseEpoch,
) -> Result<(BTreeMap<u64, PathBuf>, Option<PathBuf>), DbError> {
    let rows: Vec<(i64, i64, String)> = store.with_conn(|conn| {
        conn.prepare(
            "SELECT lease_epoch, job, out_name FROM series_uses WHERE series = ?1 ORDER BY lease_epoch",
        )?
        .query_map([epoch_i64(series.id)], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect()
    })?;
    let mut own = None;
    let mut all = BTreeMap::new();
    for (used_by, job, name) in rows {
        let dir = series.path.join(OUT).join(name);
        if used_by == epoch_i64(epoch) {
            own = Some(dir.clone());
        }
        // The latest of jobs with the same number.
        all.insert(u64::try_from(job).unwrap_or_default(), dir);
    }
    Ok((all, own))
}

/// The places of the attempt `epoch`, if it has any.
pub(crate) fn places(store: &Store, epoch: LeaseEpoch) -> Result<Option<Places>, DbError> {
    let Some(series) = of_epoch(store, epoch)? else {
        return Ok(None);
    };
    let (outs, own) = outs(store, &series, epoch)?;
    Ok(own.map(|out| Places {
        files: series.path.join(FILES),
        out,
        outs,
        temp: series.temp.clone(),
        root: series.path.clone(),
    }))
}

/// The place of an attempt ([`open`]).
pub(crate) struct Opened {
    pub places: Places,
    /// The lock of the series' directory: held until the attempt has what came along.
    pub using: tokio::sync::OwnedMutexGuard<()>,
    /// Whether what earlier jobs had put there was removed for its age.
    pub lost: bool,
}

/// Gives an attempt its place: in the series of the job it goes on from, or in a new one.
/// The caller holds the lock of the series' directory afterwards, until the attempt has what
/// came along; so whatever an earlier job of the series still has to send back is copied by then.
///
/// A series that was removed for its age is made again, empty, for an agent, which is told, and for
/// steps that all run again. A command that goes on by itself is refused: nobody would tell it.
pub(crate) async fn open(ctx: &Context, command: &StartJob) -> Result<Opened, Rejection> {
    let unreadable =
        |e: DbError| temporary(format!("the recorded directories cannot be read: {e}"));
    let epoch = command.lease_epoch;
    // What an earlier run of the node made for this attempt is used again.
    let mut found = of_epoch(&ctx.store, epoch).map_err(unreadable)?;
    if found.is_none()
        && let Some(from) = command.setup.as_ref().or(command.continues.as_ref())
        && let Some(series) = of_epoch(&ctx.store, from.lease_epoch).map_err(unreadable)?
    {
        found = Some(series);
    }
    let fresh = found.is_none();
    let series = match found {
        Some(series) => series,
        None => plan(ctx, command)?,
    };
    let using = ctx.worktrees.dirs.lock(&series.path).await;
    // As it is now that nobody else changes it.
    let mut current = if fresh {
        None
    } else {
        by_id(&ctx.store, series.id).map_err(unreadable)?
    };
    if let Some(row) = current.as_ref().filter(|row| row.removing) {
        // Its removal was interrupted: it goes, or it is as it was.
        if let Some(why) = cleanup::go_on(ctx, row).await {
            return Err(temporary(format!("`{}`: {why}", row.path.display())));
        }
        current = by_id(&ctx.store, series.id).map_err(unreadable)?;
    }
    let emptied = current.is_none_or(|now| now.emptied);
    let there = series.path.symlink_metadata().is_ok();
    if fresh {
        for dir in [&series.path, &series.temp] {
            if !gone(dir) {
                return Err(Rejection::new(
                    RejectReason::WorkspaceUnavailable,
                    format!(
                        "`{}` exists, and this node did not create it",
                        dir.display()
                    ),
                ));
            }
        }
    }
    let made_here = series.id == epoch;
    if !there && !emptied && !worktree::root_is_there(&series.path) {
        return Err(temporary(
            "the worktree root is not there: its disk may not be mounted",
        ));
    }
    let lost = !there && !emptied && !made_here;
    let again = command.agent.definition.runtime != RuntimeId::Command
        || command.continues.as_ref().is_some_and(|from| from.again);
    if lost && !again {
        return Err(Rejection::new(
            RejectReason::WorkspaceUnavailable,
            format!(
                "the directory `{}` of the job this one goes on from was removed: start a new job",
                series.path.display()
            ),
        ));
    }
    record(ctx, command, &series, fresh)
        .map_err(|e| temporary(format!("the job's directory cannot be recorded: {e}")))?;
    let places = places(&ctx.store, epoch)
        .map_err(unreadable)?
        .ok_or_else(|| temporary("the job's directory was not recorded"))?;
    make(&series, &places).map_err(|(path, e)| {
        Rejection::new(
            if ctx.disk_low(&ctx.worktrees.root) {
                RejectReason::DiskFull
            } else {
                RejectReason::WorkspaceUnavailable
            },
            format!("`{}` cannot be made: {e}", path.display()),
        )
    })?;
    Ok(Opened {
        places,
        using,
        lost,
    })
}

/// Where a new series goes.
fn plan(ctx: &Context, command: &StartJob) -> Result<Series, Rejection> {
    let root = worktree::ready_root(ctx)?;
    let epoch = command.lease_epoch;
    let resolved = root.join(format!("j-{}-{}", command.job.get(), epoch.get()));
    let path = policy::working_dir_for_programs(&resolved).ok_or_else(|| {
        Rejection::new(
            RejectReason::WorkspaceUnavailable,
            format!(
                "`{}` is too long or has no plain form; set a shorter `[node] worktree_root`",
                resolved.display()
            ),
        )
    })?;
    let node: String = ctx
        .store
        .marker(epoch)
        .value()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(NODE_CHARS)
        .collect();
    Ok(Series {
        id: epoch,
        path,
        temp: ctx.temp_dir.join(format!("qarig-{node}-{}", epoch.get())),
        emptied: false,
        removing: false,
        removed: false,
    })
}

/// Records the attempt's use of a series, and the series if it is `fresh`.
fn record(ctx: &Context, command: &StartJob, series: &Series, fresh: bool) -> Result<(), DbError> {
    let job = i64::try_from(command.job.get()).unwrap_or(i64::MAX);
    let epoch = epoch_i64(command.lease_epoch);
    ctx.store.with_conn(|conn| {
        let tx = conn.unchecked_transaction()?;
        if fresh {
            tx.execute(
                "INSERT INTO series (id, job, path, temp_path, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    epoch,
                    job,
                    series.path.to_string_lossy(),
                    series.temp.to_string_lossy(),
                    now_ms()
                ],
            )?;
        }
        tx.execute(
            "UPDATE series SET emptied = 0, removed_at_ms = NULL, kept_reason = NULL WHERE id = ?1",
            [epoch_i64(series.id)],
        )?;
        tx.execute(
            "INSERT INTO series_uses (lease_epoch, series, job, out_name)
             VALUES (?1, ?2, ?3,
                     CASE WHEN EXISTS (SELECT 1 FROM series_uses WHERE series = ?2 AND job = ?3)
                          THEN ?3 || '-' || ?1 ELSE '' || ?3 END)
             ON CONFLICT (lease_epoch) DO NOTHING",
            params![epoch, epoch_i64(series.id), job],
        )?;
        tx.commit()
    })
}

/// Makes the directories that are missing, through no link.
fn make(series: &Series, places: &Places) -> Result<(), (PathBuf, io::Error)> {
    let at = |path: &Path| {
        let path = path.to_path_buf();
        move |e| (path, e)
    };
    let (parent, name) = split(&series.path).map_err(at(&series.path))?;
    let root = real_dir(parent, name).map_err(at(&series.path))?;
    real_dir(&root, FILES).map_err(at(&places.files))?;
    let out = real_dir(&root, OUT).map_err(at(&places.out))?;
    let (_, own) = split(&places.out).map_err(at(&places.out))?;
    real_dir(&out, own).map_err(at(&places.out))?;
    let (parent, name) = split(&series.temp).map_err(at(&series.temp))?;
    let temp = real_dir(parent, name).map_err(at(&series.temp))?;
    // The system's temporary directory may be everybody's.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o700))
            .map_err(at(&series.temp))?;
    }
    let _ = temp;
    Ok(())
}

fn split(path: &Path) -> io::Result<(&Path, &str)> {
    path.parent()
        .zip(path.file_name().and_then(|name| name.to_str()))
        .ok_or_else(|| io::Error::other("it has no name"))
}

/// Removes, after an attempt ended, those of its directories nothing is in. Only empty ones can
/// go this way. The caller holds the lock.
pub(crate) fn tidy(ctx: &Context, executor: &Executor, epoch: LeaseEpoch) {
    let Ok(Some(places)) = places(&ctx.store, epoch) else {
        return;
    };
    // While its disk is away, nothing says what is in it.
    if !worktree::root_is_there(&places.root) {
        return;
    }
    // Another job of the series may be about to use the others.
    if others_active(ctx, executor, epoch) {
        let _ = std::fs::remove_dir(&places.out);
        return;
    }
    for dir in [
        &places.temp,
        &places.out,
        &places.root.join(OUT),
        &places.files,
        &places.root.join(INCOMING),
        &places.root,
    ] {
        let _ = std::fs::remove_dir(dir);
    }
    if !gone(&places.root) {
        return;
    }
    let noted = ctx.store.with_conn(|conn| {
        conn.execute(
            "UPDATE series SET emptied = 1
              WHERE id = (SELECT series FROM series_uses WHERE lease_epoch = ?1)",
            [epoch_i64(epoch)],
        )
    });
    if let Err(e) = noted {
        tracing::error!(error = %e, "cannot record that a directory without content was removed");
    }
}

/// Whether another attempt of the series is being prepared or runs. A hub before protocol 1.10
/// does not keep them apart. What cannot be read counts as one.
fn others_active(ctx: &Context, executor: &Executor, epoch: LeaseEpoch) -> bool {
    let others: Result<Vec<i64>, DbError> = ctx.store.with_conn(|conn| {
        conn.prepare(
            "SELECT o.lease_epoch FROM series_uses u JOIN series_uses o ON o.series = u.series
              WHERE u.lease_epoch = ?1 AND o.lease_epoch <> ?1",
        )?
        .query_map([epoch_i64(epoch)], |row| row.get(0))?
        .collect()
    });
    others.map_or(true, |others| {
        others.into_iter().any(|other| {
            executor.is_active(LeaseEpoch::new(u64::try_from(other).unwrap_or_default()))
        })
    })
}

fn gone(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Tells the hub what an ended attempt's series has left. Nothing is said of a series that never
/// had anything.
pub(crate) async fn say_what_is_left(ctx: &Context, ids: AttemptIds) {
    let Ok(Some(series)) = of_epoch(&ctx.store, ids.epoch) else {
        return;
    };
    if series.id == ids.epoch && series.emptied && gone(&series.temp) {
        return;
    }
    let dirs = [series.path.clone(), series.temp.clone()];
    let bytes = detached(move || Ok(cleanup::kept::size_of(&dirs, || false)))
        .await
        .ok()
        .flatten()
        .unwrap_or(0);
    let counted = ctx.store.with_conn(|conn| {
        conn.execute(
            "UPDATE series SET bytes = ?1, measured_at_ms = ?2 WHERE id = ?3",
            params![
                i64::try_from(bytes).unwrap_or(i64::MAX),
                now_ms(),
                epoch_i64(series.id)
            ],
        )
    });
    if let Err(e) = counted {
        tracing::error!(error = %e, "cannot record the size of a directory");
    }
    ctx.hub.storage_due.notify_one();
    let event = KnownEvent::SeriesDirectory(SeriesDirectoryEvent {
        job: ids.job,
        attempt: ids.attempt,
        lease_epoch: ids.epoch,
        path: series.path.to_string_lossy().into_owned(),
        bytes,
        remove_after: remove_after(ctx, ids.epoch),
    });
    ctx.events.push(event.into()).await;
}

/// When the directories go at the earliest, if `epoch` was the last to use them.
fn remove_after(ctx: &Context, epoch: LeaseEpoch) -> Option<Timestamp> {
    let keep = cleanup::days(ctx.config.node.keep_series_days)?;
    let ended = ctx.store.with_conn(|conn| {
        conn.query_row(
            "SELECT ended_at_ms FROM launches WHERE lease_epoch = ?1",
            [epoch_i64(epoch)],
            |row| row.get::<_, Option<i64>>(0),
        )
    });
    Timestamp::from_unix_millis(ended.ok().flatten()?.saturating_add(keep)).ok()
}

/// Whether a process of the attempt ever started: from then on what is there may be its work.
const STARTED: &str =
    "l.accepted_at_ms IS NOT NULL AND coalesce(l.process_end, '') <> 'not_started'";

/// Takes back what [`open`] did for an attempt whose process never started. A series made for it
/// goes, since nobody ever worked there; of an earlier one only the attempt's empty directory.
pub(crate) async fn discard_unused(ctx: &Context, executor: &Executor, epoch: LeaseEpoch) {
    let series = match of_epoch(&ctx.store, epoch) {
        Ok(Some(series)) => series,
        Ok(None) => return,
        Err(e) => {
            tracing::error!(error = %e, "cannot read the recorded directories");
            return;
        }
    };
    let _using = ctx.worktrees.dirs.lock(&series.path).await;
    // The hub may have sent the attempt again after a restart of the node.
    if executor.is_active(epoch) {
        return;
    }
    let used: Result<(bool, bool), DbError> = ctx.store.with_conn(|conn| {
        conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM launches l WHERE l.lease_epoch = ?1 AND {STARTED}),
                        EXISTS (SELECT 1 FROM series_uses u WHERE u.series = ?2 AND u.lease_epoch <> ?1)"
            ),
            [epoch_i64(epoch), epoch_i64(series.id)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    });
    let (started, others) = match used {
        Ok(used) => used,
        Err(e) => {
            tracing::error!(error = %e, "cannot read who used a directory");
            return;
        }
    };
    if started {
        return;
    }
    tidy(ctx, executor, epoch);
    let forget = if others {
        "DELETE FROM series_uses WHERE lease_epoch = ?1"
    } else {
        if !worktree::root_is_there(&series.path) {
            return;
        }
        for dir in [&series.path, &series.temp] {
            if let Err(e) = remove_tree(dir, DISCARD_PATIENCE).await {
                tracing::warn!(error = %e, path = %dir.display(), "an unused directory cannot be removed yet");
                return;
            }
        }
        "DELETE FROM series WHERE id = (SELECT series FROM series_uses WHERE lease_epoch = ?1)"
    };
    let forgotten = ctx
        .store
        .with_conn(|conn| conn.execute(forget, [epoch_i64(epoch)]));
    if let Err(e) = forgotten {
        tracing::error!(error = %e, "cannot forget an unused directory");
    }
}

/// The attempts that got a place and whose process never started: a crash can leave them.
pub(crate) fn unused(store: &Store) -> Result<Vec<LeaseEpoch>, DbError> {
    store.with_conn(|conn| {
        conn.prepare(&format!(
            "SELECT u.lease_epoch FROM series_uses u
              WHERE NOT EXISTS (SELECT 1 FROM launches l WHERE l.lease_epoch = u.lease_epoch AND {STARTED})"
        ))?
        .query_map([], |row| {
            Ok(LeaseEpoch::new(
                u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default(),
            ))
        })?
        .collect()
    })
}

/// Whether `path` (resolved) lies in one of the attempt's places.
pub(crate) fn holds(places: Option<&Places>, path: &Path) -> bool {
    places.is_some_and(|places| {
        [&places.root, &places.temp]
            .into_iter()
            .any(|dir| paths::resolve(dir).is_ok_and(|dir| paths::is_within(path, &dir)))
    })
}

/// What an agent is told of its place.
pub(crate) fn instructions(places: &Places) -> String {
    format!(
        "\n\n---\nPut everything you make besides changes to the code into `{}` (also in the variable `QARIG_OUT`): \
         screenshots, logs, scripts, packages, unpacked files. What you change in the machine's settings, change back \
         when you are done, and name in your report what you could not change back.\n",
        places.out.display()
    )
}
