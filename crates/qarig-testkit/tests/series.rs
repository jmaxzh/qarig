//! The directory a series of jobs shares, and files in and out of it (ADR 0036), end to end: a
//! hub, a node, real programs and fake-codex.

use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_protocol::Sha256Digest;
use qarig_testkit::{
    Api, TEST_AGENT, TestCluster, TestResult, eventually, fake_codex, hub_config, test_node,
    write_fake_codex_scenario,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(30);

async fn cluster() -> TestResult<(TestCluster, PathBuf)> {
    let cluster =
        TestCluster::start_with_node(&fake_codex!(), hub_config()?, |options, codex_home| {
            write_fake_codex_scenario(codex_home, "success").unwrap_or_else(|e| panic!("{e}"));
            options.config.policy.allow_commands = true;
            options.config.policy.allow_commands_on_hub = true;
        })
        .await?;
    cluster.node_online().await?;
    let dir = cluster.workspace().join("repo");
    std::fs::create_dir_all(&dir)?;
    let dir = qarig_platform::paths::plain(&qarig_platform::paths::resolve(&dir)?);
    Ok((cluster, dir))
}

/// Sends a file to the hub, as `--file` does.
async fn along(cluster: &TestCluster, name: &str, content: &'static str) -> TestResult<Value> {
    let sha256 = Sha256Digest::of(content.as_bytes());
    let url = cluster.api()?.url(&format!(
        "/api/v1/uploads/{sha256}?offset=0&size={}",
        content.len()
    ));
    let sent = reqwest::Client::new()
        .put(url)
        .bearer_auth(cluster.api_token()?)
        .body(content)
        .send()
        .await?;
    assert!(sent.status().is_success(), "{}", sent.text().await?);
    Ok(json!({ "name": name, "sha256": sha256, "size": content.len() }))
}

async fn run(api: &Api, more: Value) -> TestResult<(u16, Value)> {
    let mut body = json!({ "dispatcher": { "kind": "cli" } });
    if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
        body.extend(more.clone());
    }
    api.post("/api/v1/commands", &body).await
}

/// Runs a command and waits for its end.
async fn ran(api: &Api, more: Value) -> TestResult<Value> {
    let (status, body) = run(api, more).await?;
    assert_eq!(status, 201, "{body}");
    api.finished(body["job"].as_u64().ok_or("no job")?).await
}

fn number(view: &Value) -> u64 {
    view["id"].as_u64().unwrap_or_default()
}

fn place(dir: &Path) -> Value {
    json!({ "kind": "directory", "path": dir })
}

/// The job once the hub has everything it sends back, with the contents by name.
async fn saved(
    cluster: &TestCluster,
    job: u64,
) -> TestResult<Vec<(String, Result<String, String>)>> {
    let api = cluster.api()?;
    let view = api
        .job_until(job, |view| {
            view["saved"]
                .as_array()
                .is_some_and(|files| files.iter().all(|f| f["state"] != "pending"))
        })
        .await?;
    let mut found = Vec::new();
    for file in view["saved"].as_array().into_iter().flatten() {
        let name = file["path"].as_str().unwrap_or_default().to_owned();
        let content = match file["sha256"].as_str() {
            Some(sha256) => {
                let url = api.url(&format!("/api/v1/files/{sha256}"));
                let answer = reqwest::Client::new()
                    .get(url)
                    .bearer_auth(cluster.api_token()?)
                    .send()
                    .await?;
                assert!(answer.status().is_success(), "{file}");
                Ok(answer.text().await?)
            }
            None => Err(file["problem"].as_str().unwrap_or_default().to_owned()),
        };
        found.push((name, content));
    }
    Ok(found)
}

/// Writes `round = <n>` to a file with a program every machine has.
fn write(file: &str, n: u32) -> Value {
    json!(["git", "config", "--file", file, "a.round", n.to_string()])
}

