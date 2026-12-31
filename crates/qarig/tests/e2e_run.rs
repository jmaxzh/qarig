//! `qarig run` with files in and out, and going on in the same directory, through the real binary
//! and through `qarig mcp`, against a hub with a node.

use std::path::{Path, PathBuf};
use std::process::Output;

use qarig_testkit::{TestCluster, TestResult, hub_config, workspace_binary};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};

fn qarig(home: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_qarig"));
    command
        .env("QARIG_HOME", home)
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("QARIG_JOB_ID")
        .env_remove("RUST_LOG");
    command
}

struct Fixture {
    cluster: TestCluster,
    /// The directory on the machine the commands run in.
    work: String,
    /// The caller's own.
    here: tempfile::TempDir,
}

impl Fixture {
    async fn start() -> TestResult<Self> {
        let fake_codex = workspace_binary(Path::new(env!("CARGO_BIN_EXE_qarig")), "fake-codex")?;
        let cluster = TestCluster::start_with_node(&fake_codex, hub_config()?, |options, _| {
            options.config.policy.allow_commands = true;
            options.config.policy.allow_commands_on_hub = true;
            let phone = toml::from_str("description = \"a phone\"");
            options.config.resources.insert(
                qarig_protocol::ids::ResourceName::new("phone"),
                phone.unwrap_or_else(|e| panic!("{e}")),
            );
        })
        .await?;
        cluster.write_client_config()?;
        cluster.node_online().await?;
        let work = cluster.workspace().join("repo");
        std::fs::create_dir_all(&work)?;
        // As the node names it: the temporary directory may be behind a link or a short name.
        let work = qarig_platform::paths::plain(&qarig_platform::paths::resolve(&work)?);
        Ok(Self {
            work: work.to_string_lossy().into_owned(),
            cluster,
            here: tempfile::tempdir()?,
        })
    }

