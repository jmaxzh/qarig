//! What jobs left and why it stays: for the hub, which shows it (`NodeView.storage`), for `qarig doctor`,
//! and the removal of what a person names.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qarig_protocol::ids::{JobId, LeaseEpoch};
use qarig_protocol::node::limits::{
    MAX_KEPT_DIRECTORIES, MAX_KEPT_REASON_BYTES, MAX_LISTED_DIRECTORIES, MAX_PATH_BYTES,
};
use qarig_protocol::node::{JobDirectory, KeptDirectory, RepoSize, StorageReport};
use qarig_protocol::steps::truncate_text;
use rusqlite::{Connection, params};

use super::{LastUse, Visit};
use crate::NodeError;
use crate::context::Context;
use crate::db::{self, DbError};
use crate::executor::Executor;
use crate::inspect;
use crate::series;
use crate::store::{epoch_i64, now_ms};
use crate::worktree::{self, detached};

/// How many of the directories with a repository say how large the next one gets.
const SIZES_PER_REPO: u32 = 10;

/// What of a directory a person named became.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Asked {
    removing: bool,
    refused: Option<String>,
}

/// Every directory that stays although it is old enough, the largest first.
fn kept(conn: &Connection) -> rusqlite::Result<Vec<KeptDirectory>> {
    conn.prepare(
        "SELECT path, job, reason, bytes FROM (
             SELECT w.path, coalesce(l.job, 0) AS job, w.kept_reason AS reason, w.bytes
               FROM worktrees w LEFT JOIN launches l ON l.lease_epoch = w.lease_epoch
             UNION ALL
             SELECT path, job, kept_reason, bytes FROM series WHERE removed_at_ms IS NULL
             UNION ALL
             SELECT path, job, kept_reason, NULL FROM job_dirs WHERE removed_at_ms IS NULL)
          WHERE reason IS NOT NULL ORDER BY coalesce(bytes, 0) DESC, path",
    )?
    .query_map([], |row| {
        Ok(KeptDirectory {
            path: row.get(0)?,
            job: JobId::new(u64::try_from(row.get::<_, i64>(1)?).unwrap_or_default()),
            reason: row.get(2)?,
            bytes: row
                .get::<_, Option<i64>>(3)?
                .and_then(|bytes| u64::try_from(bytes).ok()),
            removing: false,
            refused: None,
        })
    })?
    .collect()
}

/// The directories the node program kept at its latest look, with the reasons, read from
/// `node.db` in the node's data directory `node_dir`. The database is only read, also while
/// the node program runs; without one, or with one of an earlier version, the list is
/// empty.
pub fn kept_directories(node_dir: &Path) -> Result<Vec<KeptDirectory>, NodeError> {
    let read = || -> Result<Vec<KeptDirectory>, DbError> {
        match inspect::open(node_dir)? {
            Some(conn) if db::schema_version(&conn)? >= 7 => Ok(kept(&conn)?),
            _ => Ok(Vec::new()),
        }
    };
    Ok(read()?)
}

fn cut(text: &str) -> String {
    truncate_text(text, MAX_KEPT_REASON_BYTES).0.to_owned()
}

/// What the hub is told. `None` when it cannot be read.
pub(crate) fn report(ctx: &Context) -> Option<StorageReport> {
    let read = ctx.store.with_conn(|conn| {
        let used: i64 = conn.query_row(
            "SELECT (SELECT coalesce(sum(bytes), 0) FROM worktrees)
                  + (SELECT coalesce(sum(bytes), 0) FROM series WHERE removed_at_ms IS NULL)",
            [],
            |row| row.get(0),
        )?;
        Ok((used, kept(conn)?, repo_sizes(conn)?, directories(conn)?))
    });
    let (used, mut kept, repos, directories) = match read {
        Ok(read) => read,
        Err(e) => {
            tracing::error!(error = %e, "cannot read what jobs left");
            return None;
        }
    };
    let asked = ctx.hub.asked();
    // What a person asked for comes first: they wait for it.
    kept.sort_by_key(|dir| !asked.contains_key(&dir.path));
    let more = kept.len().saturating_sub(MAX_KEPT_DIRECTORIES);
    kept.truncate(MAX_KEPT_DIRECTORIES);
    for dir in &mut kept {
        if let Some(asked) = asked.get(&dir.path) {
            dir.removing = asked.removing;
            dir.refused.clone_from(&asked.refused);
        }
        // The path stays whole: a person names it.
        dir.reason = cut(&dir.reason);
        dir.refused = dir.refused.as_deref().map(cut);
    }
    kept.retain(|dir| dir.path.len() <= MAX_PATH_BYTES);
    Some(StorageReport {
        root: ctx.worktrees.root.to_string_lossy().into_owned(),
        used_bytes: u64::try_from(used).unwrap_or_default(),
        kept,
        more: u32::try_from(more).unwrap_or(u32::MAX),
        repos,
        directories,
    })
}