/// The first round and the next: files go along once, results come back also from a command that
/// failed, and a round that made nothing does not bring back what the one before made.
#[tokio::test]
async fn rounds_share_their_files_and_keep_their_results_apart() -> TestResult {
    let (cluster, dir) = cluster().await?;
    let api = cluster.api()?;
    let file = along(&cluster, "in put.txt", "hello\n").await?;
    let first = ran(
        &api,
        json!({
            "node": "local", "workspace": place(&dir), "files": [file],
            "command": write("{out}/r.ini", 1), "save": ["{out}/r.ini"],
        }),
    )
    .await?;
    assert_eq!(first["verdict"], "passed", "{first}");
    let content = "[a]\n\tround = 1\n";
    let first_saved = saved(&cluster, number(&first)).await?;
    assert_eq!(first_saved, [("r.ini".to_owned(), Ok(content.to_owned()))]);
    // The title shows the command as it was given.
    assert!(
        first["title"]
            .as_str()
            .is_some_and(|t| t.contains("{out}/r.ini"))
    );

    // It fails, and makes nothing at the place the first made its result.
    let second = ran(
        &api,
        json!({
            "in": number(&first),
            "command": ["git", "config", "--file", "{files}/in put.txt", "--get", "no.such"],
            "save": ["{out}/r.ini", "{files}", "../outside.txt"],
        }),
    )
    .await?;
    assert_eq!(second["verdict"], "failed", "{second}");
    assert_eq!(second["task"], first["task"]);
    assert_eq!(second["workingDirectory"], first["workingDirectory"]);
    assert_eq!(second["continues"]["job"], first["id"]);
    let files = saved(&cluster, number(&second)).await?;
    assert_eq!(files.len(), 3, "{files:?}");
    assert_eq!(files[0].1, Err("it does not exist".to_owned()));
    assert_eq!(
        files[1],
        ("files/in put.txt".to_owned(), Ok("hello\n".to_owned()))
    );
    assert!(files[2].1.is_err());

    // What an earlier round made can be named.
    let earlier = format!("{{out:{}}}/r.ini", number(&first));
    let third = ran(
        &api,
        json!({ "in": number(&second), "command": ["git", "config", "--file", earlier, "a.round"] }),
    )
    .await?;
    let message = third["untrusted"]["finalMessage"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(message, "exit code 0\n\n1", "{third}");
    // And only one of the same series.
    let other = ran(
        &api,
        json!({
            "node": "local", "workspace": place(&dir),
            "command": ["git", "config", "--file", earlier, "a.round"], "save": ["x"],
        }),
    )
    .await?;
    assert_eq!(other["outcome"], "infra_error", "{other}");
    let error = other["untrusted"]["error"].as_str().unwrap_or_default();
    assert!(error.contains("left nothing here"), "{error}");
    assert_eq!(other["saved"][0]["state"], "failed", "{other}");

    // What is left is said, and is where the first round made it.
    let view = api
        .job_until(number(&third), |view| {
            view["series"]["bytes"].as_u64() > Some(0)
        })
        .await?;
    assert_eq!(view["series"]["first"], first["id"], "{view}");
    let root = PathBuf::from(view["series"]["path"].as_str().unwrap_or_default());
    let result = root
        .join("out")
        .join(number(&first).to_string())
        .join("r.ini");
    assert_eq!(std::fs::read_to_string(result)?, content);
    // The copies the node sent are not kept a second time.
    let copies = cluster
        .node_data_dir()
        .join("jobs")
        .join(format!("{0}-1-{0}", number(&first)))
        .join("evidence");
    eventually(WAIT, || async {
        std::fs::read_dir(&copies)
            .ok()?
            .next()
            .is_none()
            .then_some(())
    })
    .await?;
    cluster.shutdown().await
}

/// A command that uses none of it gets its arguments as they are, and leaves nothing behind.
#[tokio::test]
async fn a_plain_command_is_left_alone_and_leaves_nothing() -> TestResult {
    let (cluster, dir) = cluster().await?;
    let api = cluster.api()?;
    let view = ran(
        &api,
        json!({
            "node": "local", "workspace": place(&dir),
            "command": ["git", "rev-parse", "--sq-quote", "{out}", "{files}", "{"],
        }),
    )
    .await?;
    let message = view["untrusted"]["finalMessage"]
        .as_str()
        .unwrap_or_default();
    assert!(message.ends_with("'{out}' '{files}' '{'"), "{message}");
    let trees = cluster.node_data_dir().join("worktrees");
    eventually(WAIT, || async {
        let left = std::fs::read_dir(&trees).ok()?.flatten();
        let left: Vec<_> = left.map(|e| e.file_name()).collect();
        (left == [".qarig-worktrees"]).then_some(())
    })
    .await?;
    assert_eq!(api.job(number(&view)).await?["series"], Value::Null);
    // Going on from it makes the directory again.
    let next = ran(
        &api,
        json!({ "in": number(&view), "command": write("{out}/r.ini", 2), "save": ["{out}"] }),
    )
    .await?;
    let files = saved(&cluster, number(&next)).await?;
    assert_eq!(
        files,
        [("r.ini".to_owned(), Ok("[a]\n\tround = 2\n".to_owned()))]
    );
    cluster.shutdown().await
}

/// What cannot be gone on from is refused with the reason, and nothing starts elsewhere instead.
#[tokio::test]
async fn going_on_needs_a_job_that_ran_and_its_directory() -> TestResult {
    let (cluster, dir) = cluster().await?;
    let api = cluster.api()?;
    let refused = |answer: (u16, Value), status: u16, part: &str| {
        assert_eq!(answer.0, status, "{}", answer.1);
        let message = answer.1["message"].as_str().unwrap_or_default();
        assert!(message.contains(part), "{message}");
    };
    let command = json!(["git", "--version"]);
    let missing = run(&api, json!({ "in": 99, "command": command })).await?;
    assert_eq!(missing.0, 404, "{}", missing.1);
    let nowhere = run(&api, json!({ "command": command })).await?;
    refused(nowhere, 400, "say where it runs");

    // One that never started, because there is no such program.
    let never = ran(
        &api,
        json!({ "node": "local", "workspace": place(&dir), "command": ["no-such-program-anywhere"] }),
    )
    .await?;
    let answer = run(&api, json!({ "in": number(&never), "command": command })).await?;
    refused(answer, 409, "never started");

    // One that still runs. Afterwards two at once: one waits for the other.
    let test_node = test_node!().to_string_lossy().into_owned();
    let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let hold = |name: &str| {
        json!([
            test_node,
            "hold",
            at(&format!("held{name}")),
            at(&format!("go{name}"))
        ])
    };
    let held = |name: &'static str| {
        let path = dir.join(format!("held{name}"));
        eventually(WAIT, move || {
            let there = path.exists();
            async move { there.then_some(()) }
        })
    };
    let (_, body) = run(
        &api,
        json!({ "node": "local", "workspace": place(&dir), "command": hold("1"), "save": ["{out}"] }),
    )
    .await?;
    let long = body["job"].as_u64().ok_or("no job")?;
    held("1").await?;
    let answer = run(&api, json!({ "in": long, "command": command })).await?;
    refused(answer, 409, "has not ended");
    // Stopped, it still says what became of its files.
    let stop = json!({ "by": { "kind": "cli" } });
    api.post(&format!("/api/v1/jobs/{long}/stop"), &stop)
        .await?;
    assert_eq!(api.finished(long).await?["outcome"], "stopped");
    let files = saved(&cluster, long).await?;
    assert_eq!(files[0].1, Err("no file is in it".to_owned()));

    let (_, second) = run(&api, json!({ "in": long, "command": hold("2") })).await?;
    held("2").await?;
    let (_, third) = run(
        &api,
        json!({ "in": long, "command": write("{out}/r.ini", 3) }),
    )
    .await?;
    let third = third["job"].as_u64().ok_or("no job")?;
    let waits = api
        .job_until(third, |view| view["waitingFor"]["reason"] == "series")
        .await?;
    assert_eq!(waits["waitingFor"]["heldBy"], second["job"], "{waits}");
    std::fs::write(dir.join("go2"), "")?;
    assert_eq!(api.finished(third).await?["verdict"], "passed");

    // With `in` the version cannot change.
    let answer = run(
        &api,
        json!({ "in": third, "node": "local", "command": command }),
    )
    .await?;
    refused(answer, 400, "start without `in`");
    // Somebody removed what the jobs made.
    let view = api
        .job_until(third, |view| view["series"]["path"].is_string())
        .await?;
    std::fs::remove_dir_all(view["series"]["path"].as_str().unwrap_or_default())?;
    let gone = ran(&api, json!({ "in": third, "command": command })).await?;
    assert_eq!(gone["outcome"], "infra_error", "{gone}");
    let error = gone["untrusted"]["error"].as_str().unwrap_or_default();
    assert!(error.contains("was removed"), "{error}");
    cluster.shutdown().await
}

