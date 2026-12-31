//! Fetching the files a command sent back (`run --save`, `report --out`, the MCP tools).

use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_platform::paths::relative_path_problem;
use qarig_protocol::Sha256Digest;
use qarig_protocol::api::{JobView, SavedState, SavedView};
use qarig_protocol::domain::Outcome;
use qarig_protocol::ids::JobId;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;

use crate::client::{ApiClient, decode};
use crate::failure::Failure;
use crate::restart::{self, Patience};

/// How long nothing may change before the files count as not coming.
const PATIENCE: Duration = Duration::from_secs(300);

/// The same when the job was lost with its machine, which may never come back.
const PATIENCE_WHEN_LOST: Duration = Duration::from_secs(10);

/// The longest pause between two looks.
const MAX_PAUSE: Duration = Duration::from_secs(2);

/// Waits until the hub has every file of an ended job that it can get, at most `limit`.
pub async fn arrived(
    client: &ApiClient,
    job: JobId,
    limit: Option<Duration>,
) -> Result<Vec<SavedView>, Failure> {
    let started = Instant::now();
    let mut changed = started;
    let mut pause = Duration::from_millis(50);
    let mut before: Vec<SavedView> = Vec::new();
    loop {
        let path = ["api", "v1", "jobs", &job.get().to_string()];
        let patience = limit.map_or_else(Patience::long, |limit| Patience::until(started + limit));
        let view: JobView = decode(restart::get(client, &path, patience).await?)?;
        let patience = match view.outcome {
            Some(Outcome::Lost) => PATIENCE_WHEN_LOST,
            _ => PATIENCE,
        };
        let now = view.saved;
        if now != before {
            changed = Instant::now();
        }
        let over = limit.is_some_and(|limit| started.elapsed() >= limit);
        if over
            || changed.elapsed() >= patience
            || now.iter().all(|file| file.state != SavedState::Pending)
        {
            return Ok(now);
        }
        before = now;
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(MAX_PAUSE);
    }
}

/// Where a file was put on this machine, or why it was not.
pub type Place = Result<PathBuf, String>;

/// Fetches the files the hub has into `dir`, at most `limit` bytes; a file of that name is
/// replaced. One that cannot be fetched does not keep the others from it.
pub async fn fetch(client: &ApiClient, files: &[SavedView], dir: &Path, limit: u64) -> Vec<Place> {
    let mut places = Vec::with_capacity(files.len());
    let mut room = limit;
    for file in files {
        let place = match (&file.path, file.sha256, file.size, file.state) {
            (Some(path), Some(sha256), Some(size), SavedState::Available) if size <= room => {
                room -= size;
                fetch_one(client, path, sha256, dir).await
            }
            (.., SavedState::Available) => Err(format!(
                "larger than what is fetched here: `qarig report JOB --out DIR` has no limit \
                 ({limit} bytes)"
            )),
            (.., SavedState::Failed) => Err(file
                .problem
                .clone()
                .unwrap_or_else(|| "it could not be taken".to_owned())),
            (.., SavedState::Gone) => Err("the hub has removed it".to_owned()),
            _ => Err("it has not arrived yet".to_owned()),
        };
        places.push(place);
    }
    places
}

async fn fetch_one(client: &ApiClient, path: &str, sha256: Sha256Digest, dir: &Path) -> Place {
    // The name comes from the other machine.
    if let Some(why) = relative_path_problem(path) {
        return Err(format!("its name {why}"));
    }
    let dest = path
        .split('/')
        .fold(dir.to_path_buf(), |dir, name| dir.join(name));
    let failed = |e: std::io::Error| format!("cannot write {}: {e}", dest.display());
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let part = dest.with_file_name(format!("{}.qarig-part", sha256.to_hex()));
    let fetched = async {
        let mut out = tokio::fs::File::create(&part).await.map_err(failed)?;
        let mut hash = Sha256::new();
        let name = sha256.to_hex();
        let route = ["api", "v1", "files", name.as_str()];
        let mut body = client.open(&route).await.map_err(|e| e.error.message)?;
        while let Some(chunk) = body.next().await.map_err(|e| e.error.message)? {
            hash.update(&chunk);
            out.write_all(&chunk).await.map_err(failed)?;
        }
        out.flush().await.map_err(failed)?;
        drop(out);
        if Sha256Digest::from_bytes(hash.finalize().into()) != sha256 {
            return Err("it did not arrive as it was sent: fetch it again".to_owned());
        }
        std::fs::rename(&part, &dest).map_err(failed)
    }
    .await;
    if fetched.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    fetched.map(|()| dest)
}

/// Adds what a command sent back to the JSON of its job, which has ended. Whatever goes wrong here
/// is said in it: how the command ended counts, and nobody should run it again for this.
pub async fn add_to(
    view: &mut Value,
    client: &ApiClient,
    job: JobId,
    dir: &Path,
    wait: Option<Duration>,
    limit: u64,
) {
    match arrived(client, job, wait).await {
        Ok(files) => {
            let places = fetch(client, &files, dir, limit).await;
            view["saved"] = serde_json::to_value(&files).unwrap_or_default();
            add_places(view, &places);
        }
        Err(e) => view["savedError"] = e.error.message.into(),
    }
}

/// One line per file for the terminal: where it is, or why it is not here.
pub fn lines(files: &[SavedView], places: &[Place]) -> (String, String) {
    let (mut here, mut missing) = (String::new(), String::new());
    for (file, place) in files.iter().zip(places) {
        let name = file.path.as_deref().filter(|path| *path != file.asked);
        let shown = match name {
            Some(name) => format!("{} ({name})", file.asked),
            None => file.asked.clone(),
        };
        match place {
            Ok(place) => here.push_str(&format!("saved: {}\n", place.display())),
            Err(why) => missing.push_str(&format!("not saved: {shown}: {why}\n")),
        }
    }
    (here, missing)
}

/// Adds `localPath` to the entries of `saved` in the JSON of a job or its report, or
/// `notFetched`: why a file the hub has is not here.
pub fn add_places(value: &mut Value, places: &[Place]) {
    let Some(files) = value["saved"].as_array_mut() else {
        return;
    };
    for (file, place) in files.iter_mut().zip(places) {
        match place {
            Ok(place) => file["localPath"] = place.to_string_lossy().into_owned().into(),
            Err(why) if file["state"] == "available" => file["notFetched"] = why.clone().into(),
            Err(_) => {}
        }
    }
}
