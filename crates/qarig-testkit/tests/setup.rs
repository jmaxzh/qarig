//! Steps that run in a job's directory before its agent starts (ADR 0035), end to end: a hub, a
//! node, real programs and fake-codex.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use qarig_node::ScreenLock;
use qarig_protocol::ids::ResourceName;
use qarig_testkit::{
    TEST_AGENT, TestCluster, TestResult, eventually, fake_codex, hub_config, running_process,
    test_node, write_fake_codex_scenario,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(30);

/// A cluster whose node has a `screen` that `locked` locks and runs one agent at a time, and a
/// directory to work in.
async fn cluster(locked: &Arc<AtomicBool>) -> TestResult<(TestCluster, PathBuf)> {
    let locked = Arc::clone(locked);
    let cluster =
        TestCluster::start_with_node(&fake_codex!(), hub_config()?, |options, codex_home| {
            write_fake_codex_scenario(codex_home, "success").unwrap_or_else(|e| panic!("{e}"));
            let screen = toml::from_str("description = \"desktop\"");
            options.config.resources.insert(
                ResourceName::new("screen"),
                screen.unwrap_or_else(|e| panic!("{e}")),
            );
            options.config.node.max_parallel = 1;
            options.config.policy.allow_commands = true;
            options.config.policy.allow_commands_on_hub = true;
            options.screen_lock = ScreenLock::new(move || Some(locked.load(Ordering::SeqCst)));
            options.look_again = Duration::from_secs(1);
        })
        .await?;
    cluster.node_online().await?;
    let dir = cluster.workspace().join("repo");
    std::fs::create_dir_all(&dir)?;
    let dir = qarig_platform::paths::plain(&qarig_platform::paths::resolve(&dir)?);
    Ok((cluster, dir))
}

async fn unlocked() -> TestResult<(TestCluster, PathBuf)> {
    cluster(&Arc::new(AtomicBool::new(false))).await
}

fn step(name: &str, command: &[&str]) -> Value {
    json!({ "name": name, "command": command })
}

/// The prompts the agent got, in order.
fn prompts(cluster: &TestCluster) -> Vec<String> {
    let log = cluster.fake_codex_log();
    log.iter()
        .filter(|e| e["recv"]["method"] == "turn/start")
        .filter_map(|e| e["recv"]["params"]["input"][0]["text"].as_str())
        .map(str::to_owned)
        .collect()
}

fn id(view: &Value) -> u64 {
    view.as_u64().unwrap_or_default()
}

/// The names of the steps a setup ran, from its tool calls.
async fn ran(cluster: &TestCluster, setup: u64) -> TestResult<Vec<String>> {
    let steps = cluster.api()?.steps(setup).await?;
    Ok(steps
        .iter()
        .filter(|s| s["untrusted"]["kind"] == "tool_call")
        .filter_map(|s| s["untrusted"]["title"].as_str())
        .filter_map(|title| title.split(':').next())
        .map(str::to_owned)
        .collect())
}

async fn go_on(cluster: &TestCluster, job: u64, more: Value) -> TestResult<(u16, Value)> {
    let mut body = json!({ "prompt": "Fixed, go on.", "dispatcher": { "kind": "cli" } });
    if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
        body.extend(more.clone());
    }
    let path = format!("/api/v1/jobs/{job}/continue");
    cluster.api()?.post(&path, &body).await
}

