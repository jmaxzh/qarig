//! Going on from a job whose directory was removed for its age (ADR 0046): the node makes it again
//! where it was. What it is made with is decided here, since only the hub knows it: the version the
//! job tested, the files that came along, and that every step of its setup has to run again.

use qarig_protocol::domain::{JobFile, LocalCode, MAX_JOB_FILES};
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::{Core, Fail};
use crate::files;
use crate::sched::path_within;
use crate::store;
use crate::util::{i64_of, u64_of};

/// Nothing is removed before a day has passed since the last job in it. A directory that is not
/// listed although its job ended later than this is one the node has not told of yet.
const REPORTED_AFTER_MS: i64 = 60 * 60 * 1000;

/// Whether the directory `attempt` of `job` worked in is gone, as far as its node has said. When
/// that is not known the node looks, and refuses the job when nothing is there.
pub(crate) fn is_gone(
    core: &Core,
    conn: &Connection,
    job: u64,
    attempt: u32,
    now: i64,
) -> Result<bool, Fail> {
    let place: Option<(String, Option<String>, Option<i64>)> = conn
        .query_row(
            "SELECT a.node, a.working_directory, j.finished_at_ms
               FROM attempts a JOIN jobs j ON j.id = a.job WHERE a.job = ?1 AND a.attempt = ?2",
            params![i64_of(job), attempt],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((node, Some(dir), Some(finished))) = place else {
        return Ok(false);
    };
    if now.saturating_sub(finished) < REPORTED_AFTER_MS {
        return Ok(false);
    }
    let listed: Option<Vec<u64>> = core.live().get(&node).and_then(|live| {
        let directories = &live.storage.as_ref()?.directories;
        // A longer list was cut.
        (directories.len() < qarig_protocol::node::limits::MAX_LISTED_DIRECTORIES)
            .then(|| directories.iter().map(|d| d.lease_epoch.get()).collect())
    });
    let Some(listed) = listed else {
        return Ok(false);
    };
    let mut used = conn.prepare_cached(
        "SELECT working_directory FROM attempts WHERE node = ?1 AND lease_epoch = ?2",
    )?;
    for epoch in listed {
        let other: Option<String> = used
            .query_row(params![node, i64_of(epoch)], |r| r.get(0))
            .optional()?
            .flatten();
        let Some(other) = other else {
            // Which directory that is cannot be told: it may be this one.
            return Ok(false);
        };
        if path_within(&other, &dir, true) || path_within(&dir, &other, true) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The version a directory is made again with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tested {
    /// A commit the repository's remote has.
    Commit(String),
    /// Code of a dispatching machine, which the hub still has.
    Local(Box<LocalCode>),
}

/// What `attempt` of `job` worked on, or why that cannot be had any more.
pub(crate) fn tested(
    conn: &Connection,
    job: u64,
    attempt: u32,
) -> Result<Result<Tested, String>, Fail> {
    const SAY: &str = "say with `ref` or `local` what to test";
    let commit: Option<String> = conn
        .query_row(
            "SELECT git_commit FROM attempts WHERE job = ?1 AND attempt = ?2",
            params![i64_of(job), attempt],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(commit) = commit else {
        return Ok(Err(format!(
            "its directory was removed for its age, and which commit was checked out there is not known: {SAY}"
        )));
    };
    // What git ignored is gone either way. What git knew is not to be missing without a word.
    let changed: Option<bool> = conn
        .query_row(
            "SELECT count > 0 OR commits > 0 OR sha256 IS NOT NULL OR problem IS NOT NULL FROM code_changes
              WHERE job = ?1 AND attempt = ?2",
            params![i64_of(job), attempt],
            |r| r.get(0),
        )
        .optional()?;
    if changed == Some(true) {
        return Ok(Err(format!(
            "its directory was removed for its age, and the code in it had been changed there: get the \
             changes with `qarig changes {job}` and send your code along with `local`, or say with `ref` \
             what to test"
        )));
    }
    let Some(local) = files::tested(conn, job, Some(&commit))? else {
        return Ok(Ok(Tested::Commit(commit)));
    };
    Ok(
        if stored(conn, &local.bundle.to_hex(), local.bundle_size)? {
            Ok(Tested::Local(Box::new(local)))
        } else {
            Err(format!(
                "its directory was removed for its age, and the code sent along with it is not kept any more: {SAY}"
            ))
        },
    )
}

/// The files that came along with `job` and those it went on from, the latest of each name, and the
/// names of those the hub does not have any more. `replaced` come along anew.
pub(crate) fn files(
    conn: &Connection,
    job: u64,
    replaced: &[JobFile],
) -> Result<(Vec<JobFile>, Vec<String>), Fail> {
    let mut found: Vec<JobFile> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut at = Some(job);
    while let Some(id) = at {
        for file in files::of_job(conn, id)? {
            let same = |name: &str| name.eq_ignore_ascii_case(&file.name);
            let known = replaced.iter().chain(&found).any(|f| same(&f.name))
                || missing.iter().any(|name| same(name));
            if known {
                continue;
            }
            if replaced.len() + found.len() < MAX_JOB_FILES
                && stored(conn, &file.sha256.to_hex(), file.size)?
            {
                found.push(file);
            } else {
                missing.push(file.name);
            }
        }
        // A job only goes on from one with a smaller number, so this ends.
        at = store::job(conn, id)?
            .and_then(|job| job.continues)
            .map(|from| from.job)
            .filter(|before| *before < id);
    }
    Ok((found, missing))
}

fn stored(conn: &Connection, sha256: &str, size: u64) -> Result<bool, Fail> {
    let there: Option<i64> = conn
        .query_row(
            "SELECT size FROM blobs WHERE sha256 = ?1 AND removed_at_ms IS NULL",
            [sha256],
            |r| r.get(0),
        )
        .optional()?;
    Ok(there.map(u64_of) == Some(size))
}

/// What the agent is told of files that are gone for good; the rest its node says.
pub(crate) fn told_of_missing(missing: &[String]) -> String {
    if missing.is_empty() {
        return String::new();
    }
    let names: Vec<String> = missing.iter().map(|name| format!("`{name}`")).collect();
    format!(
        "\n\nThese files came along earlier and are not there any more: {}.",
        names.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use qarig_protocol::ids::LeaseEpoch;
    use qarig_protocol::node::{JobDirectory, StorageReport};

    use super::*;

    const COMMIT: &str = "0123456789012345678901234567890123456789";
    const DAY: i64 = 24 * REPORTED_AFTER_MS;
    type Outcome = Result<(), Box<dyn std::error::Error>>;

    fn sql(core: &Core, sql: &str) -> Result<(), Fail> {
        core.write(|tx, _| Ok(tx.execute_batch(sql)?))
    }

    /// Only what the node has said long after the job makes a directory gone. Whatever is not known
    /// leaves it to the node to look.
    #[test]
    fn a_directory_is_gone_only_when_its_node_says_so() -> Outcome {
        let (core, _dir) = crate::blobs::tests::core()?;
        sql(
            &core,
            "UPDATE attempts SET working_directory = 'D:\\wt\\app-' || job || '-' || job;
             UPDATE attempts SET working_directory = 'd:/wt/app-1-1/web' WHERE job = 3;
             UPDATE attempts SET working_directory = NULL WHERE job = 4;",
        )?;
        let gone = |job: u64, now: i64| core.read(|conn| is_gone(&core, conn, job, 1, now));
        let says = |epochs: &[u64]| {
            let report = StorageReport {
                root: "D:\\wt".to_owned(),
                used_bytes: 0,
                kept: Vec::new(),
                more: 0,
                repos: Vec::new(),
                directories: epochs
                    .iter()
                    .map(|epoch| JobDirectory {
                        lease_epoch: LeaseEpoch::new(*epoch),
                        bytes: None,
                    })
                    .collect(),
            };
            core.live().entry("n".into()).or_default().storage = Some(report);
        };
        assert!(!gone(1, DAY)?, "the node is away");
        says(&[2]);
        assert!(gone(1, DAY)?);
        assert!(!gone(2, DAY)?);
        assert!(!gone(1, 3)?, "the report may be from before the job");
        assert!(!gone(4, DAY)?, "nobody knows where it was");
        // A later job works there, in a part of it.
        says(&[2, 3]);
        assert!(!gone(1, DAY)?);
        says(&[4]);
        assert!(!gone(1, DAY)?, "it may be that one");
        says(&(1000..1500).collect::<Vec<_>>());
        assert!(!gone(1, DAY)?, "the list was cut");
        Ok(())
    }

    /// What cannot be had any more is said: nothing is made again with less than there was.
    #[test]
    fn what_a_directory_had_is_known_or_missed() -> Outcome {
        let (core, _dir) = crate::blobs::tests::core()?;
        let (kept, lost) = ("a".repeat(64), "b".repeat(64));
        let local = |bundle: &str| {
            serde_json::json!({
                "commit": COMMIT, "requires": [], "bundle": bundle, "bundleSize": 4,
                "changes": { "base": COMMIT, "branch": null, "unpushedCommits": 0,
                             "changedFiles": [], "changedCount": 0 },
            })
        };
        // Job 2 goes on from job 1, job 3 from job 2.
        sql(
            &core,
            &format!(
                "INSERT INTO blobs (sha256, size, created_at_ms) VALUES ('{kept}', 4, 1);
                 INSERT INTO blobs (sha256, size, created_at_ms, removed_at_ms) VALUES ('{lost}', 4, 1, 2);
                 UPDATE jobs SET continues_job = id - 1, continues_attempt = 1, continues_new_session = 1
                  WHERE id IN (2, 3);
                 INSERT INTO job_files (job, position, kind, name, sha256, size)
                      VALUES (1, 0, 'file', 'a.exe', '{lost}', 4), (1, 1, 'file', 'b.js', '{kept}', 4),
                             (1, 2, 'file', 'c.js', '{lost}', 4), (2, 0, 'file', 'A.exe', '{kept}', 4);"
            ),
        )?;
        let tested = |job: u64| core.read(|conn| tested(conn, job, 1));
        let says = |job: u64, part: &str| -> Result<bool, Fail> {
            Ok(matches!(tested(job)?, Err(why) if why.contains(part)))
        };
        assert!(says(2, "which commit was checked out")?);
        sql(
            &core,
            &format!("UPDATE attempts SET git_commit = '{COMMIT}'"),
        )?;
        assert_eq!(tested(2)?, Ok(Tested::Commit(COMMIT.to_owned())));
        let sent = |bundle: &str| {
            format!(
                "UPDATE jobs SET local_json = '{}' WHERE id = 1",
                local(bundle)
            )
        };
        sql(&core, &sent(&kept))?;
        assert!(matches!(tested(3)?, Ok(Tested::Local(code)) if code.commit == COMMIT));
        sql(&core, &sent(&lost))?;
        assert!(says(3, "not kept any more")?);
        sql(
            &core,
            &format!(
                "INSERT INTO code_changes (job, attempt, sent, files_json, count, commits, settled)
                      VALUES (3, 1, '{COMMIT}', '[]', 0, 1, 1)"
            ),
        )?;
        assert!(says(3, "`qarig changes 3`")?);
        // Commits that were undone are changes too.
        sql(
            &core,
            &format!("UPDATE code_changes SET commits = 0, sha256 = '{lost}', size = 4"),
        )?;
        assert!(says(3, "`qarig changes 3`")?);

        let (found, missing) = core.read(|conn| files(conn, 3, &[]))?;
        let names: Vec<&str> = found.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(
            (names, missing),
            (vec!["A.exe", "b.js"], vec!["c.js".to_owned()])
        );
        let (none, _) = core.read(|conn| files(conn, 3, &found))?;
        assert_eq!(none, []);
        Ok(())
    }
}
