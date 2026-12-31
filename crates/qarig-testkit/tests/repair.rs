//! Agents that repair what keeps a setup from passing (ADR 0040), end to end: a hub, a node, real
//! programs and fake-codex.

use std::path::{Path, PathBuf};

use qarig_protocol::config::{HubConfig, NodeConfig, RepoDef};
use qarig_protocol::domain::Permissions;
use qarig_protocol::ids::RepoName;
use qarig_testkit::{
    TEST_AGENT, TestCluster, TestResult, fake_codex, test_node, write_fake_codex_script,
};
use serde_json::{Value, json};

/// An agent with full access: one that can repair something.
const FIXER: &str = "fixer";
/// The same with a verdict.
const JUDGE: &str = "fixing-judge";

async fn cluster() -> TestResult<(TestCluster, PathBuf)> {
    cluster_with(|_| {}).await
}

async fn cluster_with(
    configure: impl FnOnce(&mut NodeConfig),
) -> TestResult<(TestCluster, PathBuf)> {
    let mut config = HubConfig::from_toml_str(&format!(
        "[agents.{TEST_AGENT}]\nruntime = \"codex\"\npermissions = \"workspace-write\"\n\n\
         [agents.{FIXER}]\nruntime = \"codex\"\npermissions = \"full-access\"\n\n\
         [agents.{JUDGE}]\nruntime = \"codex\"\npermissions = \"full-access\"\nverdict = \"structured\"\n"
    ))?;
    // Whatever room the machine that runs the tests has.
    config.hub.room_bytes = 0;
    let cluster = TestCluster::start_with_node(&fake_codex!(), config, |options, _| {
        options.config.policy.max_permissions = Permissions::FullAccess;
        options.config.policy.allow_commands = true;
        options.config.policy.allow_commands_on_hub = true;
        options.config.node.max_parallel = 1;
        configure(&mut options.config);
    })
    .await?;
    cluster.node_online().await?;
    let dir = cluster.workspace().join("repo");
    std::fs::create_dir_all(&dir)?;
    let dir = qarig_platform::paths::plain(&qarig_platform::paths::resolve(&dir)?);
    Ok((cluster, dir))
}

/// Three steps; the second fails until `built.txt` is there.
fn steps() -> Value {
    json!([
        { "name": "install", "command": ["git", "init", "--quiet", "made"] },
        { "name": "build", "command": ["git", "hash-object", "built.txt"] },
        { "name": "seed", "command": ["git", "--version"] },
    ])
}

fn id(value: &Value) -> u64 {
    value.as_u64().unwrap_or_default()
}

fn prompts(cluster: &TestCluster) -> Vec<String> {
    cluster
        .fake_codex_log()
        .iter()
        .filter(|e| e["recv"]["method"] == "turn/start")
        .filter_map(|e| e["recv"]["params"]["input"][0]["text"].as_str())
        .map(str::to_owned)
        .collect()
}