    async fn cli(&self, args: &[&str]) -> TestResult<Output> {
        Ok(qarig(&self.cluster.data_dir())
            .current_dir(self.here.path())
            .args(args)
            .output()
            .await?)
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.here.path().join(path)).ok()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

#[tokio::test]
async fn files_go_along_and_come_back_round_after_round() -> TestResult {
    let f = Fixture::start().await?;
    std::fs::write(f.here.path().join("übung 1.txt"), "hello\n")?;
    let first = f
        .cli(&[
            "run",
            "--node",
            "local",
            "--workspace",
            &f.work,
            "--file",
            "übung 1.txt",
            "--save",
            "{out}/r.ini",
            "--save",
            "{files}",
            "--out",
            "round 1",
            "--",
            "git",
            "config",
            "--file",
            "{out}/r.ini",
            "a.round",
            "1",
        ])
        .await?;
    let (out, err) = (text(&first.stdout), text(&first.stderr));
    assert_eq!(first.status.code(), Some(0), "{out}{err}");
    assert!(out.starts_with("exit code 0"), "{out}");
    assert!(out.contains("saved: ") && err.is_empty(), "{out}{err}");
    assert_eq!(
        f.read("round 1/r.ini").as_deref(),
        Some("[a]\n\tround = 1\n")
    );
    assert_eq!(
        f.read("round 1/files/übung 1.txt").as_deref(),
        Some("hello\n")
    );

    // The next round fails: its exit code counts, what it has comes back, what it has not is
    // said, and the result of the round before does not pass for its own.
    let second = f
        .cli(&[
            "run",
            "--in",
            "#1",
            "--save",
            "{out}/r.ini",
            "--save",
            "{files}/übung 1.txt",
            "--out",
            "round 2",
            "--",
            "git",
            "config",
            "--file",
            "{out:1}/r.ini",
            "--get",
            "no.such",
        ])
        .await?;
    let err = text(&second.stderr);
    assert_eq!(second.status.code(), Some(1), "{err}");
    assert_eq!(err, "not saved: {out}/r.ini: it does not exist\n");
    assert_eq!(f.read("round 2/r.ini"), None);
    assert_eq!(f.read("round 2/übung 1.txt").as_deref(), Some("hello\n"));

    // Not waited for: fetched later.
    let detached = f
        .cli(&[
            "run",
            "--in",
            "2",
            "--save",
            "{out}",
            "--detach",
            "--",
            "git",
            "config",
            "--file",
            "{out}/deep.ini",
            "a.round",
            "3",
        ])
        .await?;
    assert!(detached.status.success(), "{}", text(&detached.stderr));
    let report = f.cli(&["wait", "3", "--timeout", "60s"]).await?;
    assert!(report.status.success(), "{}", text(&report.stderr));
    let report = f.cli(&["report", "3", "--out", "late"]).await?;
    assert!(report.status.success(), "{}", text(&report.stderr));
    assert_eq!(
        f.read("late/deep.ini").as_deref(),
        Some("[a]\n\tround = 3\n")
    );
    assert_eq!(std::fs::read_dir(f.here.path().join("late"))?.count(), 1);
    let shown = text(&f.cli(&["report", "3"]).await?.stdout);
    assert!(shown.contains("available deep.ini (15 bytes)"), "{shown}");
    assert!(shown.contains("left on local: "), "{shown}");
    let shown = text(&f.cli(&["status", "3"]).await?.stdout);
    assert!(
        shown.contains("saved:     deep.ini (available)") && shown.contains("left:      "),
        "{shown}"
    );

    // Where the files cannot be written, the result of the command counts all the same.
    std::fs::write(f.here.path().join("taken"), "")?;
    let full = f
        .cli(&[
            "--json", "run", "--in", "3", "--save", "{files}", "--out", "taken", "--", "git",
            "config", "--get", "no.such",
        ])
        .await?;
    assert_eq!(full.status.code(), Some(1), "{}", text(&full.stderr));
    let view: Value = serde_json::from_slice(&full.stdout)?;
    assert_eq!(view["verdict"], "failed", "{view}");
    assert!(view["saved"][0]["notFetched"].is_string(), "{view}");

    // A version, a machine or a second place do not go with `--in`.
    for more in [["--ref", "main"], ["--node", "local"], ["--workspace", "x"]] {
        let args = [
            "run",
            "--in",
            "3",
            more[0],
            more[1],
            "--",
            "git",
            "--version",
        ];
        assert_eq!(f.cli(&args).await?.status.code(), Some(2), "{more:?}");
    }
    f.cluster.shutdown().await
}

/// The caller need not know which shell the machine has (ADR 0038).
#[tokio::test]
async fn a_script_goes_to_the_shell_of_the_machine() -> TestResult {
    let f = Fixture::start().await?;
    let run = async |more: &[&str]| {
        let place = ["run", "--node", "local", "--workspace", &f.work, "--shell"];
        f.cli(&[place.as_slice(), more].concat()).await
    };
    std::fs::write(f.here.path().join("a.txt"), "x")?;
    // Quotes, a pipe, a variable and a comment, the same in both shells.
    let script =
        r#"echo 'one "two"' | git hash-object --stdin; git hash-object "{files}/a.txt" # end"#;
    let ran = run(&["--file", "a.txt", "--", script]).await?;
    let out = text(&ran.stdout);
    assert_eq!(ran.status.code(), Some(0), "{out}{}", text(&ran.stderr));
    // git's name for a file that holds `x`.
    assert!(
        out.contains("c1b0730e0133447badcfd47fd144e254807b06e1"),
        "{out}"
    );
    // The exit code of the last program, not a shell's own.
    let failed = run(&[
        "--",
        "git --version; git config --get-regexp no.such.key; exit 7",
    ])
    .await?;
    assert_eq!(failed.status.code(), Some(7), "{}", text(&failed.stdout));
    let failed = run(&["--", "git --version; git no-such-command"]).await?;
    assert_eq!(failed.status.code(), Some(1), "{}", text(&failed.stdout));
    let failed = run(&["--", "git rev-parse --verify no-such-ref"]).await?;
    assert_eq!(failed.status.code(), Some(128), "{}", text(&failed.stdout));
    // git writes `Switched to ...` to stderr, and that is no failure.
    let noisy = "git init -q r; git -C r checkout -b other 2>&1";
    let ran = run(&["--", noisy]).await?;
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stdout));
    // A machine that does not exist is what is wrong, not its shell.
    let args = [
        "run",
        "--node",
        "nowhere",
        "--workspace",
        &f.work,
        "--shell",
        "--",
        "git",
    ];
    assert_eq!(f.cli(&args).await?.status.code(), Some(5));
    // Two arguments would have to be quoted for a shell the caller does not know.
    let two = run(&["--", "git", "--version"]).await?;
    assert_eq!(two.status.code(), Some(2), "{}", text(&two.stderr));
    f.cluster.shutdown().await
}

