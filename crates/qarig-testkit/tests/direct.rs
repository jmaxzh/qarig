//! Working on a machine with commands instead of an agent (ADR 0042), end to end: checks whose
//! results the caller gives, and a device that stays with the caller between two commands.

use std::path::PathBuf;

use qarig_protocol::ids::ResourceName;
use qarig_testkit::{
    Api, TEST_AGENT, TestCluster, TestResult, fake_codex, hub_config, write_fake_codex_scenario,
};
use serde_json::{Value, json};

struct Fixture {
    cluster: TestCluster,
    dir: PathBuf,
}

impl Fixture {
    async fn start() -> TestResult<Self> {
        let cluster =
            TestCluster::start_with_node(&fake_codex!(), hub_config()?, |options, codex_home| {
                write_fake_codex_scenario(codex_home, "success").unwrap_or_else(|e| panic!("{e}"));
                options.config.policy.allow_commands = true;
                options.config.policy.allow_commands_on_hub = true;
                for name in ["phone", "tablet"] {
                    let device = toml::from_str("description = \"a device\"");
                    options.config.resources.insert(
                        ResourceName::new(name),
                        device.unwrap_or_else(|e| panic!("{e}")),
                    );
                }
            })
            .await?;
        cluster.node_online().await?;
        let dir = cluster.workspace().join("repo");
        std::fs::create_dir_all(&dir)?;
        let dir = qarig_platform::paths::plain(&qarig_platform::paths::resolve(&dir)?);
        Ok(Self { cluster, dir })
    }

    fn api(&self) -> TestResult<Api> {
        self.cluster.api()
    }

    async fn run(&self, more: Value) -> TestResult<(u16, Value)> {
        let mut body = json!({ "dispatcher": { "kind": "cli" }, "command": ["git", "--version"] });
        if more.get("in").is_none() {
            body["node"] = json!("local");
            body["workspace"] = json!({ "kind": "directory", "path": self.dir });
        }
        if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
            body.extend(more.clone());
        }
        self.api()?.post("/api/v1/commands", &body).await
    }

    async fn started(&self, more: Value) -> TestResult<u64> {
        let (status, body) = self.run(more).await?;
        assert_eq!(status, 201, "{body}");
        Ok(body["job"].as_u64().ok_or("no job")?)
    }

    /// Runs a command and waits for its end.
    async fn ran(&self, more: Value) -> TestResult<(u64, Value)> {
        let job = self.started(more).await?;
        Ok((job, self.api()?.finished(job).await?))
    }

    async fn conclude(&self, job: u64, check: &str, body: Value) -> TestResult<(u16, Value)> {
        let path = format!("/api/v1/jobs/{job}/checks/{check}/review");
        self.api()?.post(&path, &body).await
    }

    async fn queued(&self, job: u64) -> TestResult<Value> {
        self.api()?
            .job_until(job, |view| !view["waitingFor"].is_null())
            .await
    }

    async fn resource(&self, name: &str) -> TestResult<Value> {
        let nodes = self.api()?.get("/api/v1/nodes").await?;
        let found = nodes[0]["resources"].as_array().into_iter().flatten();
        Ok(found
            .into_iter()
            .find(|r| r["name"] == name)
            .cloned()
            .ok_or("no such resource")?)
    }

    /// Makes what is held due, as if its time had passed.
    fn time_passes(&self) -> TestResult {
        let hub = rusqlite::Connection::open(self.cluster.data_dir().join("qarig.db"))?;
        hub.busy_timeout(std::time::Duration::from_secs(10))?;
        hub.execute("UPDATE holds SET expires_at_ms = 1", [])?;
        Ok(())
    }
}

