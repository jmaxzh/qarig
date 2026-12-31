//! What jobs left goes a week after the last of them, and only with the hub's word, through the
//! real binary against a hub and a node in a process of its own.

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use qarig_testkit::{
    NodeProcess, TestCluster, TestResult, eventually, hub_config, node_config, workspace_binary,
};

const PATIENCE: Duration = Duration::from_secs(60);
const STOP: Duration = Duration::from_secs(30);

fn qarig() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qarig"))
}

struct Fixture {
    cluster: TestCluster,
    work: String,
    root: PathBuf,
}

impl Fixture {
    async fn start() -> TestResult<Self> {
        let fake_codex = workspace_binary(&qarig(), "fake-codex")?;
        let cluster = TestCluster::start_hub_only(&fake_codex, hub_config()?).await?;
        cluster.write_client_config()?;
        let base = qarig_platform::paths::resolve(&cluster.workspace())?;
        let base = qarig_platform::paths::plain(&base);
        let (work, root) = (base.join("repo"), base.join("wt"));
        std::fs::create_dir_all(&work)?;
        let mut node = node_config(&cluster.workspace());
        node.node.worktree_root = Some(root.clone());
        node.policy.allow_commands = true;
        node.policy.allow_commands_on_hub = true;
        std::fs::write(
            cluster.node_data_dir().join("node.toml"),
            toml::to_string(&node)?,
        )?;
        Ok(Self {
            work: work.to_string_lossy().into_owned(),
            root,
            cluster,
        })
    }

    fn node(&self) -> TestResult<NodeProcess> {
        let program = workspace_binary(&qarig(), "test-node")?;
        self.cluster
            .spawn_node_with(&program, &[("TEST_NODE_CLEANUP_MS", Path::new("300"))])
    }

    /// Registers a clone of a repository with one file, `t.ini`, as `app`.
    fn with_repository(&self) -> TestResult<PathBuf> {
        let base = self.root.with_file_name("git");
        let (seed, app) = (base.join("seed"), base.join("app"));
        std::fs::create_dir_all(&seed)?;
        git(&seed, &["init", "--quiet", "-b", "main"])?;
        std::fs::write(seed.join("t.ini"), "[a]\n\tb = 1\n")?;
        git(&seed, &["add", "."])?;
        git(&seed, &["commit", "--quiet", "-m", "one"])?;
        let (from, to) = (seed.to_string_lossy(), app.to_string_lossy());
        git(&base, &["clone", "--quiet", &from, &to])?;
        let file = self.cluster.node_data_dir().join("node.toml");
        let mut node: qarig_protocol::config::NodeConfig =
            toml::from_str(&std::fs::read_to_string(&file)?)?;
        node.repos.insert(
            qarig_protocol::ids::RepoName::new("app"),
            qarig_protocol::config::RepoDef { path: app },
        );
        std::fs::write(&file, toml::to_string(&node)?)?;
        Ok(seed)
    }

    /// Stops the node, makes every end it and the hub know eight days older and starts it again.
    fn a_week_later(&self, node: &mut NodeProcess) -> TestResult<NodeProcess> {
        node.stop(STOP)?;
        let db = rusqlite::Connection::open(self.cluster.node_data_dir().join("node.db"))?;
        db.execute(
            "UPDATE launches SET ended_at_ms = ended_at_ms - ?1",
            [8 * 24 * 3600 * 1000i64],
        )?;
        drop(db);
        let hub = rusqlite::Connection::open(self.cluster.data_dir().join("qarig.db"))?;
        hub.busy_timeout(STOP)?;
        hub.execute(
            "UPDATE jobs SET finished_at_ms = finished_at_ms - ?1",
            [8 * 24 * 3600 * 1000i64],
        )?;
        drop(hub);
        self.node()
    }

    async fn cli(&self, args: &[&str]) -> TestResult<Output> {
        Ok(tokio::process::Command::new(qarig())
            .env("QARIG_HOME", self.cluster.data_dir())
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("QARIG_JOB_ID")
            .env_remove("RUST_LOG")
            .args(args)
            .output()
            .await?)
    }