/// An agent finds its files and its own place in the prompt, also in a directory of the machine's
/// owner, where nothing of qarig's is written; a command can go on from its job.
#[tokio::test]
async fn an_agent_gets_its_place_and_a_command_goes_on_from_it() -> TestResult {
    let (cluster, dir) = cluster().await?;
    let api = cluster.api()?;
    let file = along(&cluster, "data.txt", "data\n").await?;
    let steps = json!([{ "name": "read", "command": ["git", "hash-object", "{files}/data.txt"] }]);
    let more = json!({ "files": [file], "setup": { "steps": steps } });
    let job = api.dispatch(TEST_AGENT, "Test it.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    let log = cluster.fake_codex_log();
    let prompt = log
        .iter()
        .find(|e| e["recv"]["method"] == "turn/start")
        .and_then(|e| e["recv"]["params"]["input"][0]["text"].as_str())
        .unwrap_or_default();
    let setup = view["setup"]["job"].as_u64().ok_or("no setup")?;
    let trees = cluster.node_data_dir().join("worktrees");
    let root = std::fs::read_dir(&trees)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with(&format!("j-{setup}-")))
        .ok_or("no directory")?;
    for part in [
        "- `data.txt`".to_owned(),
        format!("{root}{}files", std::path::MAIN_SEPARATOR),
        format!("{root}{0}out{0}{job}", std::path::MAIN_SEPARATOR),
    ] {
        assert!(prompt.contains(&part), "{part}: {prompt}");
    }
    assert_eq!(std::fs::read_dir(&dir)?.count(), 0);

    let next = ran(
        &api,
        json!({ "in": job, "command": ["git", "hash-object", "{files}/data.txt"] }),
    )
    .await?;
    assert_eq!(next["verdict"], "passed", "{next}");
    assert_eq!(next["agent"], "command");
    cluster.shutdown().await
}
