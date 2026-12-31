//! What an ended attempt leaves: the files a command sends back (`StartJob.save`) are copied,
//! reported and uploaded, and directories nothing is in are removed.
//!
//! The end of the job does not wait for it, so the next job can have the screen. A job that goes on from
//! this one waits for the copies: it takes the lock of the series' directory, which is held from before the
//! end is reported.

use std::path::Path;

use qarig_protocol::node::limits::MAX_EVENT_TEXT_BYTES;
use qarig_protocol::node::limits::{
    MAX_SAVED_BYTES, MAX_SAVED_BYTES_PER_ATTEMPT, MAX_SAVED_FILES, MAX_SAVED_PATH_BYTES,
};
use qarig_protocol::node::{CodeChangesEvent, SavedFile, SavedFilesEvent};
use qarig_protocol::steps::truncate_text;
use qarig_runtimes::Places;
use tokio::sync::OwnedMutexGuard;

use super::*;
use crate::code::{self, Changes, Given};
use crate::report;
use crate::series;
use crate::worktree::Worktree;

/// What the hub's files call the bundle of what a job changed.
const CHANGES_NAME: &str = "changes.bundle";

/// The locks of what an attempt leaves, held until it was looked at.
pub(super) type Held = [Option<OwnedMutexGuard<()>>; 2];

/// What `StartJob.save` of an attempt says, and where its paths start.
struct Asked {
    save: Vec<String>,
    places: Option<Places>,
    working_dir: PathBuf,
}

/// A file to send back.
struct Found {
    asked: usize,
    source: PathBuf,
    /// Where it goes, with `/`.
    path: String,
    size: u64,
    /// Why it cannot be taken.
    problem: Option<String>,
}

impl Executor {
    /// Takes the lock of the directory of an attempt's series.
    pub(super) async fn hold_series(&self, epoch: LeaseEpoch) -> Option<OwnedMutexGuard<()>> {
        let series = series::of_epoch(&self.ctx.store, epoch).ok().flatten()?;
        Some(self.ctx.worktrees.dirs.lock(&series.path).await)
    }

    /// Takes the locks of what an attempt leaves: the directory of its series, and the directory it
    /// worked in when what it changed there is still to be kept. In this order everywhere.
    pub(super) async fn hold(&self, epoch: LeaseEpoch) -> Held {
        let series = self.hold_series(epoch).await;
        let code = match self.code_of(epoch) {
            Some((row, _)) => Some(self.ctx.worktrees.dirs.lock(&row.path).await),
            None => None,
        };
        [series, code]
    }