/// How a command ended says nothing about its checks: the caller does, with what it left out and
/// the files that show it, also those of a later command.
#[tokio::test]
async fn the_caller_says_what_a_command_found() -> TestResult {
    let f = Fixture::start().await?;
    let write = |file: &str| json!(["git", "config", "--file", file, "a.round", "1"]);
    let (first, view) = f
        .ran(json!({
            "command": write("{out}/r.ini"), "save": ["{out}/r.ini"],
            "checks": [{ "id": "A1", "title": "It writes" }, { "id": "A2", "title": "It reads" }],
        }))
        .await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(view["untrusted"]["verdictSummary"], "exit code 0");
    assert_eq!(view["verdict"], "blocked", "{view}");
    assert_eq!(view["checks"]["notTested"], 2, "{view}");
    assert_eq!(view["checks"]["verdict"], "blocked", "{view}");

    let (second, _) = f
        .ran(json!({ "in": first, "command": write("{out}/s.ini"), "save": ["{out}/s.ini"] }))
        .await?;
    for job in [first, second] {
        f.api()?
            .job_until(job, |view| view["saved"][0]["state"] == "available")
            .await?;
    }

    // What was left out has to be said, and a file has to be there.
    let (status, error) = f
        .conclude(
            first,
            "A1",
            json!({ "status": "passed", "reason": "it did" }),
        )
        .await?;
    assert_eq!(
        (status, &error["field"]),
        (400, &json!("untested")),
        "{error}"
    );
    let (status, error) = f
        .conclude(
            first,
            "A1",
            json!({ "status": "passed", "reason": "it did", "untested": "",
                    "evidence": [{ "path": "x.ini" }] }),
        )
        .await?;
    assert_eq!(status, 400, "{error}");
    let why = error["message"].as_str().unwrap_or_default();
    assert!(why.contains("only: r.ini"), "{why}");
    let (other, _) = f.ran(json!({})).await?;
    let (status, _) = f
        .conclude(
            first,
            "A1",
            json!({ "status": "failed", "reason": "no", "evidence": [{ "path": "r.ini", "job": other }] }),
        )
        .await?;
    assert_eq!(status, 400);
    let (status, _) = f
        .conclude(first, "A9", json!({ "status": "failed", "reason": "no" }))
        .await?;
    assert_eq!(status, 404);

    let (status, report) = f
        .conclude(
            first,
            "A1",
            json!({ "status": "passed", "reason": "the file has the round", "untested": "a second round",
                    "evidence": [{ "path": "r.ini", "description": "round 1" },
                                 { "path": "s.ini", "job": second }] }),
        )
        .await?;
    assert_eq!(status, 200, "{report}");
    let check = &report["checks"][0];
    assert_eq!(check["status"], "passed", "{check}");
    assert_eq!(check["partly"], true, "{check}");
    assert_eq!(check["untrustedObservation"], "the file has the round");
    assert_eq!(check["untrustedUntested"], "a second round");
    let evidence = check["evidence"].as_array().ok_or("no evidence")?;
    assert_eq!(evidence.len(), 2, "{check}");
    assert!(
        evidence.iter().all(|e| e["state"] == "available"),
        "{check}"
    );
    assert_eq!(evidence[0]["untrustedDescription"], "round 1");

    // The verdict follows once nothing is open.
    let whole = |reason: &str| json!({ "status": "passed", "reason": reason, "untested": "" });
    f.conclude(first, "A1", whole("two rounds")).await?;
    let (_, report) = f.conclude(first, "A2", whole("it reads")).await?;
    assert_eq!(report["counts"]["verdict"], "passed", "{report}");
    assert_eq!(report["counts"]["passed"], 2, "{report}");
    let view = f.api()?.get(&format!("/api/v1/jobs/{first}")).await?;
    assert_eq!(view["verdict"], "passed", "{view}");
    f.cluster.shutdown().await
}

