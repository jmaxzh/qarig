//! What a job changed in the code of its directory: waiting for it, fetching it and saying it
//! (`run --local`, `apply`, the MCP tools).

use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_protocol::Timestamp;
use qarig_protocol::api::{CodeChangesView, JobView, SavedState, SavedView};
use qarig_protocol::domain::{CHANGES_NOW_REF, JobState, NO_PUSH_WORDS, Outcome};
use qarig_protocol::ids::JobId;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::apply::{self, Applied};
use crate::client::{ApiClient, decode};
use crate::failure::Failure;
use crate::home::Home;
use crate::reports::DOWNLOADS_DIR_NAME;
use crate::restart::{self, Patience};
use crate::saved;
use crate::upload::{Temp, blocking};

/// How long the node may take to look at everything a job left.
const PATIENCE: Duration = Duration::from_secs(300);

/// The same when the job was lost with its machine.
const PATIENCE_WHEN_LOST: Duration = Duration::from_secs(10);

/// The name of the fetched bundle.
const BUNDLE: &str = "changes.bundle";

/// The most files named on a line.
const MAX_NAMED: usize = 8;

/// Waits until the node of an ended job said what changed, and the hub has it; at most `limit`.
/// What is known by then comes back.
pub async fn arrived(
    client: &ApiClient,
    job: JobId,
    limit: Option<Duration>,
) -> Result<JobView, Failure> {
    let started = Instant::now();
    let mut pause = Duration::from_millis(50);
    loop {
        let path = ["api", "v1", "jobs", &job.get().to_string()];
        let patience = limit.map_or_else(Patience::long, |limit| Patience::until(started + limit));
        let view: JobView = decode(restart::get(client, &path, patience).await?)?;
        let there = view
            .code_changes
            .as_ref()
            .is_some_and(|changes| changes.state != Some(SavedState::Pending));
        let patience = match view.outcome {
            Some(Outcome::Lost) => PATIENCE_WHEN_LOST,
            _ => PATIENCE,
        };
        // Nothing will come of one that is not over, never ran, or got no directory with a version of the code.
        let pointless =
            view.state != JobState::Finished || view.started_at.is_none() || view.commit.is_none();
        // A node before ADR 0048 says it of a `ref` only when the directory goes.
        let silent = view.code_changes.is_none()
            && view.local.is_none()
            && view.finished_at.is_some_and(|at| {
                Timestamp::now().unix_millis() - at.unix_millis() > PATIENCE.as_millis() as i128
            });
        if there
            || pointless
            || silent
            || started.elapsed() >= limit.unwrap_or(patience).min(patience)
        {
            return Ok(view);
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_millis(250));
    }
}

/// Fetches the bundle and writes the changes into the checkout `dir` lies in.
pub async fn apply(
    client: &ApiClient,
    home: &Home,
    view: &JobView,
    dir: &Path,
) -> Result<Applied, Failure> {
    let refuse = |why: String| Failure::invalid(Some("job"), why);
    if view.state != JobState::Finished {
        return Err(refuse(format!("job {} has not ended", view.id)));
    }
    let Some(sent) = view.local.clone() else {
        return Err(refuse(format!(
            "job {0} did not run with code of this machine (`--local`): `qarig changes {0}` has what it changed",
            view.id
        )));
    };
    let Some(changes) = &view.code_changes else {
        return Err(refuse(format!(
            "the machine of job {} has not said yet what it changed",
            view.id
        )));
    };
    if let Some(problem) = &changes.problem {
        return Err(refuse(format!(
            "what job {} changed could not be kept, it is only in its directory: {problem}",
            view.id
        )));
    }
    if !changes.settled {
        return Err(refuse(format!(
            "processes of job {} may still have been writing: look at its directory instead",
            view.id
        )));
    }
    if changes.count == 0 {
        return Ok(Applied::default());
    }
    let bundle = fetch(client, home, view.id, changes).await?;
    let temp = Temp::new()?;
    let (into, dir, home_dir) = (temp.0.clone(), dir.to_path_buf(), home.dir.clone());
    let job = view.id;
    let applied =
        blocking(move || apply::apply(job, &dir, &bundle, &sent, &into, &home_dir)).await?;
    apply::remember(&home.dir, job);
    Ok(applied)
}

async fn fetch(
    client: &ApiClient,
    home: &Home,
    job: JobId,
    changes: &CodeChangesView,
) -> Result<PathBuf, Failure> {
    let downloads = home.dir.join(DOWNLOADS_DIR_NAME);
    crate::reports::forget_old(&downloads);
    fetch_into(
        client,
        &downloads.join(format!("job-{}", job.get())),
        job,
        changes,
    )
    .await
}

/// Fetches the bundle into `dir`; `None` when nothing was changed.
pub async fn save(
    client: &ApiClient,
    view: &JobView,
    dir: &Path,
) -> Result<Option<PathBuf>, Failure> {
    match &view.code_changes {
        Some(changes) if changes.sha256.is_some() => {
            fetch_into(client, dir, view.id, changes).await.map(Some)
        }
        _ => Ok(None),
    }
}

