//! Heavy work on another machine as if it ran here (ADR 0041): `qarig run --local`, the next round in
//! the same directory, and what the command changed back in the checkout. Through the real binary and
//! `qarig mcp`, against a hub and a node in a process of its own, with real git repositories.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use qarig_protocol::config::RepoDef;
use qarig_protocol::ids::RepoName;
use qarig_testkit::{
    NodeProcess, TEST_AGENT, TestCluster, TestResult, eventually, hub_config, node_config,
    workspace_binary, write_fake_codex_script,
};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};

fn qarig() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qarig"))
}

struct Fixture {
    cluster: TestCluster,
    base: PathBuf,
    /// The checkout here.
    dev: PathBuf,
    config: PathBuf,
}

impl Fixture {
    /// Here is `dev`, a clone of `app.git`; the machine's owner has another one, registered as `app`.
    async fn start() -> TestResult<(Self, NodeProcess)> {
        let fake_codex = workspace_binary(&qarig(), "fake-codex")?;
        let mut hub = hub_config()?;
        hub.hub.room_bytes = 0;
        let cluster = TestCluster::start_hub_only(&fake_codex, hub).await?;
        cluster.write_client_config()?;
        let base = std::fs::canonicalize(cluster.workspace().join(".."))?;
        let base = qarig_platform::paths::plain(&base);
        let config = base.join("gitconfig");
        std::fs::write(
            &config,
            "[user]\n\tname = Test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n\
             [core]\n\tautocrlf = false\n",
        )?;
        let f = Self {
            dev: base.join("dev"),
            cluster,
            base,
            config,
        };
        f.git(&f.base, &["init", "--quiet", "--bare", "app.git"])?;
        let remote = f.base.join("app.git").to_string_lossy().replace('\\', "/");
        f.git(&f.base, &["clone", "--quiet", &remote, "dev"])?;
        std::fs::create_dir(f.dev.join("web"))?;
        f.write(".gitignore", "out/\n")?;
        f.write("a.txt", "a\n")?;
        f.write("web/b.ini", "[x]\n\ty = 0\n")?;
        f.git(&f.dev, &["add", "."])?;
        f.git(&f.dev, &["commit", "--quiet", "-m", "pushed"])?;
        f.git(&f.dev, &["push", "--quiet", "origin", "HEAD:main"])?;
        f.git(&f.dev, &["fetch", "--quiet"])?;
        f.git(&f.base, &["clone", "--quiet", &remote, "app"])?;

        let mut node = node_config(&f.cluster.workspace());
        node.node.worktree_root = Some(f.base.join("wt"));
        node.policy.allow_commands = true;
        node.policy.allow_commands_on_hub = true;
        let path = f.base.join("app");
        node.repos.insert(RepoName::new("app"), RepoDef { path });
        let file = f.cluster.node_data_dir().join("node.toml");
        std::fs::write(file, toml::to_string(&node)?)?;
        let program = workspace_binary(&qarig(), "test-node")?;
        let node = f.cluster.spawn_node_with(&program, &f.env())?;
        f.cluster.node_online().await?;
        Ok((f, node))
    }

    fn env(&self) -> [(&'static str, &Path); 2] {
        [
            ("GIT_CONFIG_GLOBAL", self.config.as_path()),
            ("GIT_CONFIG_NOSYSTEM", Path::new("1")),
        ]
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> TestResult<String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .envs(self.env())
            .output()?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(format!("git {args:?}: {error}").into());
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned())
    }