/// The agent starts once every step passed, where they ran, and knows of them. Another job can
/// have the same steps by the first one's number.
#[tokio::test]
async fn the_agent_starts_when_the_steps_have_passed() -> TestResult {
    let (cluster, dir) = unlocked().await?;
    let api = cluster.api()?;
    let mut second = step("look", &["git", "status"]);
    second["dir"] = json!("made");
    let steps = json!([step("make", &["git", "init", "--quiet", "made"]), second]);
    let more = json!({ "title": "Try it", "setup": { "steps": steps } });
    let job = api.dispatch(TEST_AGENT, "Test it.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    let setup = &view["setup"];
    assert_eq!(
        (
            &setup["verdict"],
            &setup["steps"],
            &setup["step"],
            &setup["name"]
        ),
        (&json!("passed"), &json!(2), &json!(2), &json!("look")),
        "{view}"
    );
    assert_eq!(view["continues"], Value::Null);
    let its = api.job(id(&setup["job"])).await?;
    assert_eq!(its["setupFor"], json!(job), "{its}");
    assert_eq!(
        (&its["agent"], &its["title"]),
        (&json!("command"), &json!("Try it (setup)"))
    );
    assert_eq!(its["workingDirectory"], view["workingDirectory"]);
    let ended = its["untrusted"]["finalMessage"]
        .as_str()
        .unwrap_or_default();
    assert!(ended.starts_with("2 of 2 steps passed\n\n"), "{ended}");
    assert_eq!(ran(&cluster, id(&setup["job"])).await?, ["make", "look"]);
    let prompt = prompts(&cluster).pop().unwrap_or_default();
    assert!(
        prompt.starts_with("Test it.") && prompt.contains("- look: `git status` (in `made`)"),
        "{prompt}"
    );
    // The prompt it was dispatched with is kept as it was.
    let stored: String = cluster.hub_db()?.query_row(
        "SELECT prompt FROM jobs WHERE id = ?1",
        [i64::try_from(job)?],
        |r| r.get(0),
    )?;
    assert_eq!(stored, "Test it.");

    for of in [job, id(&setup["job"])] {
        let more = json!({ "setup": { "of": of } });
        let again = api.dispatch(TEST_AGENT, "Again.", &dir, more).await?;
        let view = api.finished(again).await?;
        assert_eq!(view["setup"]["steps"], 2, "{view}");
        assert_eq!(view["setup"]["verdict"], "passed", "{view}");
        assert_ne!(view["setup"]["job"], setup["job"]);
    }
    cluster.shutdown().await
}

/// A step that fails keeps the agent from starting. Whoever waits reads why at once, nothing can
/// be called checked, and after a fix it goes on at that step.
#[tokio::test]
async fn a_failed_step_ends_the_job_and_is_where_it_goes_on() -> TestResult {
    let (cluster, dir) = unlocked().await?;
    let api = cluster.api()?;
    let mut build = step("build", &["git", "status"]);
    build["dir"] = json!("later");
    let steps = json!([
        step("install", &["git", "init", "--quiet", "made"]),
        build,
        step("seed", &["git", "--version"]),
    ]);
    let more = json!({
        "checks": [{ "id": "A1", "title": "Opens" }],
        "setup": { "steps": steps },
    });
    let job = api.dispatch(TEST_AGENT, "Test it.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(
        (&view["outcome"], &view["verdict"], &view["attempts"]),
        (&json!("completed"), &json!("blocked"), &json!(0)),
        "{view}"
    );
    assert_eq!(view["checks"]["notTested"], 1, "{view}");
    let said = &view["untrusted"];
    let summary = said["verdictSummary"].as_str().unwrap_or_default();
    assert!(summary.contains("step 2 of 3 (build) failed"), "{summary}");
    let message = said["finalMessage"].as_str().unwrap_or_default();
    assert!(message.contains("later"), "{message}");
    assert!(prompts(&cluster).is_empty());
    let first = id(&view["setup"]["job"]);
    assert_eq!(
        (&view["setup"]["step"], &view["setup"]["verdict"]),
        (&json!(2), &json!("failed"))
    );

    let review = json!({ "status": "passed", "reason": "I looked" });
    let path = format!("/api/v1/jobs/{job}/checks/A1/review");
    assert_eq!(api.post(&path, &review).await?.0, 409);
    // The setup itself is not what to continue.
    let (status, body) = go_on(&cluster, first, json!({})).await?;
    assert_eq!(status, 409, "{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&job.to_string()),
        "{body}"
    );

    // Somebody was there in between: what had passed before may not hold any more.
    let clean = json!({
        "command": ["git", "--version"], "node": "local", "dispatcher": { "kind": "cli" },
        "workspace": { "kind": "directory", "path": dir },
    });
    let (_, body) = api.post("/api/v1/commands", &clean).await?;
    api.finished(id(&body["job"])).await?;
    let (_, body) = go_on(&cluster, job, json!({})).await?;
    let view = api.finished(id(&body["job"])).await?;
    assert_eq!(view["verdict"], "blocked", "{view}");
    let all = id(&view["setup"]["job"]);
    assert_eq!(ran(&cluster, all).await?, ["install"], "from the first");
    let (job, first) = (id(&view["id"]), all);

    std::fs::create_dir(dir.join("later"))?;
    cluster_git_init(&dir.join("later"))?;
    let (status, body) = go_on(&cluster, job, json!({})).await?;
    assert_eq!(status, 201, "{body}");
    let view = api.finished(id(&body["job"])).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(view["attempts"], 1, "{view}");
    let second = id(&view["setup"]["job"]);
    assert_ne!(first, second);
    assert_eq!(ran(&cluster, second).await?, ["build", "seed"]);
    // The agent never saw what the first job asked for.
    let prompt = prompts(&cluster).into_iter().next().unwrap_or_default();
    assert!(
        prompt.starts_with("Test it.\n\nFixed, go on.\n\nFixed, go on."),
        "{prompt}"
    );
    assert_eq!(view["checks"]["total"], 1, "{view}");
    cluster.shutdown().await
}

fn cluster_git_init(dir: &Path) -> TestResult {
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir)
        .status()?;
    assert!(status.success());
    Ok(())
}

