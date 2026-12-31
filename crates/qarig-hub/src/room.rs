//! Room on the disks jobs work on (ADR 0045): how much the new directory of a job takes, what of the
//! free space is kept for jobs that were started before, and who is told when a disk runs full.
//!
//! What a job needs is kept from the moment it is given to a node until nothing of its series is left to
//! run: its setup, the agent that repairs it and the job itself are one claim. How much of it has been
//! written already is not known while it runs, so all of it counts: too much is kept, never too little.

use std::collections::HashMap;

use qarig_protocol::api::{AttentionKind, EarlierDirectory};
use qarig_protocol::domain::{Requirements, WorkspaceSpec};
use qarig_protocol::ids::{JobId, NodeName};
use qarig_protocol::node::StorageReport;
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::{Core, Effects, Fail};
use crate::store;
use crate::util::{i64_of, u64_of};

/// How long a job is not mentioned again whose disk is nearly full.
const REMIND_MS: i64 = 30 * 60 * 1000;

/// The room kept for a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Claim {
    /// A job of it that has not finished.
    pub job: u64,
    pub bytes: u64,
}

/// The bytes a new directory with `repo` takes: what the job says, else the largest of those the node
/// measured last and a fifth more, else `unknown`.
pub(crate) fn needed(
    asked_gib: Option<u32>,
    repo: &str,
    sizes: &HashMap<String, u64>,
    unknown: u64,
) -> u64 {
    match (asked_gib, sizes.get(repo)) {
        (Some(gib), _) => u64::from(gib) << 30,
        (None, Some(bytes)) => bytes.saturating_add(bytes / 5),
        (None, None) => unknown,
    }
}

/// The sizes a node reported, by repository.
pub(crate) fn sizes(storage: Option<&StorageReport>) -> HashMap<String, u64> {
    storage
        .into_iter()
        .flat_map(|storage| &storage.repos)
        .map(|repo| (repo.name.to_string(), repo.bytes))
        .collect()
}

/// A series that makes a directory, and has something left to run.
#[derive(Debug)]
pub(crate) struct Making {
    pub node: String,
    pub series: u64,
    pub job: u64,
    pub repo: String,
    pub asked_gib: Option<u32>,
}

/// Every series that was started on a node, makes a directory there and is not over. One that only goes on in a
/// directory from before claims nothing; one that makes it again does from its own first job on.
pub(crate) fn making(conn: &Connection) -> Result<Vec<Making>, Fail> {
    let mut stmt = conn.prepare_cached(
        "SELECT coalesce(j.series, j.id), j.id, j.workspace_json, j.requires_json,
                (SELECT a.node FROM attempts a JOIN jobs m ON m.id = a.job
                  WHERE m.series = coalesce(j.series, j.id) AND m.id >= coalesce(j.again_from, 0)
                    AND (a.node_started_at_ms IS NOT NULL OR a.phase IN ('assigned', 'launching', 'running', 'stopping'))
                  ORDER BY a.lease_epoch DESC LIMIT 1)
           FROM jobs j WHERE j.state <> 'finished' AND (j.continues_job IS NULL OR j.again_from IS NOT NULL) ORDER BY j.id",
    )?;
    let mut rows = stmt.query([])?;
    let mut found: Vec<Making> = Vec::new();
    while let Some(row) = rows.next()? {
        let Some(node) = row.get::<_, Option<String>>(4)? else {
            continue;
        };
        let Ok(WorkspaceSpec::GitWorktree { repo, .. }) =
            serde_json::from_str(&row.get::<_, String>(2)?)
        else {
            continue;
        };
        let series = u64_of(row.get(0)?);
        // A setup says nothing of the room; the job it is for does.
        let asked_gib = serde_json::from_str::<Requirements>(&row.get::<_, String>(3)?)
            .ok()
            .and_then(|requires| requires.room_gib);
        if let Some(known) = found.iter_mut().find(|known| known.series == series) {
            known.asked_gib = known.asked_gib.or(asked_gib);
            continue;
        }
        found.push(Making {
            node,
            series,
            job: u64_of(row.get(1)?),
            repo: repo.to_string(),
            asked_gib,
        });
    }
    Ok(found)
}

/// The free bytes of `node` that are kept.
pub(crate) fn kept(
    core: &Core,
    conn: &Connection,
    node: &str,
    storage: Option<&StorageReport>,
) -> Result<u64, Fail> {
    let sizes = sizes(storage);
    let of = |making: &Making| {
        needed(
            making.asked_gib,
            &making.repo,
            &sizes,
            core.config.hub.room_bytes,
        )
    };
    Ok(making(conn)?
        .iter()
        .filter(|making| making.node == node)
        .map(of)
        .fold(0, u64::saturating_add))
}