async fn fetch_into(
    client: &ApiClient,
    dir: &Path,
    job: JobId,
    changes: &CodeChangesView,
) -> Result<PathBuf, Failure> {
    let file = SavedView {
        asked: BUNDLE.to_owned(),
        path: Some(BUNDLE.to_owned()),
        sha256: changes.sha256,
        size: changes.size,
        received: None,
        state: changes.state.unwrap_or(SavedState::Failed),
        problem: None,
    };
    let place = saved::fetch(client, &[file], dir, u64::MAX).await;
    match place.into_iter().next() {
        Some(Ok(path)) => Ok(path),
        Some(Err(why)) => Err(Failure::internal(format!(
            "what job {job} changed is not here: {why}. Its machine keeps a copy (`kept/` in the node's data directory)"
        ))),
        None => Err(Failure::internal("nothing was fetched")),
    }
}

/// What changed, in a line; `None` when nothing did.
pub fn line(changes: &CodeChangesView) -> Option<String> {
    if let Some(problem) = &changes.problem {
        return Some(format!(
            "what it changed in the code could not be kept, it is only on the machine: {problem}"
        ));
    }
    if changes.count == 0 && changes.commits == 0 {
        return None;
    }
    let mut named: Vec<String> = changes
        .files
        .iter()
        .take(MAX_NAMED)
        .map(|file| file.path.escape_debug().to_string())
        .collect();
    let more = usize::try_from(changes.count).unwrap_or(usize::MAX)
        - named.len().min(changes.count as usize);
    if more > 0 {
        named.push(format!("{more} more"));
    }
    let mut line = match changes.count {
        0 => "it changed no file".to_owned(),
        1 => format!("it changed 1 file: {}", named.join(", ")),
        count => format!("it changed {count} files: {}", named.join(", ")),
    };
    if changes.commits > 0 {
        line.push_str(&format!(
            "; it made {} commit(s), which stay on the machine and in the bundle `qarig apply` fetches \
             or `qarig changes --out DIR` ({CHANGES_NOW_REF}^, compared with {})",
            changes.commits, changes.sent
        ));
    }
    Some(line)
}

/// What a job changed, for people, with the way to it. `bundle` is where it was written to.
pub fn text(view: &JobView, bundle: Option<&Path>) -> String {
    let job = view.id.get();
    let Some(changes) = &view.code_changes else {
        return format!(
            "nothing is known of changes by job {job}. When it worked in a directory of the machine's owner, they are \
             there. A machine with an older qarig says what was changed after `--ref` only when the directory is removed for its age\n"
        );
    };
    let mut text = match line(changes) {
        Some(line) => format!("{line}\n"),
        // Such as commits that were undone.
        None if changes.sha256.is_some() => {
            "it changed no file, but left commits or stashes\n".to_owned()
        }
        None => return format!("job {job} changed nothing\n"),
    };
    if changes.sha256.is_none() {
        return text;
    }
    let Some(bundle) = bundle else {
        text.push_str(&format!("fetch them with: qarig changes {job} --out DIR\n"));
        if view.local.is_some() {
            text.push_str(&format!(
                "or write them into your checkout: qarig apply {job}\n"
            ));
        }
        return text;
    };
    let below = CHANGES_NOW_REF.trim_end_matches("now");
    text.push_str(&format!(
        "written: {0}\nin a clone of the repository:\n  git fetch \"{0}\" \"{below}*:{below}{job}/*\"\n  \
         git diff {1} {below}{job}/now\n",
        bundle.display(),
        changes.sent
    ));
    text
}

/// What was written, for people.
pub fn applied_text(applied: &Applied) -> String {
    let mut text = match applied.written.len() {
        0 => "nothing to write: the files are here already\n".to_owned(),
        1 => format!("written here: {}\n", applied.written[0].escape_debug()),
        count => format!("written here: {count} files\n"),
    };
    if !applied.left_out.is_empty() {
        text.push_str(&format!(
            "not written, since this system has no such thing (a link, or whether a file is a program): {}\n",
            applied.left_out.join(", ")
        ));
    }
    if let Some(before) = &applied.before {
        text.push_str(&format!(
            "your files as they were: git fetch \"{}\" refs/qarig/snapshot\n",
            before.display()
        ));
    }
    text
}

/// The same as JSON, in the result of a job.
pub fn add_applied(view: &mut Value, applied: Result<&Applied, &Failure>) {
    match applied {
        Ok(applied) => {
            view["applied"] = json!({
                "written": applied.written,
                "leftOut": applied.left_out,
                "before": applied.before.as_ref().map(|path| path.to_string_lossy()),
            });
        }
        Err(failure) => view["applyError"] = failure.error.message.clone().into(),
    }
}

/// Advice when a command tried to push, by what it printed.
pub fn push_advice(output: Option<&str>) -> Option<&'static str> {
    output?.contains(NO_PUSH_WORDS).then_some(
        "It also pushes, which test machines do not do: push here. When only the push failed, the rest counts. If one \
         script tests and pushes in one go, suggest to the user to split it, so that the tests can run elsewhere by \
         themselves.",
    )
}

/// A reminder that an earlier round changed files that nobody took over, before other code replaces
/// them.
pub async fn left_behind(client: &ApiClient, home: &Home, job: JobId) -> Option<String> {
    if apply::was_applied(&home.dir, job) {
        return None;
    }
    let path = ["api", "v1", "jobs", &job.get().to_string()];
    let view: JobView = decode(client.get(&path, &[]).await.ok()?).ok()?;
    let changes = view.code_changes.filter(|changes| changes.count > 0)?;
    Some(format!(
        "{} file(s) that job {job} changed were not taken over; your code replaces them. They are kept: qarig apply {}",
        changes.count,
        job.get()
    ))
}