/// While the steps run the screen is free for others and no agent's place is taken. Somebody who
/// has to unlock it is asked at once, not when they are done.
#[tokio::test]
async fn the_steps_hold_no_device_and_a_locked_screen_is_said_early() -> TestResult {
    let locked = Arc::new(AtomicBool::new(false));
    let (mut cluster, dir) = cluster(&locked).await?;
    let test_node = test_node!().to_string_lossy().into_owned();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let (held, go) = (path("held"), path("go"));
    let more = json!({
        "requires": { "resources": ["screen"] },
        "setup": { "steps": [step("hold", &[&test_node, "hold", &held, &go])] },
    });
    let api = cluster.api()?;
    let job = api.dispatch(TEST_AGENT, "Click.", &dir, more).await?;
    eventually(WAIT, || async { Path::new(&held).exists().then_some(()) }).await?;
    let view = api
        .job_until(job, |v| {
            v["setup"]["name"] == "hold" && v["waitingFor"]["reason"] == "setup"
        })
        .await?;
    assert_eq!(view["state"], "queued");
    assert_eq!(view["waitingFor"]["heldBy"], view["setup"]["job"], "{view}");
    let screen = json!({ "requires": { "resources": ["screen"] } });
    let other = api.dispatch(TEST_AGENT, "Click.", &dir, screen).await?;
    assert_eq!(api.finished(other).await?["outcome"], "completed");

    locked.store(true, Ordering::SeqCst);
    let request = json!({ "jobs": [job], "attention": 0, "timeoutS": 20 });
    let (_, woken) = api.post("/api/v1/wait", &request).await?;
    let attention = &woken["attention"];
    assert_eq!(attention[0]["kind"], "person_needed", "{woken}");
    assert_eq!(
        attention[0]["waitingFor"]["reason"], "screen_locked",
        "{woken}"
    );

    // A hub that starts again finds both where they were.
    cluster.restart_hub(true).await?;
    cluster.node_online().await?;
    let api = cluster.api()?;
    std::fs::write(&go, "")?;
    let setup = id(&view["setup"]["job"]);
    assert_eq!(api.finished(setup).await?["verdict"], "passed");
    assert_eq!(api.job(job).await?["state"], "queued");
    locked.store(false, Ordering::SeqCst);
    let view = api.finished(job).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(view["node"], "local");
    cluster.shutdown().await
}

/// What the steps made is the job's as long as nobody else sets the directory up. Looking around
/// there with a command changes nothing.
#[tokio::test]
async fn steps_run_again_when_another_job_set_the_directory_up() -> TestResult {
    let locked = Arc::new(AtomicBool::new(true));
    let (cluster, dir) = cluster(&locked).await?;
    let api = cluster.api()?;
    eventually(WAIT, || async {
        let nodes = api.get("/api/v1/nodes").await.ok()?;
        let screen = nodes[0]["resources"]
            .as_array()?
            .iter()
            .find(|r| r["name"] == "screen")?;
        (screen["locked"] == true).then_some(())
    })
    .await?;
    let steps = |name: &str| json!({ "steps": [step(name, &["git", "init", "--quiet", name])] });
    let more =
        |name: &str| json!({ "requires": { "resources": ["screen"] }, "setup": steps(name) });
    let made_ready = |view: &Value| view["setup"]["verdict"] == "passed";
    let first = api.dispatch(TEST_AGENT, "One.", &dir, more("one")).await?;
    api.job_until(first, made_ready).await?;
    let look = json!({
        "command": ["git", "--version"], "node": "local", "dispatcher": { "kind": "cli" },
        "workspace": { "kind": "directory", "path": dir },
    });
    let (_, body) = api.post("/api/v1/commands", &look).await?;
    api.finished(id(&body["job"])).await?;
    let second = api.dispatch(TEST_AGENT, "Two.", &dir, more("two")).await?;
    api.job_until(second, made_ready).await?;

    locked.store(false, Ordering::SeqCst);
    let view = api.finished(second).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    let view = api.finished(first).await?;
    assert_eq!(view["outcome"], "infra_error", "{view}");
    let error = view["untrusted"]["error"].as_str().unwrap_or_default();
    assert!(error.contains(&format!("job {second} ")), "{error}");
    assert_eq!(prompts(&cluster).len(), 1);

    let (status, body) = go_on(&cluster, first, json!({})).await?;
    assert_eq!(status, 201, "{body}");
    let view = api.finished(id(&body["job"])).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(ran(&cluster, id(&view["setup"]["job"])).await?, ["one"]);
    cluster.shutdown().await
}