    /// `git config --file <file> a.round <n>` with `options`, which has to succeed.
    async fn write(&self, options: &[&str], file: &str) -> TestResult {
        let mut args = vec!["run"];
        args.extend(options);
        // Only a command that uses files has its places filled in.
        args.extend(["--save", file, "--"]);
        args.extend(["git", "config", "--file", file, "a.round", "1"]);
        let done = self.cli(&args).await?;
        let said = text(&done.stdout) + &text(&done.stderr);
        assert!(done.status.success(), "{said}");
        Ok(())
    }

    /// The directory of the series that began with `job`.
    fn series(&self, job: u64) -> TestResult<PathBuf> {
        let start = format!("j-{job}-");
        std::fs::read_dir(&self.root)?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(&start))
            })
            .ok_or_else(|| format!("no directory of job {job}").into())
    }

    /// Waits until the node has removed `dir`; else says why it stays.
    async fn goes(&self, dir: &Path) -> TestResult {
        let gone = eventually(PATIENCE, || async { (!dir.exists()).then_some(()) }).await;
        gone.map_err(|e| {
            let kept = qarig_node::kept_directories(&self.cluster.node_data_dir());
            format!("{} is still there ({e}); kept: {kept:?}", dir.display()).into()
        })
    }

    /// Why the node keeps `dir`, once it says so.
    async fn kept(&self, dir: &Path, expected: &str) -> TestResult<()> {
        eventually(PATIENCE, || async {
            qarig_node::kept_directories(&self.cluster.node_data_dir())
                .ok()?
                .into_iter()
                .find(|kept| Path::new(&kept.path) == dir && kept.reason.contains(expected))
                .map(|_| ())
        })
        .await
    }
}