    fn write(&self, path: &str, text: &str) -> TestResult {
        Ok(std::fs::write(self.dev.join(path), text)?)
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.dev.join(path)).ok()
    }

    /// Runs the CLI in a directory of the checkout.
    fn cli(&self, dir: &str, args: &[&str]) -> TestResult<Output> {
        Ok(Command::new(qarig())
            .args(args)
            .current_dir(self.dev.join(dir))
            .envs(self.env())
            .env("QARIG_HOME", self.cluster.data_dir())
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("QARIG_JOB_ID")
            .output()?)
    }

    fn json(&self, dir: &str, args: &[&str]) -> TestResult<Value> {
        let args: Vec<&str> = ["--json"].iter().chain(args).copied().collect();
        let output = self.cli(dir, &args)?;
        serde_json::from_slice(&output.stdout).map_err(|e| {
            let error = String::from_utf8_lossy(&output.stderr);
            format!("{args:?}: {e}: {error}").into()
        })
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn paths(changes: &Value) -> Vec<(&str, &str)> {
    changes["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| Some((file["path"].as_str()?, file["change"].as_str()?)))
        .collect()
}

/// A command on code that is not committed, in the directory it was called in, on a machine the hub chose;
/// what it changed is listed, then written here on request; the next round runs in the same
/// directory on the code as it is then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rounds_on_another_machine_are_like_rounds_here() -> TestResult {
    let (f, mut node) = Fixture::start().await?;
    f.write("a.txt", "not committed\n")?;
    f.write("web/new.txt", "new\n")?;
    let status = f.git(&f.dev, &["status", "--porcelain"])?;
    let first = f.cli(
        "web",
        &[
            "run", "--local", "--", "git", "config", "--file", "b.ini", "x.y", "1",
        ],
    )?;
    let (out, err) = (text(&first.stdout), text(&first.stderr));
    assert_eq!(first.status.code(), Some(0), "{out}{err}");
    assert!(err.contains("on local: "), "{err}");
    for part in [
        "it changed 1 file: web/b.ini",
        "qarig apply 1",
        "qarig run --in 1 --local",
    ] {
        assert!(out.contains(part), "{part}: {out}");
    }
    // Nothing changed here until it is asked for.
    assert_eq!(f.git(&f.dev, &["status", "--porcelain"])?, status);
    let seen = f.json(
        "",
        &["run", "--in", "1", "--", "git", "status", "--porcelain"],
    )?;
    let there = seen["untrusted"]["finalMessage"]
        .as_str()
        .unwrap_or_default();
    for line in [" M a.txt", " M b.ini", "?? new.txt"] {
        let line = line
            .replace(" M b.ini", " M web/b.ini")
            .replace("new.txt", "web/new.txt");
        assert!(
            there
                .replace("../", "")
                .contains(line.trim_start_matches(' ')),
            "{line}: {there}"
        );
    }

    let applied = f.json("web", &["apply", "1"])?;
    assert_eq!(applied["written"], json!(["web/b.ini"]), "{applied}");
    assert_eq!(f.read("web/b.ini").as_deref(), Some("[x]\n\ty = 1\n"));
    assert_eq!(f.read("a.txt").as_deref(), Some("not committed\n"));
    // The files as they were before are kept.
    let before = applied["before"].as_str().unwrap_or_default();
    f.git(&f.base, &["clone", "--quiet", "app.git", "restored"])?;
    let restored = f.base.join("restored");
    f.git(
        &restored,
        &[
            "fetch",
            "--quiet",
            before,
            "refs/qarig/snapshot:refs/heads/before",
        ],
    )?;
    assert_eq!(
        f.git(&restored, &["show", "before:web/b.ini"])?,
        "[x]\n\ty = 0"
    );
    // Again: it is there already.
    assert_eq!(f.json("", &["apply", "1"])?["written"], json!([]));

    // The next round, from another directory, with what it changes written here at once.
    f.write("a.txt", "second\n")?;
    let next = [
        "run", "--in", "1", "--local", "--apply", "--", "git", "config", "--file", "made.ini",
        "z.z", "2",
    ];
    let second = f.json("", &next)?;
    assert_eq!(second["verdict"], "passed", "{second}");
    assert_eq!(paths(&second["codeChanges"]), [("made.ini", "added")]);
    assert_eq!(
        second["applied"]["written"],
        json!(["made.ini"]),
        "{second}"
    );
    assert_eq!(f.read("made.ini").as_deref(), Some("[z]\n\tz = 2\n"));
    let dir = |job: &Value| PathBuf::from(job["workingDirectory"].as_str().unwrap_or_default());
    assert_eq!(
        std::fs::read_to_string(dir(&second).join("a.txt"))?,
        "second\n"
    );
    assert_eq!(second["commit"].as_str().map(str::len), Some(40));

    // Changed on both sides: nothing is written, and it says which.
    let third = f.json(
        "",
        &[
            "run", "--in", "2", "--local", "--", "git", "config", "--file", "made.ini", "z.z", "3",
        ],
    )?;
    assert_eq!(third["codeChanges"]["count"], 1, "{third}");
    f.write("made.ini", "mine\n")?;
    let refused = f.cli("", &["apply", &third["id"].to_string()])?;
    assert_eq!(refused.status.code(), Some(4), "{}", text(&refused.stderr));
    assert!(text(&refused.stderr).contains("made.ini"));
    assert_eq!(f.read("made.ini").as_deref(), Some("mine\n"));

    // A command that throws away what is not committed throws nothing away here.
    let undone = f.json(
        "",
        &[
            "run",
            "--in",
            "3",
            "--local",
            "--apply",
            "--",
            "git",
            "stash",
            "--include-untracked",
        ],
    )?;
    let why = undone["applyError"].as_str().unwrap_or_default();
    assert!(why.contains("undid a change of yours"), "{undone}");
    assert_eq!(f.read("a.txt").as_deref(), Some("second\n"));
    assert_eq!(f.read("web/new.txt").as_deref(), Some("new\n"));

    // Nobody pushes from there; whoever reads the output learns what to do.
    let remote = f.git(&f.base.join("app.git"), &["for-each-ref"])?;
    let pushed = f.cli(
        "",
        &[
            "run", "--in", "4", "--local", "--", "git", "push", "origin", "HEAD:x",
        ],
    )?;
    assert_eq!(pushed.status.code(), Some(128), "{}", text(&pushed.stdout));
    let err = text(&pushed.stderr);
    assert!(
        err.contains("push here") && err.contains("split it"),
        "{err}"
    );
    assert_eq!(f.git(&f.base.join("app.git"), &["for-each-ref"])?, remote);
    node.stop(Duration::from_secs(30))?;
    f.cluster.shutdown().await
}

/// Code that was never pushed is still on the hub when the directory with it was removed: an agent goes on
/// with it. What an agent changed in it is not in a directory made again, so that is not done without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_goes_on_with_code_nobody_pushed_after_its_directory_was_removed() -> TestResult {
    let (f, mut node) = Fixture::start().await?;
    let codex = f.cluster.codex_home();
    f.write("a.txt", "not pushed\n")?;
    let mut jobs = Vec::new();
    let dispatch = [
        "dispatch", "--agent", TEST_AGENT, "--repo", "app", "--local",
    ];
    for script in [
        json!([[{ "final": "looked" }]]),
        json!([[{ "write": "web/b.ini", "text": "changed" }, { "final": "changed it" }]]),
    ] {
        write_fake_codex_script(&codex, script)?;
        let sent = f.json("", &[&dispatch[..], &["--prompt", "Look."]].concat())?;
        let id = sent["job"].as_u64().ok_or("no job")?;
        let view = f.cluster.api()?.finished(id).await?;
        assert_eq!(view["outcome"], "completed", "{view}");
        let dir = PathBuf::from(view["workingDirectory"].as_str().unwrap_or_default());
        jobs.push((id.to_string(), dir));
    }
    node.stop(Duration::from_secs(30))?;
    const WEEK: i64 = 8 * 24 * 3600 * 1000;
    let db = rusqlite::Connection::open(f.cluster.node_data_dir().join("node.db"))?;
    db.execute("UPDATE launches SET ended_at_ms = ended_at_ms - ?1", [WEEK])?;
    drop(db);
    let hub = rusqlite::Connection::open(f.cluster.data_dir().join("qarig.db"))?;
    hub.busy_timeout(Duration::from_secs(30))?;
    hub.execute(
        "UPDATE jobs SET finished_at_ms = finished_at_ms - ?1",
        [WEEK],
    )?;
    drop(hub);
    let [config, no_system] = f.env();
    let env = [
        config,
        no_system,
        ("TEST_NODE_CLEANUP_MS", Path::new("300")),
    ];
    let program = workspace_binary(&qarig(), "test-node")?;
    let mut node = f.cluster.spawn_node_with(&program, &env)?;
    f.cluster.node_online().await?;
    let api = f.cluster.api()?;
    eventually(Duration::from_secs(60), || async {
        let nodes = api.get("/api/v1/nodes").await.ok()?;
        let gone = jobs.iter().all(|(_, dir)| !dir.exists());
        (gone && nodes.to_string().contains("\"usedBytes\":0")).then_some(())
    })
    .await
    .map_err(|e| {
        let kept = qarig_node::kept_directories(&f.cluster.node_data_dir());
        format!("{e}: {jobs:?}; kept: {kept:?}")
    })?;

    let (looked, dir) = &jobs[0];
    write_fake_codex_script(&codex, json!([[{ "final": "looked again" }]]))?;
    let output = f.cli("", &["continue", looked, "--prompt", "And now?"])?;
    let said = text(&output.stdout) + &text(&output.stderr);
    assert!(output.status.success(), "{said}");
    assert!(
        said.contains("made again with the code sent along"),
        "{said}"
    );
    let view = api.finished(3).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(
        view["workingDirectory"].as_str().map(Path::new),
        Some(dir.as_path())
    );
    assert_eq!(std::fs::read_to_string(dir.join("a.txt"))?, "not pushed\n");
    assert_eq!(view["local"]["changedFiles"][0], "a.txt", "{view}");

    let (changed, dir) = &jobs[1];
    let output = f.cli("", &["continue", changed, "--prompt", "And now?"])?;
    let said = text(&output.stderr);
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains(&format!("`qarig changes {changed}`")),
        "{said}"
    );
    let shown = text(&f.cli("", &["changes", changed])?.stdout);
    assert!(
        shown.contains("it changed") && shown.contains(&format!("qarig apply {changed}")),
        "{shown}"
    );
    // With the code as it is here now it is clear what is meant.
    let output = f.cli(
        "",
        &["continue", changed, "--local", "--prompt", "And now?"],
    )?;
    assert!(output.status.success(), "{}", text(&output.stderr));
    let view = api.finished(4).await?;
    assert_eq!(view["outcome"], "completed", "{view}");
    assert_eq!(std::fs::read_to_string(dir.join("a.txt"))?, "not pushed\n");
    node.stop(Duration::from_secs(30))?;
    f.cluster.shutdown().await
}