#[tokio::test]
async fn an_orchestrator_gets_the_files_with_the_result() -> TestResult {
    let f = Fixture::start().await?;
    let sent = f.here.path().join("a.txt");
    std::fs::write(&sent, "hello\n")?;
    let command = qarig(&f.cluster.data_dir()).configure(|cmd| {
        cmd.arg("mcp");
    });
    let client = ().serve(TokioChildProcess::new(command)?).await?;
    let call = async |name: &'static str, arguments: Value| -> TestResult<Value> {
        let arguments = arguments.as_object().cloned().ok_or("no object")?;
        let params = CallToolRequestParams::new(name).with_arguments(arguments);
        let result = client.call_tool(params).await?;
        match result.content.as_slice() {
            [ContentBlock::Text(text)] => Ok(serde_json::from_str(&text.text)?),
            other => Err(format!("expected one text block: {other:?}").into()),
        }
    };
    let ran = call(
        "run_command",
        json!({
            "node": "local", "workspace": { "kind": "directory", "path": f.work },
            "files": [sent], "save": ["{files}/a.txt", "none.txt"],
            "command": ["git", "hash-object", "{files}/a.txt"],
        }),
    )
    .await?;
    assert_eq!(ran["verdict"], "passed", "{ran}");
    let local = PathBuf::from(ran["saved"][0]["localPath"].as_str().unwrap_or_default());
    assert_eq!(std::fs::read_to_string(&local)?, "hello\n");
    assert_eq!(ran["saved"][1]["state"], "failed", "{ran}");
    assert_eq!(ran["saved"][1]["localPath"], Value::Null);

    // Of a command nobody waited for, the report brings them.
    let next = call(
        "run_command",
        json!({
            "in": ran["id"], "save": ["{out}/r.ini"], "wait_s": 0,
            "command": ["git", "config", "--file", "{out}/r.ini", "a.round", "2"],
        }),
    )
    .await?;
    let id = next["id"].as_u64().ok_or("no job")?;
    f.cluster
        .api()?
        .job_until(id, |view| view["saved"][0]["state"] == "available")
        .await?;
    let report = call("get_report", json!({ "job": id })).await?;
    let local = report["saved"][0]["localPath"].as_str().unwrap_or_default();
    assert_eq!(
        std::fs::read_to_string(local)?,
        "[a]\n\tround = 2\n",
        "{report}"
    );

    let both = call(
        "run_command",
        json!({ "in": id, "repo": "x", "command": ["git"] }),
    )
    .await?;
    assert_eq!(both["code"], "invalid_request", "{both}");
    client.cancel().await?;
    f.cluster.shutdown().await
}

/// The command line of whoever works there step by step: what is still to be said, saying it, and
/// letting go of the device.
#[tokio::test]
async fn the_caller_is_told_what_is_left_to_do() -> TestResult {
    let f = Fixture::start().await?;
    let place = ["--node", "local", "--workspace", &f.work];
    let args = [
        &["run"],
        &place[..],
        &["--check", "A1=It writes the round", "--resource", "phone"],
        &["--hold", "--save", "{out}/r.ini", "--"],
        &["git", "config", "--file", "{out}/r.ini", "a.round", "1"],
    ]
    .concat();
    let done = f.cli(&args).await?;
    let (out, err) = (text(&done.stdout), text(&done.stderr));
    // The exit code is the command's, although nothing is proven yet.
    assert_eq!(done.status.code(), Some(0), "{out}{err}");
    assert!(out.contains("1 of 1 checks have no result yet"), "{out}");
    assert!(out.contains("phone on local stays with this job"), "{out}");
    let shown = text(&f.cli(&["status", "1"]).await?.stdout);
    assert!(shown.contains("verdict:   blocked"), "{shown}");
    assert!(shown.contains("holds:     phone"), "{shown}");

    // The file follows the end of the command.
    f.cluster
        .api()?
        .job_until(1, |view| view["saved"][0]["state"] == "available")
        .await?;
    let saved = f.cli(&["report", "1", "--out", "evidence"]).await?;
    assert!(saved.status.success(), "{}", text(&saved.stderr));
    let said = f
        .cli(&[
            "review",
            "1",
            "A1",
            "passed",
            "--reason",
            "round is 1",
            "--untested",
            "",
            "--evidence",
            "1:r.ini",
        ])
        .await?;
    let out = text(&said.stdout) + &text(&said.stderr);
    assert!(
        said.status.success() && out.contains("1 of 1 passed"),
        "{out}"
    );
    let shown = text(&f.cli(&["status", "1"]).await?.stdout);
    assert!(shown.contains("verdict:   passed"), "{shown}");
    let released = text(&f.cli(&["release", "1"]).await?.stdout);
    assert_eq!(released, "others can use it now\n");
    let released = text(&f.cli(&["release", "1"]).await?.stdout);
    assert_eq!(released, "#1 held nothing\n");
    f.cluster.shutdown().await
}