/// The names of the steps a setup ran, from its tool calls.
async fn ran(cluster: &TestCluster, setup: u64) -> TestResult<Vec<String>> {
    Ok(cluster
        .api()?
        .steps(setup)
        .await?
        .iter()
        .filter(|s| s["untrusted"]["kind"] == "tool_call")
        .filter_map(|s| s["untrusted"]["title"].as_str())
        .filter_map(|title| title.split(':').next())
        .map(str::to_owned)
        .collect())
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// The agent removes the cause, the steps go on where they had stopped, and only then the agent the
/// job is for starts, in a session of its own.
#[tokio::test]
async fn a_failed_step_is_repaired_and_the_steps_go_on() -> TestResult {
    let (cluster, dir) = cluster().await?;
    write_fake_codex_script(
        &cluster.codex_home(),
        json!([[{ "write": "built.txt", "text": "x" }, { "final": "Wrote built.txt.\nIt was missing." }]]),
    )?;
    let api = cluster.api()?;
    let more = json!({ "title": "Sign-in", "setup": { "steps": steps() } });
    let job = api.dispatch(FIXER, "Test it.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(view["attempts"], 1, "{view}");
    let setup = &view["setup"];
    assert_eq!(
        (&setup["verdict"], &setup["repairing"], &setup["steps"]),
        (&json!("passed"), &json!(false), &json!(3)),
        "{view}"
    );
    assert_eq!(ran(&cluster, id(&setup["job"])).await?, ["build", "seed"]);
    let repairs = setup["repairs"].as_array().cloned().unwrap_or_default();
    assert_eq!(repairs.len(), 1, "{view}");
    let repair = api.job(id(&repairs[0])).await?;
    assert_eq!(
        (&repair["repairFor"], &repair["agent"], &repair["title"]),
        (&json!(job), &json!(FIXER), &json!("Sign-in (repair)")),
        "{repair}"
    );
    assert_eq!(repair["setup"]["verdict"], "failed", "{repair}");
    assert_eq!(repair["workingDirectory"], view["workingDirectory"]);
    let first = api.job(id(&repair["setup"]["job"])).await?;
    assert_eq!(first["setupFor"], json!(job), "{first}");
    assert_eq!(ran(&cluster, id(&first["id"])).await?, ["install", "build"]);

    let prompts = prompts(&cluster);
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    let told = &prompts[0];
    assert!(
        told.contains("- build: `git hash-object built.txt`")
            && told.contains("- seed: `git --version`"),
        "{told}"
    );
    // The error of the step, quoted, and nothing of the test itself.
    assert!(
        told.lines()
            .any(|line| line.starts_with("> ") && line.contains("built.txt")),
        "{told}"
    );
    assert!(!told.contains("Test it."), "{told}");
    let told = &prompts[1];
    assert!(
        told.starts_with("Test it.") && told.contains("> Wrote built.txt.\n> It was missing.\n"),
        "{told}"
    );

    let body = json!({ "prompt": "More", "dispatcher": { "kind": "cli" } });
    let path = format!("/api/v1/jobs/{}/continue", id(&repair["id"]));
    let (status, body) = api.post(&path, &body).await?;
    assert_eq!(status, 409, "{body}");
    assert!(
        text(&body["message"]).contains(&format!("job {job}")),
        "{body}"
    );
    cluster.shutdown().await
}

fn git(dir: &Path, args: &[&str]) -> TestResult {
    let who = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
    let status = std::process::Command::new("git")
        .args(who)
        .args(args)
        .current_dir(dir)
        .status()?;
    assert!(status.success(), "{args:?}");
    Ok(())
}

/// In a worktree of the job's own all of them work in the same one, at the version asked for.
#[tokio::test]
async fn a_worktree_is_repaired_where_the_steps_ran() -> TestResult {
    let base = tempfile::tempdir()?;
    let base = qarig_platform::paths::plain(&std::fs::canonicalize(base.path())?);
    std::fs::create_dir_all(base.join("app"))?;
    let app = base.join("app");
    git(&base, &["init", "--quiet", "--bare", "o.git"])?;
    git(&app, &["init", "--quiet", "--initial-branch=main"])?;
    std::fs::write(app.join("a.txt"), "a")?;
    git(&app, &["add", "a.txt"])?;
    git(&app, &["commit", "--quiet", "-m", "one"])?;
    let origin = base.join("o.git").to_string_lossy().into_owned();
    git(&app, &["remote", "add", "origin", &origin])?;
    git(&app, &["push", "--quiet", "origin", "main"])?;
    let (cluster, _) = cluster_with(|config| {
        config.node.worktree_root = Some(base.join("wt"));
        config
            .repos
            .insert(RepoName::new("app"), RepoDef { path: app.clone() });
    })
    .await?;
    write_fake_codex_script(
        &cluster.codex_home(),
        json!([[{ "write": "built.txt", "text": "x" }, { "final": "Made it." }]]),
    )?;
    let api = cluster.api()?;
    let body = json!({
        "agent": FIXER, "prompt": "Test it.", "dispatcher": { "kind": "cli" },
        "workspace": { "kind": "git_worktree", "repo": "app", "ref": "main" },
        "setup": { "steps": steps() },
    });
    let (status, body) = api.post("/api/v1/jobs", &body).await?;
    assert_eq!(status, 201, "{body}");
    let view = api.finished(id(&body["job"])).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(view["setup"]["verdict"], "passed", "{view}");
    let repair = api.job(id(&view["setup"]["repairs"][0])).await?;
    let first = api.job(id(&repair["setup"]["job"])).await?;
    let last = api.job(id(&view["setup"]["job"])).await?;
    for other in [&repair, &first, &last] {
        assert_eq!(other["workingDirectory"], view["workingDirectory"]);
    }
    let worktrees = std::fs::read_dir(base.join("wt"))?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("app-"))
        .count();
    assert_eq!(worktrees, 1, "one worktree for all");
    assert_eq!(ran(&cluster, id(&last["id"])).await?, ["build", "seed"]);
    cluster.shutdown().await
}

/// An agent says it is done, the step fails again: the exit code counts. After the second time the
/// job ends, with what was found.
#[tokio::test]
async fn a_step_that_keeps_failing_ends_the_job() -> TestResult {
    let (cluster, dir) = cluster().await?;
    write_fake_codex_script(
        &cluster.codex_home(),
        json!([[{ "final": "Should pass now." }]]),
    )?;
    let api = cluster.api()?;
    let more = json!({
        "checks": [{ "id": "A1", "title": "Opens" }],
        "setup": { "steps": steps() },
    });
    let job = api.dispatch(FIXER, "Test it.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(
        (&view["outcome"], &view["verdict"], &view["attempts"]),
        (&json!("completed"), &json!("blocked"), &json!(0)),
        "{view}"
    );
    assert_eq!(view["checks"]["notTested"], 1, "{view}");
    assert_eq!(
        view["setup"]["repairs"].as_array().map(Vec::len),
        Some(2),
        "{view}"
    );
    let summary = text(&view["untrusted"]["verdictSummary"]);
    assert!(
        summary.contains("step 2 of 3 (build) failed") && summary.contains("2 times"),
        "{summary}"
    );
    let message = text(&view["untrusted"]["finalMessage"]);
    assert!(
        message.starts_with("Should pass now.") && message.contains("built.txt"),
        "{message}"
    );
    let prompts = prompts(&cluster);
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("> Should pass now."), "{}", prompts[1]);

    // Once a person has seen to it, continuing runs the steps again.
    std::fs::write(dir.join("built.txt"), "x")?;
    let body = json!({ "prompt": "Fixed.", "dispatcher": { "kind": "cli" } });
    let (status, body) = api
        .post(&format!("/api/v1/jobs/{job}/continue"), &body)
        .await?;
    assert_eq!(status, 201, "{body}");
    let view = api.finished(id(&body["job"])).await?;
    assert_eq!(view["setup"]["verdict"], "passed", "{view}");
    assert_eq!(view["setup"]["repairs"], json!([]), "{view}");
    cluster.shutdown().await
}