/// Between two commands the device stays with whoever holds it, and goes to the next in line when
/// they let go or do not come back.
#[tokio::test]
async fn a_device_stays_with_the_commands_that_go_on() -> TestResult {
    let f = Fixture::start().await?;
    let (status, error) = f.run(json!({ "hold": true })).await?;
    assert_eq!((status, &error["field"]), (400, &json!("hold")), "{error}");

    let (first, view) = f
        .ran(json!({ "resources": ["phone"], "hold": true }))
        .await?;
    assert_eq!(view["hold"]["resources"], json!(["phone"]), "{view}");
    assert!(view["hold"]["until"].is_string(), "{view}");
    let phone = f.resource("phone").await?;
    assert_eq!(phone["heldBy"], first, "{phone}");
    assert!(phone["heldUntil"].is_string(), "{phone}");

    // Others wait, agents too; what needs another device does not.
    let other = f.started(json!({ "resources": ["phone"] })).await?;
    let (status, agent) = f
        .api()?
        .post(
            "/api/v1/jobs",
            &json!({ "agent": TEST_AGENT, "prompt": "Go.", "dispatcher": { "kind": "cli" },
                     "workspace": { "kind": "directory", "path": f.dir },
                     "requires": { "resources": ["phone"] } }),
        )
        .await?;
    assert_eq!(status, 201, "{agent}");
    let waiting = f.queued(other).await?;
    assert_eq!(waiting["waitingFor"]["reason"], "resource", "{waiting}");
    assert_eq!(waiting["waitingFor"]["heldBy"], first, "{waiting}");
    f.ran(json!({ "resources": ["tablet"] })).await?;

    // The next one passes them, and has the device although it does not name it.
    let (second, view) = f.ran(json!({ "in": first })).await?;
    assert_eq!(view["hold"]["resources"], json!(["phone"]), "{view}");
    let before = f.api()?.get(&format!("/api/v1/jobs/{first}")).await?;
    assert!(before["hold"].is_null(), "{before}");
    assert_eq!(f.queued(other).await?["waitingFor"]["heldBy"], second);

    // Let go of by any of them; what goes on afterwards does not take it again.
    let release = format!("/api/v1/jobs/{first}/release");
    let (status, released) = f.api()?.post(&release, &json!({})).await?;
    assert_eq!(
        (status, &released["changed"]),
        (200, &json!(true)),
        "{released}"
    );
    f.api()?.finished(other).await?;
    f.api()?
        .finished(agent["job"].as_u64().ok_or("no job")?)
        .await?;
    let (_, again) = f.api()?.post(&release, &json!({})).await?;
    assert_eq!(again["changed"], false, "{again}");
    let (_, view) = f.ran(json!({ "in": second })).await?;
    assert!(view["hold"].is_null(), "{view}");

    // Nobody comes back.
    let (third, _) = f
        .ran(json!({ "resources": ["phone"], "hold": true }))
        .await?;
    let next = f.started(json!({ "resources": ["phone"] })).await?;
    assert_eq!(f.queued(next).await?["waitingFor"]["heldBy"], third);
    f.time_passes()?;
    f.api()?.finished(next).await?;
    assert!(f.resource("phone").await?["heldBy"].is_null());
    // Whoever comes back too late waits like everybody else, and then has it again.
    let (_, late) = f.ran(json!({ "in": third })).await?;
    assert_eq!(late["hold"]["resources"], json!(["phone"]), "{late}");
    f.cluster.shutdown().await
}

/// Whether the program [`starts_a_program`] started runs: whether it goes on writing.
async fn beats(f: &Fixture) -> bool {
    let size = || std::fs::metadata(f.dir.join("beat")).map_or(0, |m| m.len());
    let before = size();
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if size() > before {
            return true;
        }
    }
    false
}

/// A command that ends and leaves a program running that writes to `beat`, again and again.
fn starts_a_program(f: &Fixture) -> TestResult<Value> {
    Ok(if cfg!(windows) {
        std::fs::write(
            f.dir.join("on.ps1"),
            "while ($true) { [IO.File]::AppendAllText(\"$PSScriptRoot\\beat\", 'x'); Start-Sleep -Milliseconds 50 }",
        )?;
        json!([
            "powershell",
            "-NoProfile",
            "-Command",
            "Start-Process -NoNewWindow powershell -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','on.ps1'; \
             while (-not (Test-Path beat)) { Start-Sleep -Milliseconds 50 }"
        ])
    } else {
        json!([
            "sh",
            "-c",
            "(while :; do printf x >> beat; sleep 0.05; done) & while [ ! -e beat ]; do sleep 0.05; done"
        ])
    })
}

/// What a command opened is there for the next one as long as the device is kept, and a job that
/// wants the machine to itself waits for it.
#[tokio::test]
async fn a_program_stays_open_with_the_device() -> TestResult {
    let f = Fixture::start().await?;
    let program = starts_a_program(&f)?;
    let (first, view) = f
        .ran(
            json!({ "command": program, "resources": ["phone"], "hold": true,
                     "checks": [{ "id": "A1", "title": "It opens" }] }),
        )
        .await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert!(beats(&f).await);
    let alone = f.started(json!({ "alone": true })).await?;
    let waiting = f.queued(alone).await?;
    assert_eq!(waiting["waitingFor"]["reason"], "resource", "{waiting}");
    assert_eq!(waiting["waitingFor"]["heldBy"], first, "{waiting}");

    let (second, view) = f.ran(json!({ "in": first })).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert!(beats(&f).await);

    // The checks are the first one's.
    let body = json!({ "status": "failed", "reason": "no" });
    let (status, error) = f.conclude(second, "A1", body).await?;
    assert_eq!(status, 400, "{error}");
    let why = error["message"].as_str().unwrap_or_default();
    assert!(why.contains(&format!("#{first}")), "{why}");

    let release = format!("/api/v1/jobs/{second}/release");
    f.api()?.post(&release, &json!({})).await?;
    f.api()?.finished(alone).await?;
    assert!(!beats(&f).await);
    f.cluster.shutdown().await
}