/// The largest directory with each repository among those measured last. Many jobs only read code, so
/// that an average would say too little for one that installs and builds.
fn repo_sizes(conn: &Connection) -> rusqlite::Result<Vec<RepoSize>> {
    let rows: Vec<(String, i64)> = conn
        .prepare("SELECT repo, max(bytes) FROM directory_sizes GROUP BY repo ORDER BY max(measured_at_ms) DESC")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(repo, bytes)| {
            Some(RepoSize {
                name: repo.parse().ok()?,
                bytes: u64::try_from(bytes).ok()?,
            })
        })
        .take(MAX_LISTED_DIRECTORIES)
        .collect())
}

/// The worktrees that are there, each with the attempt that worked in it last.
fn directories(conn: &Connection) -> rusqlite::Result<Vec<JobDirectory>> {
    type Tree = (PathBuf, Option<i64>, Option<i64>);
    let trees: Vec<Tree> = conn
        .prepare("SELECT path, bytes, measured_at_ms FROM worktrees WHERE state = 'ready'")?
        .query_map([], |row| {
            Ok((
                PathBuf::from(row.get::<_, String>(0)?),
                row.get(1)?,
                row.get(2)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    // What the hub of an earlier registration gave the node is not the hub's of now.
    let launches: Vec<(i64, PathBuf, Option<i64>)> = conn
        .prepare(
            "SELECT lease_epoch, working_dir, ended_at_ms FROM launches
              WHERE accepted_at_ms IS NOT NULL AND working_dir IS NOT NULL AND foreign_attempt = 0
              ORDER BY lease_epoch DESC",
        )?
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                PathBuf::from(row.get::<_, String>(1)?),
                row.get(2)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut found: Vec<(i64, JobDirectory)> = trees
        .into_iter()
        .filter_map(|(path, bytes, measured)| {
            let (epoch, _, ended) = launches
                .iter()
                .find(|(_, dir, _)| qarig_platform::paths::is_within(dir, &path))?;
            // Counted before it worked there says nothing of what it left.
            let counted = ended.zip(measured).is_some_and(|(ended, at)| at >= ended);
            let directory = JobDirectory {
                lease_epoch: LeaseEpoch::new(u64::try_from(*epoch).ok()?),
                bytes: bytes
                    .filter(|_| counted)
                    .and_then(|bytes| u64::try_from(bytes).ok()),
            };
            Some((*epoch, directory))
        })
        .collect();
    found.sort_by_key(|(epoch, _)| std::cmp::Reverse(*epoch));
    found.truncate(MAX_LISTED_DIRECTORIES);
    Ok(found.into_iter().map(|(_, directory)| directory).collect())
}

/// Notes how much the worktree of `epoch` takes with what its series has beside it, for the next directory
/// with the same repository.
fn note_size(conn: &Connection, epoch: LeaseEpoch) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO directory_sizes (worktree, repo, bytes, measured_at_ms)
         SELECT w.lease_epoch, w.repo,
                w.bytes + coalesce((SELECT s.bytes FROM series s WHERE s.id = w.lease_epoch AND s.removed_at_ms IS NULL), 0),
                w.measured_at_ms
           FROM worktrees w WHERE w.lease_epoch = ?1 AND w.bytes IS NOT NULL AND w.measured_at_ms IS NOT NULL
         ON CONFLICT (worktree) DO UPDATE SET bytes = excluded.bytes, measured_at_ms = excluded.measured_at_ms",
        [epoch_i64(epoch)],
    )?;
    conn.execute(
        "DELETE FROM directory_sizes WHERE worktree IN
             (SELECT worktree FROM (SELECT worktree, row_number() OVER
                  (PARTITION BY repo ORDER BY measured_at_ms DESC, worktree DESC) AS place FROM directory_sizes)
               WHERE place > ?1)",
        [SIZES_PER_REPO],
    )?;
    Ok(())
}

/// Removes, in the background, the directory at `path` that a person named. Only one that is
/// recorded; what became of it is in the next report.
pub(crate) fn remove_named(ctx: &Arc<Context>, executor: &Arc<Executor>, path: &str) {
    let working = Asked {
        removing: true,
        refused: None,
    };
    {
        let mut asked = ctx.hub.asked();
        if asked.get(path) == Some(&working) {
            return;
        }
        asked.insert(path.to_owned(), working);
    }
    ctx.hub.storage_due.notify_one();
    let (ctx, inner) = (Arc::clone(ctx), Arc::clone(executor));
    let path = path.to_owned();
    executor.spawn(async move {
        visit(&ctx, &inner, Path::new(&path)).await;
        let left = ctx.store.with_conn(kept).unwrap_or_default();
        {
            let mut asked = ctx.hub.asked();
            match left.into_iter().find(|dir| dir.path == path) {
                Some(dir) => {
                    asked.insert(
                        path,
                        Asked {
                            removing: false,
                            refused: Some(dir.reason),
                        },
                    );
                }
                None => {
                    asked.remove(&path);
                }
            }
        }
        ctx.hub.storage_due.notify_one();
    });
}

async fn visit(ctx: &Context, executor: &Executor, path: &Path) {
    for row in worktree::all(&ctx.store).unwrap_or_default() {
        if row.path == path {
            return super::clean_worktree(ctx, executor, &row, Visit::Named).await;
        }
    }
    for row in series::all(&ctx.store).unwrap_or_default() {
        if row.path == path {
            return super::series_dirs::clean(ctx, executor, &row, Visit::Named).await;
        }
    }
    for row in super::job_dirs(ctx).unwrap_or_default() {
        if row.path == path {
            return super::clean_job_dir(ctx, executor, &row, Visit::Named).await;
        }
    }
}

/// Counts the bytes in the directories that were used since they were counted last, one after the
/// other while no job is there: reading a large tree slows a job down.
pub(super) async fn measure(ctx: &Context, executor: &Arc<Executor>) {
    let due = match due(ctx) {
        Ok(due) => due,
        Err(e) => {
            tracing::error!(error = %e, "cannot read what is to be measured");
            return;
        }
    };
    for (table, key, epoch, dirs) in due {
        let watched = Arc::clone(executor);
        let sized = detached(move || Ok(size_of(&dirs, || watched.is_busy()))).await;
        // A job came.
        let Ok(Some(bytes)) = sized else {
            return;
        };
        let noted = ctx.store.with_conn(|conn| {
            conn.execute(
                &format!("UPDATE {table} SET bytes = ?1, measured_at_ms = ?2 WHERE {key} = ?3"),
                params![
                    i64::try_from(bytes).unwrap_or(i64::MAX),
                    now_ms(),
                    epoch_i64(epoch)
                ],
            )?;
            // A series has the epoch of the worktree it goes with.
            note_size(conn, epoch)
        });
        if let Err(e) = noted {
            tracing::error!(error = %e, "cannot record the size of a directory");
        }
    }
}

type Due = (&'static str, &'static str, LeaseEpoch, Vec<PathBuf>);

fn due(ctx: &Context) -> Result<Vec<Due>, DbError> {
    let mut due = Vec::new();
    let measured = |sql: &str, epoch: LeaseEpoch| -> Result<Option<i64>, DbError> {
        ctx.store
            .with_conn(|conn| conn.query_row(sql, [epoch_i64(epoch)], |row| row.get(0)))
    };
    for row in worktree::all(&ctx.store)? {
        let at = measured(
            "SELECT measured_at_ms FROM worktrees WHERE lease_epoch = ?1",
            row.epoch,
        )?;
        if stale(at, super::last_use(ctx, &[&row.path], &[])?) {
            due.push(("worktrees", "lease_epoch", row.epoch, vec![row.path]));
        }
    }
    for row in series::all(&ctx.store)? {
        let at = measured("SELECT measured_at_ms FROM series WHERE id = ?1", row.id)?;
        let members = series::members(&ctx.store, row.id)?;
        if stale(at, super::last_use(ctx, &[&row.path, &row.temp], &members)?) {
            due.push(("series", "id", row.id, vec![row.path, row.temp]));
        }
    }
    Ok(due)
}

fn stale(measured_at: Option<i64>, last: LastUse) -> bool {
    match last {
        LastUse::Ended(at) => measured_at.is_none_or(|measured| measured < at),
        // Somebody works there, or may.
        LastUse::InUse => false,
        LastUse::Uncertain | LastUse::Unknown => measured_at.is_none(),
    }
}

/// The bytes of the files below the directories, without following links; `None` once `stop` says so.
/// What cannot be read does not count.
pub(crate) fn size_of(dirs: &[PathBuf], stop: impl Fn() -> bool) -> Option<u64> {
    let mut pending = dirs.to_vec();
    let mut bytes = 0u64;
    while let Some(dir) = pending.pop() {
        if stop() {
            return None;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => {
                    bytes = bytes.saturating_add(entry.metadata().map_or(0, |meta| meta.len()));
                }
                _ => {}
            }
        }
    }
    Some(bytes)
}