/// A step that hangs is stopped with its programs, and then looked into like one that failed.
#[tokio::test]
async fn a_step_that_does_not_end_is_repaired_too() -> TestResult {
    let (cluster, dir) = cluster().await?;
    write_fake_codex_script(
        &cluster.codex_home(),
        json!([[{ "write": "go", "text": "" }, { "final": "It waited for a file." }]]),
    )?;
    let api = cluster.api()?;
    let test_node = test_node!().to_string_lossy().into_owned();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let wait = json!({ "name": "wait", "command": [test_node, "hold", path("held"), path("go")] });
    let more = json!({ "setup": { "steps": [wait], "timeoutS": 3 } });
    let job = api.dispatch(FIXER, "Test it.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(view["setup"]["verdict"], "passed", "{view}");
    let repair = api.job(id(&view["setup"]["repairs"][0])).await?;
    let first = api.job(id(&repair["setup"]["job"])).await?;
    assert_eq!(first["outcome"], "timeout", "{first}");
    assert!(prompts(&cluster)[0].contains("did not end in time"));
    cluster.shutdown().await
}

/// "The code is at fault" ends it at once: the steps would only fail again.
#[tokio::test]
async fn an_agent_can_say_that_the_code_is_at_fault() -> TestResult {
    let (cluster, dir) = cluster().await?;
    write_fake_codex_script(
        &cluster.codex_home(),
        json!([[{ "final": "It does not compile.", "verdict": "failed" }]]),
    )?;
    let api = cluster.api()?;
    let more = json!({ "setup": { "steps": steps() } });
    let job = api.dispatch(JUDGE, "Test it.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(view["verdict"], "blocked", "{view}");
    assert_eq!(view["setup"]["repairs"].as_array().map(Vec::len), Some(1));
    let summary = text(&view["untrusted"]["verdictSummary"]);
    assert!(summary.contains("the code is at fault"), "{summary}");
    cluster.shutdown().await
}

/// Whoever dispatches can do without, and an agent that may not do much is not asked to.
#[tokio::test]
async fn nobody_repairs_when_it_is_not_wanted_or_not_possible() -> TestResult {
    let (cluster, dir) = cluster().await?;
    let api = cluster.api()?;
    let without = json!({ "setup": { "steps": steps(), "repair": false } });
    let with = json!({ "setup": { "steps": steps() } });
    for (agent, more) in [(FIXER, without), (TEST_AGENT, with)] {
        let job = api.dispatch(agent, "Test it.", &dir, more).await?;
        let view = api.finished(job).await?;
        assert_eq!(view["verdict"], "blocked", "{view}");
        assert_eq!(view["setup"]["repairs"], json!([]), "{view}");
    }
    assert!(prompts(&cluster).is_empty());
    let body = json!({
        "agent": TEST_AGENT, "prompt": "x", "dispatcher": { "kind": "cli" },
        "workspace": { "kind": "directory", "path": dir },
        "setup": { "steps": steps(), "repair": true },
    });
    let (status, body) = api.post("/api/v1/jobs", &body).await?;
    assert_eq!((status, &body["field"]), (400, &json!("setup")), "{body}");
    cluster.shutdown().await
}

/// A job and the agent that repairs its environment are stopped together, whichever of them is.
#[tokio::test]
async fn stopping_one_stops_the_other() -> TestResult {
    let (cluster, dir) = cluster().await?;
    write_fake_codex_script(&cluster.codex_home(), json!([[{ "waitFile": "never" }]]))?;
    let api = cluster.api()?;
    for stop_the_job in [true, false] {
        let more = json!({ "setup": { "steps": steps() } });
        let job = api.dispatch(FIXER, "Test it.", &dir, more).await?;
        let view = api
            .job_until(job, |view| view["setup"]["repairing"] == true)
            .await?;
        assert_eq!(view["state"], "queued", "{view}");
        let repair = id(&view["setup"]["repairs"][0]);
        let running = api
            .job_until(repair, |view| view["state"] == "running")
            .await?;
        assert_eq!(running["repairFor"], json!(job));
        let view = api
            .job_until(job, |view| view["waitingFor"]["heldBy"] == json!(repair))
            .await?;
        assert_eq!(view["waitingFor"]["reason"], "setup", "{view}");
        let stopped = if stop_the_job { job } else { repair };
        let body = json!({ "by": { "kind": "cli" } });
        let (status, body) = api
            .post(&format!("/api/v1/jobs/{stopped}/stop"), &body)
            .await?;
        assert_eq!(status, 200, "{body}");
        for job in [job, repair] {
            assert_eq!(api.finished(job).await?["outcome"], "stopped");
        }
    }
    cluster.shutdown().await
}