/// What is asked for that cannot be is refused before anything runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_cannot_be_is_refused() -> TestResult {
    let (f, mut node) = Fixture::start().await?;
    let refused = |dir: &str, args: &[&str], part: &str| -> TestResult {
        let output = f.cli(dir, args)?;
        let err = text(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(err.contains(part), "{args:?}: {err}");
        Ok(())
    };
    // No machine has it.
    refused(
        "",
        &["run", "--local", "--repo", "other", "--", "git", "status"],
        "no repo `other`",
    )?;
    // A directory git knows nothing of does not go along.
    std::fs::create_dir(f.dev.join("empty"))?;
    refused(
        "empty",
        &["run", "--local", "--", "git", "status"],
        "does not go along",
    )?;
    // The owner's checkout is not replaced.
    f.json("", &["run", "--repo", "app", "--", "git", "status"])?;
    let last = f.json("", &["status"])?;
    let last = last["jobs"][0]["id"].to_string();
    refused(
        "",
        &["run", "--in", &last, "--local", "--", "git", "status"],
        "machine's owner",
    )?;
    // Nothing went along with it.
    refused(
        "",
        &["apply", &last],
        "did not run with code of this machine",
    )?;
    // Another branch now.
    f.write("a.txt", "x\n")?;
    let job = f.json(
        "",
        &["run", "--local", "--", "git", "checkout", "--", "a.txt"],
    )?;
    f.git(&f.dev, &["switch", "--quiet", "-c", "other"])?;
    refused(
        "",
        &["apply", &job["id"].to_string()],
        "another commit or branch",
    )?;
    node.stop(Duration::from_secs(30))?;
    f.cluster.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_orchestrator_runs_its_checkout_elsewhere_through_mcp() -> TestResult {
    let (f, mut node) = Fixture::start().await?;
    f.write("a.txt", "not committed\n")?;
    let command = tokio::process::Command::new(qarig()).configure(|cmd| {
        cmd.arg("mcp")
            .env("QARIG_HOME", f.cluster.data_dir())
            .envs(f.env())
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("QARIG_JOB_ID");
    });
    let client = ().serve(TokioChildProcess::new(command)?).await?;
    let call = async |arguments: Value| -> TestResult<Value> {
        let arguments = arguments.as_object().cloned().unwrap_or_default();
        let params = CallToolRequestParams::new("run_command").with_arguments(arguments);
        let result = client.call_tool(params).await?;
        let text = result.content.iter().find_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        });
        Ok(serde_json::from_str(&text.ok_or("no text")?)?)
    };
    let web = f.dev.join("web").to_string_lossy().into_owned();
    let first = call(json!({
        "repo": "app", "local": web, "apply": true,
        "command": ["git", "config", "--file", "b.ini", "x.y", "1"],
    }))
    .await?;
    assert!(
        first["chosen"]
            .as_str()
            .is_some_and(|c| c.starts_with("local: ")),
        "{first}"
    );
    assert_eq!(first["applied"]["written"], json!(["web/b.ini"]), "{first}");
    assert_eq!(f.read("web/b.ini").as_deref(), Some("[x]\n\ty = 1\n"));
    let second = call(json!({
        "in": first["id"], "local": web, "command": ["git", "push"],
    }))
    .await?;
    assert_eq!(second["verdict"], "failed", "{second}");
    assert!(
        second["advice"]
            .as_str()
            .is_some_and(|a| a.contains("split it")),
        "{second}"
    );
    assert_eq!(second["codeChanges"]["count"], 0, "{second}");
    client.cancel().await?;
    node.stop(Duration::from_secs(30))?;
    f.cluster.shutdown().await
}