    /// The directory with a repository of its own that an attempt worked in, and its code, unless what the attempt
    /// changed there was said already.
    fn code_of(&self, epoch: LeaseEpoch) -> Option<(Worktree, Given)> {
        let dir: Option<String> = self
            .ctx
            .store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT working_dir FROM launches WHERE lease_epoch = ?1 AND changes_said = 0",
                    [epoch_i64(epoch)],
                    |row| row.get(0),
                )
            })
            .ok()
            .flatten();
        let mut dir = PathBuf::from(dir?);
        // The job may have deleted the directory it ran in, but not the whole of the code.
        while !dir.exists() {
            dir = dir.parent()?.to_path_buf();
        }
        let dir = qarig_platform::paths::resolve(&dir).ok()?;
        let row = worktree::containing(&self.ctx.store, &dir).ok()??;
        let given = row.given.clone()?;
        Some((row, given))
    }

    /// Keeps what an ended attempt changed in the code that was sent along, and says so. Returns
    /// whether there is something to upload. The caller holds the directory's lock.
    async fn keep_code(&self, ids: AttemptIds, settled: bool) -> bool {
        let Some((row, given)) = self.code_of(ids.epoch) else {
            return false;
        };
        let kept = match self.ctx.config.repos.get(&row.repo) {
            Some(repo) => {
                code::keep(&self.ctx, &row.place(&repo.path), &given, Some(ids.epoch)).await
            }
            None => Err(format!("its repository `{}` is not registered", row.repo)),
        };
        let kept = match kept {
            Ok(changes) => self.copy_for_hub(ids, &changes).map(|()| changes),
            Err(why) => Err(why),
        };
        let (changes, problem) = match kept {
            Ok(changes) => (changes, None),
            Err(why) => {
                tracing::warn!(job = %ids.job, why, "what a job changed cannot be kept");
                (Changes::default(), Some(why))
            }
        };
        let blob = changes.bundle.map(|(_, blob)| blob);
        let event = KnownEvent::CodeChanges(CodeChangesEvent {
            job: ids.job,
            attempt: ids.attempt,
            lease_epoch: ids.epoch,
            sent: given.commit,
            files: changes.files,
            count: changes.count,
            commits: changes.commits,
            settled,
            blob: blob.clone(),
            problem: problem.map(|why| truncate_text(&why, MAX_EVENT_TEXT_BYTES).0.to_owned()),
        });
        self.ctx.events.flush().await;
        let mut failures = 0u32;
        loop {
            let result = self.ctx.store.commit(vec![event.clone().into()], |tx, _| {
                if let Some(blob) = &blob {
                    record_file(tx, ids, blob, CHANGES_NAME)?;
                }
                tx.execute(
                    "UPDATE launches SET changes_said = 1 WHERE lease_epoch = ?1",
                    [epoch_i64(ids.epoch)],
                )
            });
            match result {
                Ok(_) => return blob.is_some(),
                Err(e) if e.is_transient() => {
                    tracing::error!(error = %e, failures, "cannot record what a job changed; retrying");
                    tokio::time::sleep(crate::db::retry_delay(failures)).await;
                    failures = failures.saturating_add(1);
                }
                Err(e) => {
                    tracing::error!(error = %e, "cannot record what a job changed");
                    return false;
                }
            }
        }
    }

    /// Tells the hub what was kept of a git worktree that is about to go (ADR 0047), for each of the attempts that
    /// worked there: whoever goes on from one has to hear that something was changed. Says why the worktree
    /// has to stay when that cannot be done. The copies are sent later ([`Self::put_away_rest`]): the hub may be
    /// away for long. The caller holds its lock.
    pub(crate) async fn say_kept(
        &self,
        attempts: &[AttemptIds],
        from: &str,
        changes: &Changes,
    ) -> Result<(), String> {
        let Some((_, blob)) = &changes.bundle else {
            return Ok(());
        };
        let failed =
            |e: crate::db::DbError| format!("what was changed there cannot be recorded: {e}");
        let mut told = attempts.is_empty();
        for ids in attempts {
            let epoch = epoch_i64(ids.epoch);
            // Said when the directory could not be removed then: `same` as it is now, or not.
            let (said, same): (bool, bool) = self
                .ctx
                .store
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT changes_said, EXISTS (SELECT 1 FROM evidence
                                                       WHERE lease_epoch = ?1 AND name = ?2 AND sha256 = ?3)
                           FROM launches WHERE lease_epoch = ?1",
                        params![epoch, CHANGES_NAME, blob.sha256.to_hex()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                })
                .map_err(failed)?;
            told |= same || !said;
            if said {
                continue;
            }
            self.copy_for_hub(*ids, changes)?;
            let event = KnownEvent::CodeChanges(CodeChangesEvent {
                job: ids.job,
                attempt: ids.attempt,
                lease_epoch: ids.epoch,
                sent: from.to_owned(),
                files: changes.files.clone(),
                count: changes.count,
                commits: changes.commits,
                settled: true,
                blob: Some(blob.clone()),
                problem: None,
            });
            self.ctx.events.flush().await;
            self.ctx
                .store
                .commit(vec![event.into()], |tx, _| {
                    record_file(tx, *ids, blob, CHANGES_NAME)?;
                    // The job directory may be gone already: its copy goes the same way.
                    tx.execute(
                        "UPDATE job_dirs SET removed_at_ms = NULL WHERE lease_epoch = ?1",
                        [epoch],
                    )?;
                    tx.execute(
                        "UPDATE launches SET changes_said = 1 WHERE lease_epoch = ?1",
                        [epoch],
                    )
                })
                .map_err(failed)?;
        }
        if told {
            Ok(())
        } else {
            Err("it was changed again after the hub was told what was changed there".to_owned())
        }
    }

    /// Copies the bundle to where files are uploaded from; the original stays with the node. As it
    /// is: with secrets masked, as in other files, it would be broken.
    fn copy_for_hub(&self, ids: AttemptIds, changes: &Changes) -> Result<(), String> {
        let Some((path, blob)) = &changes.bundle else {
            return Ok(());
        };
        let copies = JobDir::for_attempt(&self.ctx.data_dir, ids.job, ids.attempt, ids.epoch)
            .path()
            .join(report::EVIDENCE_DIR_NAME);
        let copy = copies.join(blob.sha256.to_hex());
        crate::files::check_room(&self.ctx, &self.ctx.data_dir, blob.size).map_err(|e| e.detail)?;
        std::fs::create_dir_all(&copies)
            .and_then(|()| {
                std::fs::hard_link(path, &copy).or_else(|_| std::fs::copy(path, &copy).map(drop))
            })
            .map_err(|e| format!("`{}`: {e}", copy.display()))
    }

    /// Deals with what an ended attempt left. `using` are its locks.
    pub(super) async fn put_away(&self, ids: AttemptIds, tree_gone: bool, using: Held) {
        let mut saved = self.send_back(ids).await;
        saved |= self.keep_code(ids, tree_gone).await;
        saved |= self.has_changes_to_send(ids.epoch);
        if tree_gone {
            series::tidy(&self.ctx, self, ids.epoch);
        }
        drop(using);
        series::say_what_is_left(&self.ctx, ids).await;
        if saved {
            let dir = JobDir::for_attempt(&self.ctx.data_dir, ids.job, ids.attempt, ids.epoch);
            let state = self.upload_evidence(ids, &dir, false).await;
            self.note_files(ids, CollectItem::Files, state);
        }
    }

    /// Whether the hub was told of changes and has not got them.
    fn has_changes_to_send(&self, epoch: LeaseEpoch) -> bool {
        let waits = self.ctx.store.with_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM evidence
                                 WHERE lease_epoch = ?1 AND name = ?2 AND saved = 1 AND uploaded = 0)",
                params![epoch_i64(epoch), CHANGES_NAME],
                |row| row.get(0),
            )
        });
        matches!(waits, Ok(true))
    }

    /// Goes on with what an earlier run of the node, or an earlier try, did not get to: files to send back, what
    /// the attempts it lost have left, and what was kept of worktrees that went.
    pub async fn put_away_rest(self: &Arc<Self>, mut rest: Vec<AttemptIds>) {
        let rows: Result<Vec<(i64, i64, u32)>, _> = self.ctx.store.with_conn(|conn| {
            conn.prepare(
                "SELECT l.lease_epoch, l.job, l.attempt FROM launches l
                   LEFT JOIN saves s ON l.lease_epoch = s.lease_epoch
                  WHERE (s.done = 0
                         OR (l.changes_said = 0 AND EXISTS (SELECT 1 FROM worktrees w WHERE w.given_json IS NOT NULL
                                AND substr(l.working_dir, 1, length(w.path)) = w.path))
                         OR EXISTS (SELECT 1 FROM evidence e WHERE e.lease_epoch = l.lease_epoch
                                AND e.name = ?1 AND e.saved = 1 AND e.uploaded = 0))
                    AND l.ended_at_ms IS NOT NULL
                    AND l.foreign_attempt = 0
                    AND coalesce(l.process_end, '') <> 'not_started'",
            )?
            .query_map([CHANGES_NAME], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect()
        });
        let rows = match rows {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(error = %e, "cannot read which files are still to be sent back");
                return;
            }
        };
        for (epoch, job, attempt) in rows {
            let number = |n: i64| u64::try_from(n).unwrap_or_default();
            let ids = AttemptIds {
                job: JobId::new(number(job)),
                attempt: AttemptNo::new(attempt),
                epoch: LeaseEpoch::new(number(epoch)),
            };
            if !rest.contains(&ids) {
                rest.push(ids);
            }
        }
        for ids in rest {
            if self.is_foreign(ids.epoch) {
                continue;
            }
            // Before a job can go on from it.
            let using = self.hold(ids.epoch).await;
            let this = Arc::clone(self);
            // Whether something of it still runs is asked again: a restart may have ended it.
            let gone =
                matches!(self.ctx.store.launch(ids.epoch), Ok(Some(row)) if !self.may_run(&row));
            self.spawn(async move { this.put_away(ids, gone, using).await });
        }
    }

    /// Whether an attempt belongs to an earlier registration of the node, whose hub no longer
    /// hears of it.
    fn is_foreign(&self, epoch: LeaseEpoch) -> bool {
        let foreign = self.ctx.store.with_conn(|conn| {
            conn.query_row(
                "SELECT foreign_attempt FROM launches WHERE lease_epoch = ?1",
                [epoch_i64(epoch)],
                |row| row.get(0),
            )
        });
        matches!(foreign, Ok(true))
    }

    fn asked(&self, epoch: LeaseEpoch) -> Result<Option<Asked>, crate::db::DbError> {
        let row: Option<(String, Option<String>)> = self.ctx.store.with_conn(|conn| {
            use rusqlite::OptionalExtension;
            conn.query_row(
                "SELECT s.asked_json, l.working_dir FROM saves s
                   JOIN launches l ON l.lease_epoch = s.lease_epoch
                  WHERE s.lease_epoch = ?1 AND s.done = 0",
                [epoch_i64(epoch)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        let Some((json, Some(working_dir))) = row else {
            return Ok(None);
        };
        Ok(Some(Asked {
            save: serde_json::from_str(&json).unwrap_or_default(),
            places: series::places(&self.ctx.store, epoch)?,
            working_dir: PathBuf::from(working_dir),
        }))
    }

    /// Copies the files an attempt is to send back and reports them. Returns whether there are
    /// any to upload.
    async fn send_back(&self, ids: AttemptIds) -> bool {
        let asked = match self.asked(ids.epoch) {
            Ok(Some(asked)) => asked,
            Ok(None) => return false,
            Err(e) => {
                tracing::error!(error = %e, "cannot read which files to send back");
                return false;
            }
        };
        // With its disk away every file would pass for one that was never made.
        if let Some(places) = &asked.places
            && !worktree::root_is_there(&places.root)
        {
            tracing::warn!(job = %ids.job, "the disk with the files to send back is away; trying again later");
            return false;
        }
        let copies = JobDir::for_attempt(&self.ctx.data_dir, ids.job, ids.attempt, ids.epoch)
            .path()
            .join(report::EVIDENCE_DIR_NAME);
        let ctx = Arc::clone(&self.ctx);
        let Taken { files, missed } = worktree::detached(move || Ok(take(&ctx, &asked, &copies)))
            .await
            .unwrap_or_else(|e| Taken {
                files: vec![SavedFile {
                    asked: 0,
                    path: String::new(),
                    blob: None,
                    problem: Some(e.to_string()),
                }],
                missed: true,
            });
        let event = KnownEvent::SavedFiles(SavedFilesEvent {
            job: ids.job,
            attempt: ids.attempt,
            lease_epoch: ids.epoch,
            files: files.clone(),
        });
        self.ctx.events.flush().await;
        let mut failures = 0u32;
        loop {
            let result = self.ctx.store.commit(vec![event.clone().into()], |tx, _| {
                for (file, blob) in files.iter().filter_map(|f| f.blob.as_ref().map(|b| (f, b))) {
                    let name = file.path.rsplit('/').next().unwrap_or_default();
                    record_file(tx, ids, blob, name)?;
                }
                tx.execute(
                    "UPDATE saves SET done = 1, missed = ?2 WHERE lease_epoch = ?1",
                    params![epoch_i64(ids.epoch), missed],
                )
            });
            match result {
                Ok(_) => return files.iter().any(|file| file.blob.is_some()),
                Err(e) if e.is_transient() => {
                    tracing::error!(error = %e, failures, "cannot record the files to send back; retrying");
                    tokio::time::sleep(crate::db::retry_delay(failures)).await;
                    failures = failures.saturating_add(1);
                }
                Err(e) => {
                    tracing::error!(error = %e, "cannot record the files to send back");
                    return false;
                }
            }
        }
    }
}

/// Records a copy that is to be uploaded.
fn record_file(
    tx: &rusqlite::Connection,
    ids: AttemptIds,
    blob: &BlobRef,
    name: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO evidence (lease_epoch, sha256, name, media_type, size, saved)
             VALUES (?1, ?2, ?3, ?4, ?5, 1) ON CONFLICT DO NOTHING",
        params![
            epoch_i64(ids.epoch),
            blob.sha256.to_hex(),
            name,
            blob.media_type,
            i64::try_from(blob.size).unwrap_or(i64::MAX)
        ],
    )?;
    tx.execute(
        "UPDATE job_dirs SET evidence_state = 'pending' WHERE lease_epoch = ?1",
        [epoch_i64(ids.epoch)],
    )?;
    Ok(())
}

/// What was copied.
struct Taken {
    files: Vec<SavedFile>,
    /// Whether something that is there was not: then the original is the only one.
    missed: bool,
}

/// Why something asked for is not taken.
struct Refused {
    problem: String,
    /// Whether it is, or may be, there.
    there: bool,
}

impl From<String> for Refused {
    fn from(problem: String) -> Self {
        Self {
            problem,
            there: true,
        }
    }
}

fn not_there(problem: &str) -> Refused {
    Refused {
        problem: problem.to_owned(),
        there: false,
    }
}

/// Copies what was asked for; what cannot be taken says why.
fn take(ctx: &Context, asked: &Asked, copies: &Path) -> Taken {
    let mut files: Vec<SavedFile> = Vec::new();
    let mut missed = false;
    let mut names = HashSet::new();
    let mut room = MAX_SAVED_BYTES_PER_ATTEMPT;
    let mut left = MAX_SAVED_FILES;
    for (index, text) in asked.save.iter().enumerate() {
        let refused = |path: String, problem: String| SavedFile {
            asked: u32::try_from(index).unwrap_or(u32::MAX),
            path,
            blob: None,
            problem: Some(problem),
        };
        let found = match find(ctx, asked, index, text, left) {
            Ok(found) => found,
            Err(Refused { problem, there }) => {
                missed |= there;
                files.push(refused(text.clone(), problem));
                continue;
            }
        };
        left = left.saturating_sub(found.len());
        for file in found {
            let mut one = || -> Result<BlobRef, String> {
                if let Some(problem) = &file.problem {
                    return Err(problem.clone());
                }
                if !names.insert(file.path.to_lowercase()) {
                    return Err("another file goes to the same place".to_owned());
                }
                crate::files::check_room(ctx, &ctx.data_dir, file.size).map_err(|e| e.detail)?;
                let limits = report::Limits {
                    file: MAX_SAVED_BYTES,
                    all: MAX_SAVED_BYTES_PER_ATTEMPT,
                    room,
                };
                let copied = report::copy(&file.source, copies, limits, ctx.redactor())
                    .map_err(|e| e.to_string())?;
                room = room.saturating_sub(copied.size);
                Ok(BlobRef {
                    sha256: copied.sha256,
                    size: copied.size,
                    media_type: report::media_type(&file.path).map(str::to_owned),
                })
            };
            files.push(match one() {
                Ok(blob) => SavedFile {
                    asked: u32::try_from(file.asked).unwrap_or(u32::MAX),
                    path: file.path,
                    blob: Some(blob),
                    problem: None,
                },
                Err(problem) => {
                    missed = true;
                    refused(file.path, problem)
                }
            });
        }
    }
    Taken { files, missed }
}

/// The files `text` stands for, at most `most`.
fn find(
    ctx: &Context,
    asked: &Asked,
    index: usize,
    text: &str,
    most: usize,
) -> Result<Vec<Found>, Refused> {
    let filled = match &asked.places {
        Some(places) => places.fill(text).map_err(|why| not_there(&why))?,
        None => text.to_owned(),
    };
    let path = asked.working_dir.join(filled);
    if report::names_another_machine(&path) {
        return Err(not_there("it is not on this machine"));
    }
    // Links are followed here, and only here.
    let resolved =
        std::fs::canonicalize(&path).and_then(|path| qarig_platform::paths::resolve(&path));
    let resolved = resolved.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => not_there("it does not exist"),
        _ => format!("it cannot be read: {e}").into(),
    })?;
    if policy::is_protected(&ctx.data_dir, &ctx.worktrees.root, &resolved) {
        return Err(not_there(
            "it lies in a directory that holds an agent's or qarig's configuration",
        ));
    }
    // What is in the job's own directory goes to the top.
    let own = asked.places.as_ref().is_some_and(|places| {
        qarig_platform::paths::resolve(&places.out).is_ok_and(|out| out == resolved)
    });
    let base = match resolved.file_name() {
        Some(name) if !own => name.to_string_lossy().into_owned(),
        _ => String::new(),
    };
    let meta = resolved
        .metadata()
        .map_err(|e| format!("it cannot be read: {e}"))?;
    let mut found = Vec::new();
    if meta.is_file() {
        found.push(Found {
            asked: index,
            source: resolved,
            path: base,
            size: meta.len(),
            problem: None,
        });
    } else if meta.is_dir() {
        let mut pending = vec![(resolved, base)];
        while let Some((dir, prefix)) = pending.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|e| format!("it cannot be read: {e}"))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("it cannot be read: {e}"))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                let kind = entry
                    .file_type()
                    .map_err(|e| format!("it cannot be read: {e}"))?;
                if kind.is_dir() {
                    pending.push((entry.path(), path));
                } else {
                    let file = kind.is_file();
                    found.push(Found {
                        asked: index,
                        source: entry.path(),
                        path,
                        size: entry.metadata().map_or(0, |meta| meta.len()),
                        problem: (!file)
                            .then(|| "it is a link or no file: name it itself".to_owned()),
                    });
                }
                if found.len() > most {
                    return Err(format!(
                        "it has more than the {MAX_SAVED_FILES} files a job sends back: pack them into one"
                    )
                    .into());
                }
            }
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        if found.is_empty() {
            return Err(not_there("no file is in it"));
        }
    } else {
        return Err("it is neither a file nor a directory".to_owned().into());
    }
    for file in &mut found {
        if let Some(why) = qarig_platform::paths::relative_path_problem(&file.path) {
            file.problem = Some(format!("its name {why}"));
        } else if file.path.len() > MAX_SAVED_PATH_BYTES {
            file.problem = Some(format!(
                "its path is longer than {MAX_SAVED_PATH_BYTES} bytes"
            ));
        }
    }
    Ok(found)
}
