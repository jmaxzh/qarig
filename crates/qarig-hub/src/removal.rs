//! What jobs left on the nodes: whether a node may remove a directory, and the removal of one a
//! person names.

use std::collections::{BTreeSet, HashSet};

use qarig_protocol::api::{NodeActionResponse, StorageView};
use qarig_protocol::domain::WorkspaceSpec;
use qarig_protocol::ids::JobId;
use qarig_protocol::node::{
    AskRemoval, HubFrame, RemovalAnswer, RemovalVerdict, RemoveDirectory, StorageReport, UsedBy,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::{Core, Fail, NodeLive};
use crate::store;
use crate::util::{i64_of, now_ms, u64_of};
use crate::views;

/// Answers `ask_removal`. Whatever cannot be told is not `free`.
pub(crate) fn answer(
    conn: &Connection,
    node: &str,
    ask: &AskRemoval,
) -> Result<RemovalAnswer, Fail> {
    let say = |verdict: RemovalVerdict, job: Option<u64>, directories: Vec<String>| {
        Ok(RemovalAnswer {
            question: ask.question,
            verdict,
            job: job.map(JobId::new),
            ended_ms_ago: None,
            directories,
        })
    };
    // Jobs dispatched since the backup are missing here, also those that wait.
    if !store::reconcile_pending(conn)?.is_empty() {
        return say(RemovalVerdict::Later, None, Vec::new());
    }
    let mut series = HashSet::new();
    let mut finished = None;
    let mut unknown = None;
    for used in &ask.attempts {
        match series_of(conn, node, used)? {
            Some((id, at)) => {
                series.insert(id);
                finished = finished.max(at);
            }
            None => unknown = unknown.or(Some(used.job.get())),
        }
    }
    let mut directories = BTreeSet::new();
    let mut stmt = conn.prepare(
        "SELECT id, coalesce(series, id), workspace_json, target_node FROM jobs
          WHERE state <> 'finished' ORDER BY id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (id, of): (i64, i64) = (row.get(0)?, row.get(1)?);
        if series.contains(&u64_of(of)) {
            return say(RemovalVerdict::Needed, Some(u64_of(id)), Vec::new());
        }
        let target: Option<String> = row.get(3)?;
        if target.is_some_and(|target| target != node) {
            continue;
        }
        if let WorkspaceSpec::Directory { path } = serde_json::from_str(&row.get::<_, String>(2)?)?
        {
            directories.insert(path);
        }
    }
    let verdict = if unknown.is_some() {
        RemovalVerdict::Unknown
    } else {
        RemovalVerdict::Free
    };
    let mut answer = say(verdict, unknown, directories.into_iter().collect())?;
    answer.ended_ms_ago = finished.map(|at| u64_of(now_ms().saturating_sub(at)));
    Ok(answer)
}

/// The series of an attempt, if it is one this hub gave to the node, and when its job finished.
fn series_of(
    conn: &Connection,
    node: &str,
    used: &UsedBy,
) -> Result<Option<(u64, Option<i64>)>, Fail> {
    let found: Option<(i64, Option<String>, Option<i64>)> = conn
        .prepare_cached(
            "SELECT coalesce(j.series, j.id), j.job_key, j.finished_at_ms
               FROM attempts a JOIN jobs j ON j.id = a.job
              WHERE a.node = ?1 AND a.lease_epoch = ?2 AND a.job = ?3 AND a.attempt = ?4",
        )?
        .query_row(
            params![
                node,
                i64_of(used.lease_epoch.get()),
                i64_of(used.job.get()),
                used.attempt.get()
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(found
        .filter(|(_, key, _)| match (key, &used.job_key) {
            (Some(ours), Some(theirs)) => *ours == theirs.to_hex(),
            _ => true,
        })
        .map(|(series, _, at)| (u64_of(series), at)))
}

/// Takes what a node says of its disk. A directory it was just told to remove is being removed
/// also when this was sent before it heard so.
pub(crate) fn take_report(live: &mut NodeLive, mut report: StorageReport) {
    for dir in &mut report.kept {
        let told = live.storage.iter().flat_map(|before| &before.kept);
        let told = told
            .filter(|before| before.removing)
            .any(|before| before.path == dir.path);
        dir.removing |= told && dir.refused.is_none();
    }
    live.storage = Some(report);
}

/// What a node's view says of its disk.
/// `reserved`: the free bytes kept for jobs.
pub(crate) fn view(live: &NodeLive, reserved_bytes: u64) -> Option<StorageView> {
    let StorageReport {
        root,
        used_bytes,
        kept,
        more,
        ..
    } = live.storage.clone().filter(|_| live.online())?;
    Some(StorageView {
        root,
        free_bytes: live.work_disk.map(|disk| disk.free_bytes),
        low: live.work_disk.is_some_and(|disk| disk.low),
        used_bytes,
        reserved_bytes,
        kept,
        more,
    })
}

/// `POST /api/v1/nodes/{name}/remove-dir`: tells the node to remove a directory it said it keeps.
/// The node looks again before it does.
pub(crate) fn remove(core: &Core, node: &str, path: &str) -> Result<NodeActionResponse, Fail> {
    let view = |core: &Core| {
        core.read(|conn| views::node(core, conn, node))?
            .ok_or_else(|| Fail::not_found("node", node))
    };
    view(core)?;
    let changed = {
        let mut live = core.live();
        let storage = live
            .get_mut(node)
            .filter(|live| live.online())
            .and_then(|live| live.storage.as_mut())
            .ok_or_else(|| {
                Fail::invalid(
                    Some("name"),
                    format!(
                        "node `{node}` has not said what jobs left on it: it is offline, or of an earlier version"
                    ),
                )
            })?;
        let dir = storage
            .kept
            .iter_mut()
            .find(|dir| dir.path == path)
            .ok_or_else(|| {
                Fail::invalid(
                    Some("path"),
                    format!(
                        "`{path}` is not among the directories that stay on `{node}` after their time \
                         (`qarig status --nodes` lists them); the others go by themselves"
                    ),
                )
            })?;
        let changed = !dir.removing;
        dir.removing = true;
        dir.refused = None;
        changed
    };
    core.write(|_, fx| {
        fx.nodes.insert(node.to_owned());
        fx.send(
            node,
            HubFrame::RemoveDirectory(RemoveDirectory {
                path: path.to_owned(),
            }),
        );
        Ok(())
    })?;
    Ok(NodeActionResponse {
        node: view(core)?,
        changed,
    })
}

#[cfg(test)]
mod tests {
    use qarig_protocol::ids::{AttemptNo, LeaseEpoch};
    use qarig_protocol::node::JobKey;

    use super::*;
    use crate::blobs::tests::core;

    fn used(epoch: u64) -> UsedBy {
        UsedBy {
            job: JobId::new(epoch),
            attempt: AttemptNo::FIRST,
            lease_epoch: LeaseEpoch::new(epoch),
            job_key: None,
        }
    }

    fn ask(
        core: &Core,
        node: &str,
        attempts: Vec<UsedBy>,
    ) -> (RemovalVerdict, Option<u64>, Vec<String>) {
        let ask = AskRemoval {
            question: 7,
            attempts,
        };
        let answer = core
            .read(|conn| answer(conn, node, &ask))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(answer.question, 7);
        (
            answer.verdict,
            answer.job.map(JobId::get),
            answer.directories,
        )
    }

    fn sql(core: &Core, sql: &str) {
        core.write(|tx, _| Ok(tx.execute_batch(sql)?))
            .unwrap_or_else(|e| panic!("{e}"));
    }

    /// Jobs 1 to 9 ended on node `n`; whatever waits for one of them, however long, keeps it.
    #[test]
    fn a_directory_is_free_only_when_every_job_is_known_and_none_goes_on()
    -> Result<(), Box<dyn std::error::Error>> {
        let (core, _dir) = core()?;
        let free = (RemovalVerdict::Free, None, Vec::new());
        assert_eq!(ask(&core, "n", vec![used(1), used(2)]), free);
        // Another node's, another attempt, another job with the number.
        assert_eq!(ask(&core, "m", vec![used(1)]).0, RemovalVerdict::Unknown);
        assert_eq!(
            ask(&core, "n", vec![used(1), used(50)]),
            (RemovalVerdict::Unknown, Some(50), Vec::new())
        );
        let mut other = used(1);
        other.job = JobId::new(2);
        assert_eq!(ask(&core, "n", vec![other]).0, RemovalVerdict::Unknown);
        let key = JobKey::random();
        sql(
            &core,
            &format!("UPDATE jobs SET job_key = '{}' WHERE id = 3", key.to_hex()),
        );
        let mut keyed = used(3);
        keyed.job_key = Some(key);
        assert_eq!(ask(&core, "n", vec![keyed.clone()]), free);
        keyed.job_key = Some(JobKey::random());
        assert_eq!(ask(&core, "n", vec![keyed]).0, RemovalVerdict::Unknown);

        // Job 5 went on from 4, and 6 from 5. Queued since long ago.
        sql(
            &core,
            "UPDATE jobs SET series = 4, workspace_json = '{\"kind\":\"directory\",\"path\":\"/w\"}'
              WHERE id IN (4, 5, 6);
             UPDATE jobs SET state = 'queued', outcome = NULL, finished_at_ms = NULL WHERE id = 6;",
        );
        assert_eq!(
            ask(&core, "n", vec![used(4)]),
            (RemovalVerdict::Needed, Some(6), Vec::new())
        );
        // Needed says more than unknown: a person cannot overrule it.
        assert_eq!(
            ask(&core, "n", vec![used(50), used(4)]).0,
            RemovalVerdict::Needed
        );
        assert_eq!(
            ask(&core, "n", vec![used(1)]),
            (RemovalVerdict::Free, None, vec!["/w".to_owned()])
        );
        Ok(())
    }

    /// The node compares the paths: it knows what they lead to.
    #[test]
    fn the_directories_waiting_jobs_name_come_along() -> Result<(), Box<dyn std::error::Error>> {
        let (core, _dir) = core()?;
        sql(
            &core,
            r#"UPDATE jobs SET workspace_json = '{"kind":"directory","path":"/w/' || id || '"}';
               UPDATE jobs SET state = 'queued', outcome = NULL, finished_at_ms = NULL WHERE id > 6;
               INSERT INTO nodes (name, created_at_ms) VALUES ('m', 1);
               UPDATE jobs SET target_node = 'n' WHERE id = 7;
               UPDATE jobs SET target_node = 'm' WHERE id = 8;"#,
        );
        assert_eq!(
            ask(&core, "n", vec![used(1)]),
            (
                RemovalVerdict::Free,
                None,
                vec!["/w/7".to_owned(), "/w/9".to_owned()]
            )
        );
        Ok(())
    }

    /// A restored database does not know the jobs dispatched since the backup.
    #[test]
    fn nothing_is_free_while_the_hub_finds_out_what_it_lost()
    -> Result<(), Box<dyn std::error::Error>> {
        let (core, _dir) = core()?;
        core.write(|tx, _| store::add_reconcile_pending(tx, "n", 1, &[], 5).map(|_| ()))?;
        assert_eq!(ask(&core, "n", vec![used(1)]).0, RemovalVerdict::Later);
        Ok(())
    }

    /// The node's clock may have been wrong when a job ended; the last one counts.
    #[test]
    fn the_answer_says_how_long_ago_the_last_job_finished() -> Result<(), Box<dyn std::error::Error>>
    {
        let (core, _dir) = core()?;
        sql(
            &core,
            &format!(
                "UPDATE jobs SET finished_at_ms = {} - id * 100000",
                now_ms()
            ),
        );
        let ask = AskRemoval {
            question: 1,
            attempts: vec![used(9), used(2)],
        };
        let ago = core.read(|conn| answer(conn, "n", &ask))?.ended_ms_ago;
        assert!(
            ago.is_some_and(|ago| (200_000..300_000).contains(&ago)),
            "{ago:?}"
        );
        Ok(())
    }
}
