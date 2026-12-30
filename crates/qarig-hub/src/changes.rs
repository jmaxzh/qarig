//! What jobs changed in the code that was sent along with them (ADR 0041), as their nodes said.

use qarig_protocol::Sha256Digest;
use qarig_protocol::api::{CodeChangesView, SavedState};
use qarig_protocol::domain::ChangedFile;
use qarig_protocol::node::CodeChangesEvent;
use qarig_protocol::node::limits::{MAX_EVENT_TEXT_BYTES, MAX_LISTED_CHANGES, MAX_PATH_BYTES};
use qarig_protocol::steps::truncate_text;
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::Fail;
use crate::store;
use crate::util::{i64_of, u32_of, u64_of};

/// Stores what a node found. Returns whether it is new.
pub(crate) fn store(conn: &Connection, event: &CodeChangesEvent) -> Result<bool, Fail> {
    if !store::is_object_id(&event.sent) {
        return Ok(false);
    }
    let files: Vec<&ChangedFile> = event
        .files
        .iter()
        .filter(|file| file.path.len() <= MAX_PATH_BYTES)
        .take(MAX_LISTED_CHANGES)
        .collect();
    let new = conn.execute(
        "INSERT INTO code_changes (job, attempt, sent, files_json, count, commits, settled, sha256, size, problem)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT DO NOTHING",
        params![
            i64_of(event.job.get()),
            event.attempt.get(),
            event.sent,
            serde_json::to_string(&files)?,
            event.count,
            event.commits,
            event.settled,
            event.blob.as_ref().map(|blob| blob.sha256.to_hex()),
            event.blob.as_ref().map(|blob| i64_of(blob.size)),
            event
                .problem
                .as_deref()
                .map(|problem| truncate_text(problem, MAX_EVENT_TEXT_BYTES).0)
        ],
    )?;
    Ok(new > 0)
}

/// What the latest attempt of a job left changed; `None` until its node has said so.
pub(crate) fn view(conn: &Connection, job: u64) -> Result<Option<CodeChangesView>, Fail> {
    type Row = (
        String,
        String,
        i64,
        i64,
        bool,
        Option<String>,
        Option<i64>,
        Option<String>,
        bool,
        Option<bool>,
    );
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT c.sent, c.files_json, c.count, c.commits, c.settled, c.sha256, c.size, c.problem,
                    EXISTS (SELECT 1 FROM artifacts f
                             WHERE f.job = c.job AND f.attempt = c.attempt AND f.kind = 'file' AND f.sha256 = c.sha256),
                    (SELECT b.removed_at_ms IS NOT NULL FROM blobs b WHERE b.sha256 = c.sha256)
               FROM code_changes c JOIN jobs j ON j.id = c.job AND j.attempts = c.attempt
              WHERE c.job = ?1",
        )?
        .query_row([i64_of(job)], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        })
        .optional()?;
    let Some((sent, files, count, commits, settled, sha256, size, problem, arrived, removed)) = row
    else {
        return Ok(None);
    };
    let sha256: Option<Sha256Digest> = sha256.and_then(|hex| hex.parse().ok());
    Ok(Some(CodeChangesView {
        sent,
        files: serde_json::from_str(&files)?,
        count: u32_of(count),
        commits: u32_of(commits),
        settled,
        state: sha256.map(|_| match (arrived, removed) {
            (false, _) => SavedState::Pending,
            (true, Some(true)) => SavedState::Gone,
            (true, _) => SavedState::Available,
        }),
        sha256,
        size: size.map(u64_of),
        problem,
    }))
}
