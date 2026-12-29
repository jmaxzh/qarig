//! Fetching the files a command sent back (`run --save`, `report --out`, the MCP tools).

use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_platform::paths::relative_path_problem;
use qarig_protocol::Sha256Digest;
use qarig_protocol::api::{JobView, SavedState, SavedView};
use qarig_protocol::ids::JobId;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;

use crate::client::{ApiClient, decode};
use crate::failure::Failure;

/// How long nothing may change before the files count as not coming.
const PATIENCE: Duration = Duration::from_secs(300);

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
        let now = decode::<JobView>(client.get(&path, &[]).await?)?.saved;
        if now != before {
            changed = Instant::now();
        }
        let over = limit.is_some_and(|limit| started.elapsed() >= limit);
        if over
            || changed.elapsed() >= PATIENCE
            || now.iter().all(|file| file.state != SavedState::Pending)
        {
            return Ok(now);
        }
        before = now;
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(MAX_PAUSE);
    }
}

/// Fetches the files the hub has into `dir`, at most `limit` bytes; returns where each of
/// `files` lies, if it does. A file of that name is replaced.
pub async fn fetch(
    client: &ApiClient,
    files: &[SavedView],
    dir: &Path,
    limit: u64,
) -> Result<Vec<Option<PathBuf>>, Failure> {
    let mut places = Vec::with_capacity(files.len());
    let mut room = limit;
    for file in files {
        let wanted = file.path.as_deref().zip(file.sha256);
        let (Some((path, sha256)), Some(size), SavedState::Available) =
            (wanted, file.size, file.state)
        else {
            places.push(None);
            continue;
        };
        // The name comes from the other machine.
        if relative_path_problem(path).is_some() || size > room {
            places.push(None);
            continue;
        }
        room -= size;
        let dest = path
            .split('/')
            .fold(dir.to_path_buf(), |dir, name| dir.join(name));
        let failed =
            |e: std::io::Error| Failure::internal(format!("cannot write {}: {e}", dest.display()));
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        let part = dest.with_file_name(format!("{}.qarig-part", sha256.to_hex()));
        let fetched = async {
            let mut out = tokio::fs::File::create(&part).await.map_err(failed)?;
            let mut hash = Sha256::new();
            let mut body = client
                .open(&["api", "v1", "files", &sha256.to_hex()])
                .await?;
            while let Some(chunk) = body.next().await? {
                hash.update(&chunk);
                out.write_all(&chunk).await.map_err(failed)?;
            }
            out.flush().await.map_err(failed)?;
            drop(out);
            if Sha256Digest::from_bytes(hash.finalize().into()) != sha256 {
                return Err(Failure::internal(format!(
                    "`{path}` did not arrive as it was sent: fetch it again"
                )));
            }
            std::fs::rename(&part, &dest).map_err(failed)
        }
        .await;
        if let Err(e) = fetched {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        places.push(Some(dest));
    }
    Ok(places)
}

/// One line per file for the terminal: where it is, or why it is not here.
pub fn lines(files: &[SavedView], places: &[Option<PathBuf>]) -> (String, String) {
    let (mut here, mut missing) = (String::new(), String::new());
    for (file, place) in files.iter().zip(places) {
        let name = file.path.as_deref().filter(|path| *path != file.asked);
        let shown = match name {
            Some(name) => format!("{} ({name})", file.asked),
            None => file.asked.clone(),
        };
        match place {
            Some(place) => here.push_str(&format!("saved: {}\n", place.display())),
            None => {
                let why = match (file.state, &file.problem) {
                    (SavedState::Failed, Some(problem)) => problem.clone(),
                    (SavedState::Gone, _) => "the hub has removed it".to_owned(),
                    (SavedState::Pending, _) => "it has not arrived yet".to_owned(),
                    _ => "it could not be fetched".to_owned(),
                };
                missing.push_str(&format!("not saved: {shown}: {why}\n"));
            }
        }
    }
    (here, missing)
}

/// Adds `localPath` to the entries of `saved` in the JSON of a job or its report.
pub fn add_places(value: &mut serde_json::Value, places: &[Option<PathBuf>]) {
    let Some(files) = value["saved"].as_array_mut() else {
        return;
    };
    for (file, place) in files.iter_mut().zip(places) {
        if let Some(place) = place {
            file["localPath"] = place.to_string_lossy().into_owned().into();
        }
    }
}
