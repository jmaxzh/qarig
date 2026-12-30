//! Files a command sends back, and what a series of jobs has left on its node (ADR 0036).

use qarig_protocol::Sha256Digest;
use qarig_protocol::api::{SavedState, SavedView, SeriesView};
use qarig_protocol::domain::MAX_JOB_FILES;
use qarig_protocol::ids::JobId;
use qarig_protocol::node::SavedFilesEvent;
use qarig_protocol::node::limits::{
    MAX_EVENT_TEXT_BYTES, MAX_PATH_BYTES, MAX_SAVED_FILES, MAX_SAVED_PATH_BYTES,
};
use qarig_protocol::steps::truncate_text;
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::Fail;
use crate::util::{i64_of, ts, u64_of};

/// Refuses what no node could send back.
pub(crate) fn check(save: &[String]) -> Result<(), Fail> {
    let refuse = |why: String| Err(Fail::invalid(Some("save"), why));
    if save.len() > MAX_JOB_FILES {
        return refuse(format!(
            "a command sends back at most {MAX_JOB_FILES} files and directories: name a directory \
             for more"
        ));
    }
    match save
        .iter()
        .find(|path| path.trim().is_empty() || path.contains('\0') || path.len() > MAX_PATH_BYTES)
    {
        Some(path) => refuse(format!("`{}` is not a usable path", path.escape_debug())),
        None => Ok(()),
    }
}

/// Stores what a node took. Returns whether it is new.
pub(crate) fn store(conn: &Connection, event: &SavedFilesEvent) -> Result<bool, Fail> {
    let mut new = 0;
    for (position, file) in event
        .files
        .iter()
        .take(MAX_SAVED_FILES + MAX_JOB_FILES)
        .enumerate()
    {
        // The name of a file is only used after it was checked: here, and where it is written.
        let bad = qarig_platform::paths::relative_path_problem(&file.path);
        let blob = file.blob.as_ref().filter(|_| bad.is_none());
        let problem = match (blob, &file.problem) {
            (Some(_), _) => None,
            (None, Some(problem)) => {
                Some(truncate_text(problem, MAX_EVENT_TEXT_BYTES).0.to_owned())
            }
            (None, None) => Some(format!("its name {}", bad.unwrap_or("is missing"))),
        };
        new += conn.execute(
            "INSERT INTO saved_files (job, attempt, position, asked, path, sha256, size, problem)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT DO NOTHING",
            params![
                i64_of(event.job.get()),
                event.attempt.get(),
                i64_of(position as u64),
                file.asked,
                truncate_text(&file.path, MAX_SAVED_PATH_BYTES).0,
                blob.map(|blob| blob.sha256.to_hex()),
                blob.map(|blob| i64_of(blob.size)),
                problem
            ],
        )?;
    }
    Ok(new > 0)
}

/// What became of the files a job was to send back.
pub(crate) fn views(conn: &Connection, job: u64) -> Result<Vec<SavedView>, Fail> {
    type Facts = (Option<String>, bool, u32, bool);
    let facts: Option<Facts> = conn
        .prepare_cached(
            "SELECT j.save_json, j.state = 'finished', j.attempts,
                    a.node_started_at_ms IS NOT NULL AND coalesce(a.process_end, '') <> 'not_started'
               FROM jobs j LEFT JOIN attempts a ON a.job = j.id AND a.attempt = j.attempts
              WHERE j.id = ?1",
        )?
        .query_row([i64_of(job)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((Some(json), finished, attempt, started)) = facts else {
        return Ok(Vec::new());
    };
    let asked: Vec<String> = serde_json::from_str(&json)?;
    let mut stmt = conn.prepare_cached(
        "SELECT s.asked, s.path, s.sha256, s.size, s.problem,
                EXISTS (SELECT 1 FROM artifacts f
                         WHERE f.job = s.job AND f.attempt = s.attempt AND f.kind = 'file' AND f.sha256 = s.sha256),
                (SELECT b.removed_at_ms IS NOT NULL FROM blobs b WHERE b.sha256 = s.sha256),
                (SELECT max(u.received) FROM blob_uploads u WHERE u.sha256 = s.sha256)
           FROM saved_files s WHERE s.job = ?1 AND s.attempt = ?2 ORDER BY s.position",
    )?;
    let rows = stmt.query_map(params![i64_of(job), attempt], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, bool>(5)?,
            r.get::<_, Option<bool>>(6)?.unwrap_or(false),
            r.get::<_, Option<i64>>(7)?,
        ))
    })?;
    let mut views = Vec::new();
    for row in rows {
        let (index, path, sha256, size, problem, arrived, removed, received) = row?;
        let sha256: Option<Sha256Digest> = sha256.and_then(|hex| hex.parse().ok());
        views.push(SavedView {
            asked: usize::try_from(index)
                .ok()
                .and_then(|index| asked.get(index))
                .cloned()
                .unwrap_or_else(|| path.clone()),
            path: Some(path),
            sha256,
            size: size.map(u64_of),
            received: received.filter(|_| !arrived).map(u64_of),
            state: match (sha256, arrived, removed) {
                (None, ..) => SavedState::Failed,
                (_, true, true) => SavedState::Gone,
                (_, true, false) => SavedState::Available,
                (_, false, _) => SavedState::Pending,
            },
            problem,
        });
    }
    if !views.is_empty() {
        return Ok(views);
    }
    let never = finished && !started;
    Ok(asked
        .into_iter()
        .map(|asked| SavedView {
            asked,
            path: None,
            sha256: None,
            size: None,
            received: None,
            state: if never {
                SavedState::Failed
            } else {
                SavedState::Pending
            },
            problem: never.then(|| "the command never started".to_owned()),
        })
        .collect())
}

/// What the series of a job has left, as its node said last.
pub(crate) fn left(conn: &Connection, job: u64) -> Result<Option<SeriesView>, Fail> {
    let found: Option<(i64, String, i64, Option<i64>)> = conn
        .prepare_cached(
            "SELECT j.series, a.series_path, a.series_bytes, a.series_remove_at_ms
               FROM jobs own JOIN jobs j ON j.series = own.series
               JOIN attempts a ON a.job = j.id
              WHERE own.id = ?1 AND a.series_path IS NOT NULL
              ORDER BY a.lease_epoch DESC LIMIT 1",
        )?
        .query_row([i64_of(job)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    Ok(found
        .filter(|(_, _, bytes, _)| *bytes > 0)
        .map(|(first, path, bytes, remove_at)| SeriesView {
            first: JobId::new(u64_of(first)),
            path,
            bytes: u64_of(bytes),
            remove_after: remove_at.map(ts),
        }))
}