/// Records how large the directories are that jobs left, as `node` says.
pub(crate) fn take_sizes(
    conn: &Connection,
    fx: &mut Effects,
    node: &str,
    storage: &StorageReport,
) -> Result<(), Fail> {
    let mut stmt = conn.prepare_cached(
        "UPDATE attempts SET directory_bytes = ?3
          WHERE node = ?1 AND lease_epoch = ?2 AND directory_bytes IS NOT ?3 RETURNING job",
    )?;
    for directory in &storage.directories {
        let Some(bytes) = directory.bytes else {
            continue;
        };
        let job: Option<i64> = stmt
            .query_row(
                params![node, i64_of(directory.lease_epoch.get()), i64_of(bytes)],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(job) = job {
            fx.job(u64_of(job));
        }
    }
    Ok(())
}

/// The latest finished job of `task` whose directory with `repo` is still there, so that going on
/// from it would need no new one.
pub(crate) fn earlier(
    core: &Core,
    conn: &Connection,
    task: &str,
    repo: &str,
    node: Option<&str>,
) -> Result<Option<EarlierDirectory>, Fail> {
    let mut there: Vec<(String, u64, Option<u64>)> = Vec::new();
    for (name, live) in core.live().iter().filter(|(_, live)| live.online()) {
        if node.is_some_and(|wanted| wanted != name) {
            continue;
        }
        let directories = live.storage.iter().flat_map(|storage| &storage.directories);
        there.extend(directories.map(|d| (name.clone(), d.lease_epoch.get(), d.bytes)));
    }
    there.sort_by_key(|(_, epoch, _)| std::cmp::Reverse(*epoch));
    // A setup and the agent that repairs it are of the job they are for: that is the one to go on from.
    let mut stmt = conn.prepare_cached(
        "SELECT o.id, o.workspace_json
           FROM attempts a JOIN jobs j ON j.id = a.job
           JOIN jobs o ON o.id = coalesce(j.repair_of,
                (SELECT max(coalesce(f.repair_of, f.id)) FROM jobs f WHERE f.setup_job = j.id), j.id)
          WHERE a.node = ?1 AND a.lease_epoch = ?2 AND o.task = ?3 AND o.state = 'finished'",
    )?;
    for (node, epoch, bytes) in there {
        let found: Option<(i64, String)> = stmt
            .query_row(params![node, i64_of(epoch), task], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((job, workspace)) = found else {
            continue;
        };
        if matches!(serde_json::from_str(&workspace), Ok(WorkspaceSpec::GitWorktree { repo: of, .. }) if of.as_str() == repo)
        {
            return Ok(Some(EarlierDirectory {
                job: JobId::new(u64_of(job)),
                node: NodeName::new(node),
                bytes,
            }));
        }
    }
    Ok(None)
}

/// The disk of `node` has just become nearly full: whoever waits for a job that runs there is told, each
/// once in a while.
pub(crate) fn note_low(
    conn: &Connection,
    fx: &mut Effects,
    node: &str,
    now: i64,
) -> Result<(), Fail> {
    let mut jobs = Vec::new();
    for attempt in store::live_attempts(conn, node)? {
        // Whoever dispatched a job with a setup waits for that job.
        jobs.extend(crate::setup::waiting_on(conn, attempt.job)?);
        jobs.extend(store::job(conn, attempt.job)?.and_then(|job| job.repair_of));
        jobs.push(attempt.job);
    }
    for job in jobs {
        let noted: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM job_attention WHERE job = ?1 AND kind = 'disk_low' AND at_ms > ?2)",
            params![i64_of(job), now - REMIND_MS],
            |r| r.get(0),
        )?;
        if !noted {
            crate::messages::note_attention(conn, fx, job, AttentionKind::DiskLow, now)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_job_says_comes_before_what_was_measured() {
        let sizes = HashMap::from([("app".to_owned(), 10 << 30)]);
        assert_eq!(needed(None, "app", &sizes, 7), 12 << 30);
        assert_eq!(needed(Some(3), "app", &sizes, 7), 3 << 30);
        assert_eq!(needed(Some(0), "app", &sizes, 7), 0);
        assert_eq!(needed(None, "other", &sizes, 7), 7);
    }
}