fn git(dir: &Path, args: &[&str]) -> TestResult<String> {
    let done = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
        .args(["-c", "commit.gpgSign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .output()?;
    if !done.status.success() {
        return Err(format!("git {args:?}: {}", text(&done.stderr)).into());
    }
    Ok(text(&done.stdout))
}

/// What a job changed in a worktree of a branch does not keep it for good: whoever dispatched the job
/// gets it from the hub.
#[tokio::test]
async fn what_was_changed_in_a_worktree_outlives_it() -> TestResult {
    let f = Fixture::start().await?;
    let seed = f.with_repository()?;
    let mut node = f.node()?;
    f.cluster.node_online().await?;
    let run = ["run", "--node", "local", "--repo", "app", "--ref", "main"];
    let change = ["--", "git", "config", "--file", "t.ini", "a.b", "2"];
    let done = f.cli(&[&run[..], &change].concat()).await?;
    assert!(done.status.success(), "{}", text(&done.stderr));
    let done = f
        .cli(&[
            "run", "--in", "1", "--", "git", "config", "--file", "new.ini", "c.d", "3",
        ])
        .await?;
    assert!(done.status.success(), "{}", text(&done.stderr));
    // Of what the job itself did, at once.
    let shown = text(&f.cli(&["changes", "1"]).await?.stdout);
    assert!(shown.contains("it changed 1 file: t.ini"), "{shown}");
    let dir = std::fs::read_dir(&f.root)?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join("t.ini").is_file())
        .ok_or("no worktree")?;

    let mut node = f.a_week_later(&mut node)?;
    f.goes(&dir).await?;
    // Of each job that worked there.
    for (job, changed) in [
        ("1", "it changed 1 file: t.ini"),
        ("2", "it changed 2 files: new.ini, t.ini"),
    ] {
        let out = f.root.with_file_name(format!("out-{job}"));
        let to = out.to_string_lossy().into_owned();
        let shown = eventually(PATIENCE, || async {
            let done = f.cli(&["changes", job, "--out", &to]).await.ok()?;
            done.status.success().then(|| text(&done.stdout))
        })
        .await?;
        assert!(shown.contains(changed), "{shown}");
        let bundle = out.join("changes.bundle");
        assert!(shown.contains(&*bundle.to_string_lossy()), "{shown}");
        let refs = format!("refs/qarig/changes/*:refs/qarig/changes/{job}/*");
        git(
            &seed,
            &["fetch", "--quiet", &bundle.to_string_lossy(), &refs],
        )?;
        let now = |file: &str| {
            git(
                &seed,
                &["show", &format!("refs/qarig/changes/{job}/now:{file}")],
            )
        };
        assert_eq!(now("t.ini")?, "[a]\n\tb = 2\n");
        if job == "2" {
            assert_eq!(now("new.ini")?, "[c]\n\td = 3\n");
        }
    }
    node.stop(STOP)?;
    f.cluster.shutdown().await
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

#[tokio::test]
async fn what_a_job_waits_for_stays_and_the_rest_goes_after_a_week() -> TestResult {
    let mut f = Fixture::start().await?;
    let mut node = f.node()?;
    f.cluster.node_online().await?;
    let place = ["--node", "local", "--workspace", &f.work.clone()];
    f.write(&place, "{out}/r.ini").await?;
    f.write(&place, "{out}/r.ini").await?;
    let (needed, unused) = (f.series(1)?, f.series(2)?);
    let shown = text(&f.cli(&["status", "1"]).await?.stdout);
    assert!(shown.contains("removed after 20"), "{shown}");

    // Job 3 goes on from job 1, and waits for longer than a week.
    assert!(f.cli(&["node", "drain", "local"]).await?.status.success());
    let waiting = ["run", "--in", "1", "--detach", "--", "git", "config"];
    let waiting = [&waiting[..], &["--file", "{out:1}/r.ini", "a.round"]].concat();
    let waiting = f.cli(&waiting).await?;
    assert!(waiting.status.success(), "{}", text(&waiting.stderr));
    let mut node = f.a_week_later(&mut node)?;
    f.goes(&unused).await?;
    f.kept(&needed, "job 3 has not finished").await?;
    assert!(needed.join("out").join("1").join("r.ini").is_file());
    let path = needed.to_string_lossy().into_owned();
    eventually(PATIENCE, || async {
        let shown = text(&f.cli(&["status", "--nodes"]).await.ok()?.stdout);
        (shown.contains(&format!("stays: {path}")) && shown.contains("left by jobs")).then_some(())
    })
    .await?;
    // Not even when a person names it.
    let refused = f.cli(&["node", "remove-dir", "local", &path]).await?;
    let why = text(&refused.stderr);
    assert!(!refused.status.success() && why.contains("job 3"), "{why}");
    let refused = f.cli(&["node", "remove-dir", "local", &f.work]).await?;
    let why = text(&refused.stderr);
    assert!(why.contains("is not among"), "{why}");
    assert!(needed.is_dir() && Path::new(&f.work).is_dir());

    // It finds what it waited for.
    assert!(f.cli(&["node", "resume", "local"]).await?.status.success());
    let done = f.cli(&["wait", "3", "--timeout", "60s"]).await?;
    assert!(done.status.success(), "{}", text(&done.stderr));
    let shown = text(&f.cli(&["status", "3"]).await?.stdout);
    assert!(shown.contains("outcome:   completed"), "{shown}");

    // What is gone is not made again without a word.
    let gone = f
        .cli(&["run", "--in", "2", "--", "git", "--version"])
        .await?;
    let said = text(&gone.stdout) + &text(&gone.stderr);
    assert!(
        !gone.status.success() && said.contains("was removed"),
        "{said}"
    );
    assert!(!unused.exists());
    let shown = text(&f.cli(&["status", "2"]).await?.stdout);
    assert!(!shown.contains("left:"), "{shown}");

    // Without the hub nothing goes, however old, until it is back.
    node.stop(STOP)?;
    f.cluster.stop_hub(true).await?;
    let mut node = f.a_week_later(&mut f.node()?)?;
    f.kept(&needed, "could not be asked").await?;
    assert!(needed.join("out").join("1").join("r.ini").is_file());
    f.cluster.start_hub_again().await?;
    f.goes(&needed).await?;
    node.stop(STOP)?;
    f.cluster.shutdown().await
}