/// Stopping the job stops its steps with everything they started, and the other way round.
#[tokio::test]
async fn a_job_and_its_steps_are_stopped_together() -> TestResult {
    let (cluster, dir) = unlocked().await?;
    let api = cluster.api()?;
    let test_node = test_node!().to_string_lossy().into_owned();
    let mut last = 0;
    for stop_the_setup in [false, true] {
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let (held, go) = (path(&format!("held-{stop_the_setup}")), path("never"));
        let steps = json!([
            step("hold", &[&test_node, "hold", &held, &go]),
            step("next", &["git", "init", "--quiet", "next"]),
        ]);
        let more = json!({ "setup": { "steps": steps } });
        let job = api.dispatch(TEST_AGENT, "Test it.", &dir, more).await?;
        eventually(WAIT, || async { Path::new(&held).exists().then_some(()) }).await?;
        let setup = id(&api.job(job).await?["setup"]["job"]);
        let pid: u32 = cluster.node_db()?.query_row(
            "SELECT pid FROM launches WHERE job = ?1",
            [i64::try_from(setup)?],
            |r| r.get(0),
        )?;
        assert!(running_process(pid).is_some());
        let stopped = if stop_the_setup { setup } else { job };
        let by = json!({ "by": { "kind": "cli" } });
        let path = format!("/api/v1/jobs/{stopped}/stop");
        let (status, body) = api.post(&path, &by).await?;
        assert_eq!(status, 200, "{body}");
        for one in [job, setup] {
            let view = api.finished(one).await?;
            assert_eq!(view["outcome"], "stopped", "{view}");
        }
        eventually(WAIT, || async {
            running_process(pid).is_none().then_some(())
        })
        .await?;
        assert!(!dir.join("next").exists());
        assert!(prompts(&cluster).is_empty());
        last = job;
    }
    // Its steps have not passed, so they come first when it goes on.
    std::fs::write(dir.join("never"), "")?;
    let (status, body) = go_on(&cluster, last, json!({})).await?;
    assert_eq!(status, 201, "{body}");
    let view = api.finished(id(&body["job"])).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    let setup = id(&view["setup"]["job"]);
    assert_eq!(ran(&cluster, setup).await?, ["hold", "next"]);
    cluster.shutdown().await
}

/// What no node could run is said at once; a program that is missing or a timeout ends the job
/// with the reason.
#[tokio::test]
async fn bad_steps_are_refused_and_missing_programs_named() -> TestResult {
    let (cluster, dir) = unlocked().await?;
    let api = cluster.api()?;
    let git = || step("x", &["git", "--version"]);
    let mut outside = git();
    outside["dir"] = json!("../other");
    let other = api.dispatch(TEST_AGENT, "Run.", &dir, json!({})).await?;
    for (setup, what) in [
        (json!({}), "steps"),
        (json!({ "steps": [step("x", &[])] }), "name a program"),
        (json!({ "steps": [outside] }), "`dir`"),
        (json!({ "steps": [git()], "of": 1 }), "either"),
        (json!({ "of": other }), "no setup"),
        (json!({ "steps": [git()], "timeoutS": 0 }), "timeout"),
        (json!({ "steps": vec![git(); 33] }), "at most 32"),
    ] {
        let body = json!({
            "agent": TEST_AGENT, "prompt": "Run.", "dispatcher": { "kind": "cli" },
            "workspace": { "kind": "directory", "path": dir }, "setup": setup,
        });
        let (status, answer) = api.post("/api/v1/jobs", &body).await?;
        assert_eq!(status, 400, "{setup}: {answer}");
        let said = answer["message"].as_str().unwrap_or_default();
        assert!(said.contains(what), "{setup}: {said}");
    }

    let more = json!({ "setup": { "steps": [git(), step("y", &["no-such-program-anywhere"])] } });
    let job = api.dispatch(TEST_AGENT, "Run.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(view["verdict"], "blocked", "{view}");
    let message = view["untrusted"]["finalMessage"]
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("step 2 of 2 (y)") && message.contains("no-such-program-anywhere"),
        "{message}"
    );

    let test_node = test_node!().to_string_lossy().into_owned();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let hold = step("hold", &[&test_node, "hold", &path("held"), &path("go")]);
    let more = json!({ "setup": { "steps": [hold], "timeoutS": 1 } });
    let job = api.dispatch(TEST_AGENT, "Run.", &dir, more).await?;
    let view = api.finished(job).await?;
    assert_eq!(view["outcome"], "infra_error", "{view}");
    let error = view["untrusted"]["error"].as_str().unwrap_or_default();
    assert!(error.contains("ended as timeout"), "{error}");
    cluster.shutdown().await
}
