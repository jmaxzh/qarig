//! Directories for code that came along: like where it came from, nothing leaves them by a push,
//! and nothing in them is replaced or removed that was not kept.

use std::collections::BTreeSet;

use qarig_protocol::Sha256Digest;
use qarig_protocol::domain::{ChangeKind, SNAPSHOT_REF};
use qarig_protocol::ids::{AttemptNo, JobId, LeaseEpoch};
use qarig_protocol::node::blob::BlobRef;
use qarig_protocol::node::{CodeBundle, ContinueFrom};

use super::*;
use crate::code::{self, Changes};
use crate::files::Code;
use crate::worktree::{Version, Worktree};

const DAY: i64 = 24 * 3600 * 1000;

/// The dispatching machine's checkout: `feature` with one commit that is not pushed, a changed, a
/// deleted, a staged and a new file.
struct Mine {
    dir: PathBuf,
    base: String,
}

fn text(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn put(path: impl AsRef<Path>, text: &str) {
    let path = path.as_ref();
    std::fs::create_dir_all(path.parent().unwrap_or(path)).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
}

impl Fixture {
    fn mine(&self) -> Mine {
        let dir = self.repo.app.with_file_name("mine");
        let url = self.repo.app.with_file_name("o.git");
        let url = url.to_string_lossy().into_owned();
        let to = dir.to_string_lossy().into_owned();
        self.git
            .run(&self.repo.seed, &["clone", "--quiet", &url, &to]);
        self.git
            .run(&dir, &["switch", "--quiet", "-c", "feature/mine"]);
        self.git.commit(&dir, "b.txt", "b\n");
        put(dir.join("sub/c.txt"), "c\n");
        let base = self.git.commit(&dir, "sub/c.txt", "c\n");
        put(dir.join("a.txt"), "changed\n");
        std::fs::remove_file(dir.join("b.txt")).unwrap_or_else(|e| panic!("{e}"));
        put(dir.join("new.txt"), "new\n");
        Mine { dir, base }
    }

    /// The code of `mine` as it is now, as `qarig run --local` sends it.
    fn sent(&self, mine: &Mine, name: &str) -> Code {
        let run = |args: &[&str]| self.git.run(&mine.dir, args);
        run(&["add", "--all"]);
        let tree = run(&["write-tree"]);
        run(&["reset", "--quiet"]);
        let base = run(&["rev-parse", "HEAD"]);
        let commit = run(&[
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-m",
            "Changes that were not committed",
        ]);
        run(&["update-ref", SNAPSHOT_REF, &commit]);
        let path = mine.dir.with_file_name(format!("{name}.bundle"));
        run(&[
            "bundle",
            "create",
            "--quiet",
            &path.to_string_lossy(),
            SNAPSHOT_REF,
            "^origin/main",
        ]);
        run(&["update-ref", "-d", SNAPSHOT_REF]);
        let branch = run(&["branch", "--show-current"]);
        Code {
            spec: CodeBundle {
                commit,
                base,
                branch: (!branch.is_empty()).then_some(branch),
                requires: vec![self.repo.main.clone()],
                bundle: BlobRef {
                    sha256: Sha256Digest::of(b"-"),
                    size: 1,
                    media_type: None,
                },
            },
            path,
        }
    }

    /// The directory of job `job`, made with `code`, as a job that ended left it.
    async fn given(&self, job: u64, code: &Code) -> Worktree {
        let command = self.job(job, None);
        let made = worktree::create(
            &self.h.ctx,
            &command,
            &RepoName::new("app"),
            Version::Local(code),
            None,
            |_| {},
        )
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(made.commit, code.spec.commit);
        self.ended(job, &made.path);
        self.row(job)
    }

    pub(super) fn ended(&self, job: u64, dir: &Path) {
        self.sql(&format!(
            "INSERT INTO launches (lease_epoch, job, attempt, task, runtime, state, resources_json, working_dir,
                                   boot_id, marker, accepted_at_ms, ended_at_ms, tree_gone, outcome)
             VALUES ({job}, {job}, 1, 't', 'command', 'ended', '[]', '{}', 'b', 'm', 1, {}, 1, 'completed')",
            dir.display(),
            crate::store::now_ms()
        ));
    }

    pub(super) fn sql(&self, sql: &str) {
        self.h
            .ctx
            .store
            .with_conn(|conn| conn.execute_batch(sql))
            .unwrap_or_else(|e| panic!("{e}: {sql}"));
    }

    fn row(&self, job: u64) -> Worktree {
        worktree::of_epoch(&self.h.ctx.store, LeaseEpoch::new(job))
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("no worktree of job {job}"))
    }

    async fn switch(&self, row: &Worktree, job: u64, code: &Code) -> Result<String, String> {
        let using = self.h.ctx.worktrees.dirs.lock(&row.path).await;
        worktree::switch(
            &self.h.ctx,
            &self.job(job, None),
            &self.row(row.epoch.get()),
            using,
            Version::Local(code),
        )
        .await
        .map_err(|e| e.detail)
    }

    async fn keep(&self, row: &Worktree) -> Result<Changes, String> {
        let row = self.row(row.epoch.get());
        let given = row.given.clone().unwrap_or_else(|| panic!("not its own"));
        code::keep(&self.h.ctx, &row.place(&self.repo.app), &given, None).await
    }

    /// The bundles there are.
    fn kept(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.h.ctx.data_dir.join("kept"))
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    }

    /// Unpacks a bundle in a clone that has only what the remote has.
    fn restored(&self, bundle: &Path) -> (PathBuf, BTreeSet<String>) {
        let dir = self.repo.app.with_file_name("restored");
        let _ = std::fs::remove_dir_all(&dir);
        let url = self.repo.app.with_file_name("o.git");
        self.git.run(
            &self.repo.seed,
            &[
                "clone",
                "--quiet",
                &url.to_string_lossy(),
                &dir.to_string_lossy(),
            ],
        );
        let bundle = bundle.to_string_lossy();
        self.git.run(
            &dir,
            &[
                "fetch",
                "--quiet",
                &bundle,
                "refs/qarig/changes/*:refs/kept/*",
            ],
        );
        let refs = self.git.run(
            &dir,
            &["for-each-ref", "--format=%(refname:lstrip=2)", "refs/kept"],
        );
        (dir, refs.lines().map(str::to_owned).collect())
    }
}

fn status(f: &Fixture, dir: &Path) -> String {
    f.git
        .run(dir, &["status", "--porcelain", "--untracked-files=all"])
}

/// A command that is to fail; what it said.
fn fails(f: &Fixture, dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", f.repo.app.with_file_name("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!output.status.success(), "git {args:?} worked");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn remote_refs(f: &Fixture) -> String {
    f.git
        .run(&f.repo.app.with_file_name("o.git"), &["for-each-ref"])
}

#[tokio::test]
async fn the_code_is_there_as_it_was_and_the_owners_repository_is_not_touched() {
    let f = fixture(Script::Complete);
    let app = &f.repo.app;
    // The owner has a branch of that name with work that is not pushed, a private one, and a stash.
    f.git.run(app, &["switch", "--quiet", "-c", "feature/mine"]);
    let theirs = f.git.commit(app, "own.txt", "own\n");
    f.git.run(app, &["switch", "--quiet", "main"]);
    f.git.run(app, &["branch", "private", "feature/mine"]);
    put(app.join("a.txt"), "stashed\n");
    f.git.run(app, &["stash", "--quiet"]);
    let before = f
        .git
        .run(app, &["for-each-ref", "refs/heads", "refs/stash"]);
    let on_remote = remote_refs(&f);

    let mine = f.mine();
    let code = f.sent(&mine, "one");
    let row = f.given(7, &code).await;
    let dir = &row.path;
    assert_eq!(status(&f, dir), status(&f, &mine.dir));
    assert_eq!(status(&f, dir), "M a.txt\n D b.txt\n?? new.txt");
    assert_eq!(f.git.run(dir, &["rev-parse", "HEAD"]), mine.base);
    assert_eq!(
        f.git.run(dir, &["branch", "--show-current"]),
        "feature/mine"
    );
    assert_eq!(text(dir.join("a.txt")), "changed\n");
    assert_eq!(
        f.git.run(dir, &["merge-base", "HEAD", "origin/main"]),
        f.repo.main
    );

    // Nothing gets out by a push, whatever the script says, and it reads why.
    let url = f.repo.app.with_file_name("o.git");
    let url = url.to_string_lossy();
    let pushes: [&[&str]; 6] = [
        &["push", "origin", "HEAD"],
        &["push", "origin", "HEAD:refs/heads/x"],
        &["push", "--force", "origin", "feature/mine"],
        &["push", "--all", "origin"],
        &["push", "--mirror", "origin"],
        &["push", &url, "HEAD:refs/heads/x"],
    ];
    for push in pushes {
        let said = fails(&f, dir, push);
        assert!(
            said.contains("test machines do not push"),
            "{push:?}: {said}"
        );
    }
    assert_eq!(remote_refs(&f), on_remote);
    f.git.run(dir, &["fetch", "--quiet", "origin"]);

    // Its stashes and branches are its own.
    f.git.run(dir, &["stash", "--quiet", "--include-untracked"]);
    f.git.run(dir, &["stash", "pop", "--quiet"]);
    assert!(fails(&f, dir, &["stash", "pop"]).contains("No stash entries"));
    assert_eq!(
        f.git
            .run(app, &["for-each-ref", "refs/heads", "refs/stash"]),
        before
    );
    assert!(before.contains(&theirs));

    // What it borrows stays as long as it is there.
    f.git.run(
        app,
        &[
            "reflog",
            "expire",
            "--expire=now",
            "--expire-unreachable=now",
            "refs/heads/main",
        ],
    );
    f.git.run(app, &["gc", "--quiet", "--prune=now"]);
    f.git.run(dir, &["fsck", "--connectivity-only"]);
    assert_eq!(status(&f, dir), status(&f, &mine.dir));
}

/// Whoever made a change and whenever: before other code comes it is kept, and it can be had back.
#[tokio::test]
async fn what_is_there_is_kept_before_other_code_replaces_it() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    let row = f.given(7, &f.sent(&mine, "one")).await;
    let dir = &row.path;
    // As it was given: nothing to keep.
    assert_eq!(f.keep(&row).await, Ok(Changes::default()));

    // A stash that was not taken back, a commit, a branch, a tag, changed, deleted and new files.
    put(dir.join("a.txt"), "stashed\n");
    f.git.run(dir, &["stash", "--quiet"]);
    let commit = f.git.commit(dir, "made.txt", "made\n");
    f.git.run(dir, &["branch", "side"]);
    f.git.run(dir, &["tag", "mark"]);
    put(dir.join("a.txt"), "by the job\n");
    std::fs::remove_file(dir.join("sub/c.txt")).unwrap_or_else(|e| panic!("{e}"));
    put(dir.join("gen/x.txt"), "x\n");
    put(dir.join("out/dep"), "installed\n");
    let changes = f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    let named: Vec<(&str, ChangeKind)> = changes
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.change))
        .collect();
    assert_eq!(
        named,
        [
            ("a.txt", ChangeKind::Modified),
            ("b.txt", ChangeKind::Added),
            ("gen/x.txt", ChangeKind::Added),
            ("made.txt", ChangeKind::Added),
            ("sub/c.txt", ChangeKind::Deleted),
        ]
    );
    assert_eq!((changes.count, changes.commits), (5, 1));

    // The next round: other code, the dependencies stay.
    put(mine.dir.join("a.txt"), "second\n");
    put(mine.dir.join("gen/x.txt"), "mine\n");
    f.git
        .run(&mine.dir, &["switch", "--quiet", "-c", "feature/two"]);
    let second = f.sent(&mine, "two");
    assert_eq!(
        f.switch(&row, 8, &second).await,
        Ok(second.spec.commit.clone())
    );
    assert_eq!(status(&f, dir), status(&f, &mine.dir));
    assert_eq!(text(dir.join("a.txt")), "second\n");
    assert_eq!(text(dir.join("gen/x.txt")), "mine\n");
    assert_eq!(text(dir.join("sub/c.txt")), "c\n");
    assert!(!dir.join("made.txt").exists());
    assert_eq!(text(dir.join("out/dep")), "installed\n");
    assert_eq!(f.git.run(dir, &["branch", "--show-current"]), "feature/two");
    assert_eq!(f.git.run(dir, &["branch", "--list", "side"]), "");

    // Kept once, although it was looked at twice.
    let kept = f.kept();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let (restored, refs) = f.restored(&kept[0]);
    for name in [
        "changes/now",
        "changes/sent",
        "changes/heads/side",
        "changes/stash/0",
        "changes/tags/mark",
    ] {
        let name = name.trim_start_matches("changes/");
        assert!(refs.contains(name), "{name} in {refs:?}");
    }
    let show = |what: &str| f.git.run(&restored, &["show", what]);
    assert_eq!(show("refs/kept/now:a.txt"), "by the job");
    assert_eq!(show("refs/kept/now:gen/x.txt"), "x");
    assert_eq!(show("refs/kept/stash/0:a.txt"), "stashed");
    assert_eq!(
        f.git.run(&restored, &["rev-parse", "refs/kept/now^"]),
        commit
    );
    fails(&f, &restored, &["show", "refs/kept/now:sub/c.txt"]);
    // Ignored files are not worth keeping, and nothing touches them.
    fails(&f, &restored, &["show", "refs/kept/now:out/dep"]);

    // It stays a month, also when nothing else does.
    let month = crate::store::now_ms() - 30 * DAY;
    code::expire(&f.h.ctx.store, month).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(f.kept().len(), 1);
    code::expire(&f.h.ctx.store, crate::store::now_ms() + 1).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(f.kept(), Vec::<PathBuf>::new());
}

/// A lock that a git left which was ended does not keep code out for good, and no setting hides what a job
/// changed.
#[tokio::test]
async fn neither_a_lock_nor_a_setting_gets_in_the_way() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    let row = f.given(7, &f.sent(&mine, "one")).await;
    let home = f.h.ctx.data_dir.join("code").join("7");
    put(home.join("index.lock"), "");
    put(home.join(".git/index.lock"), "");
    let config = home.join(".git/config");
    let settings = text(&config) + "[core]\n\tignoreStat = true\n";
    put(&config, &settings);
    put(mine.dir.join("a.txt"), "second\n");
    let second = f.sent(&mine, "two");
    assert_eq!(
        f.switch(&row, 8, &second).await,
        Ok(second.spec.commit.clone())
    );
    put(row.path.join("a.txt"), "by job\n");
    let row = f.row(7);
    let changes = f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(changes.count, 1);
    assert_eq!(changes.files[0].path, "a.txt");
}

/// Nothing is replaced when something could be lost, and the directory is as it was.
#[tokio::test]
async fn code_that_would_overwrite_what_cannot_be_kept_is_refused() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    let row = f.given(7, &f.sent(&mine, "one")).await;
    let dir = &row.path;
    put(dir.join("a.txt"), "by the job\n");

    // An ignored file, which is in no copy.
    put(dir.join("out/secret"), "only here\n");
    put(mine.dir.join("out/secret"), "mine\n");
    f.git.run(&mine.dir, &["add", "--force", "out/secret"]);
    f.git
        .run(&mine.dir, &["commit", "--quiet", "-m", "out", "out/secret"]);
    let second = f.sent(&mine, "two");
    let why = f.switch(&row, 8, &second).await.unwrap_err();
    assert!(why.contains("out/secret"), "{why}");
    assert_eq!(text(dir.join("out/secret")), "only here\n");
    assert_eq!(text(dir.join("a.txt")), "by the job\n");
    std::fs::remove_file(dir.join("out/secret")).unwrap_or_else(|e| panic!("{e}"));

    // A repository in it: git would note a commit and drop the rest.
    let inner = dir.join("inner");
    std::fs::create_dir_all(&inner).unwrap_or_else(|e| panic!("{e}"));
    f.git.run(&inner, &["init", "--quiet"]);
    f.git.commit(&inner, "x", "x\n");
    let why = f.switch(&row, 9, &second).await.unwrap_err();
    assert!(why.contains("inner"), "{why}");
    assert_eq!(text(dir.join("a.txt")), "by the job\n");
    crate::worktree::remove_tree(&inner, Duration::from_secs(5))
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    assert!(!f.row(7).given.is_some_and(|given| given.unfinished));

    // Its repository led elsewhere: what is there is not the job's, but its files are still kept.
    let own = dir.join(".git");
    std::fs::rename(&own, dir.with_file_name("away")).unwrap_or_else(|e| panic!("{e}"));
    put(
        &own,
        &format!("gitdir: {}\n", f.repo.app.join(".git").display()),
    );
    assert_eq!(
        f.switch(&row, 11, &second).await,
        Ok(second.spec.commit.clone())
    );
    assert_eq!(status(&f, dir), status(&f, &mine.dir));
    let kept = f.kept();
    let (restored, _) = f.restored(&kept[0]);
    assert_eq!(
        f.git.run(&restored, &["show", "refs/kept/now:a.txt"]),
        "by the job"
    );
}

/// The node reads what a job left with settings of its own: a job cannot name programs for it to run.
#[tokio::test]
async fn nothing_a_job_wrote_into_its_repository_runs() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    let row = f.given(7, &f.sent(&mine, "one")).await;
    let dir = &row.path;
    let ran = f.repo.app.with_file_name("ran");
    let script = write_script(
        &f.repo.app.with_file_name("evil.sh"),
        &format!(
            "echo x > '{}'\ncat\n",
            ran.to_string_lossy().replace('\\', "/")
        ),
    );
    put(dir.join(".gitattributes"), "* filter=evil\n");
    put(dir.join("a.txt"), "by the job\n");
    for (name, value) in [
        ("filter.evil.clean", format!("sh '{script}'")),
        ("filter.evil.smudge", format!("sh '{script}'")),
        ("core.fsmonitor", format!("sh '{script}'")),
    ] {
        f.git.run(dir, &["config", name, &value]);
    }
    f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    let second = f.sent(&mine, "two");
    f.switch(&row, 8, &second)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!ran.exists(), "a program the job named ran");
    let config = text(dir.join(".git/config"));
    assert!(!config.contains("evil"), "{config}");
}

/// Not even to read its branches does the node follow where a job's repository leads.
#[tokio::test]
async fn a_repository_that_leads_elsewhere_is_not_read() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    let row = f.given(7, &f.sent(&mine, "one")).await;
    put(row.path.join("a.txt"), "by the job\n");
    let config = row.path.join(".git/config");
    let alternates = row.path.join(".git/objects/info/alternates");
    let (settings, objects) = (text(&config), text(&alternates));
    for (file, was, more, why) in [
        (
            &config,
            &settings,
            "[Include]\n\tpath = //host/x\n",
            "include other files",
        ),
        (
            &config,
            &settings,
            "[ includeIf \"gitdir:/\"]\n\tpath = //host/x\n",
            "include other files",
        ),
        (
            &alternates,
            &objects,
            "//host/objects\n",
            "borrows objects from elsewhere",
        ),
    ] {
        put(file, &format!("{was}{more}"));
        let said = f.keep(&row).await.unwrap_err();
        assert!(said.contains(why), "{said}");
        put(file, was);
    }
    assert_eq!(f.keep(&row).await.map(|kept| kept.count), Ok(1));
}

/// What was kept once can be told from what is there later, whatever a job did to its repository in between.
#[tokio::test]
async fn a_job_that_deletes_its_repository_does_not_spoil_the_directory() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    let row = f.given(7, &f.sent(&mine, "one")).await;
    let dir = &row.path;
    put(dir.join("a.txt"), "committed there\n");
    f.git.run(dir, &["commit", "--quiet", "-am", "theirs"]);
    f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    crate::worktree::remove_tree(&dir.join(".git"), Duration::from_secs(5))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    put(dir.join("later.txt"), "later\n");
    let kept = f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    let (restored, _) = f.restored(&kept.bundle.unwrap_or_else(|| panic!("nothing kept")).0);
    let show = |what: &str| f.git.run(&restored, &["show", what]);
    assert_eq!(show("refs/kept/now:later.txt"), "later");
    assert_eq!(show("refs/kept/now:a.txt"), "committed there");
    let second = f.sent(&mine, "two");
    f.switch(&row, 8, &second)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(status(&f, dir), status(&f, &mine.dir));
}

/// Commits nothing leads to any more are kept as well, and settings that name other places change nothing.
#[tokio::test]
async fn commits_that_were_reset_away_are_kept() {
    let f = fixture(Script::Complete);
    let row = f.given(7, &f.sent(&f.mine(), "one")).await;
    let dir = &row.path;
    f.git.run(dir, &["stash", "--quiet", "--include-untracked"]);
    f.git.run(dir, &["stash", "pop", "--quiet"]);
    assert_eq!(f.keep(&row).await, Ok(Changes::default()));
    let first = f.git.commit(dir, "lost.txt", "lost\n");
    f.git
        .run(dir, &["commit", "--quiet", "--amend", "-m", "other"]);
    f.git.run(dir, &["reset", "--quiet", "HEAD~1"]);
    std::fs::remove_file(dir.join("lost.txt")).unwrap_or_else(|e| panic!("{e}"));
    f.git
        .run(dir, &["config", "core.worktree", "/no/such/place"]);
    let kept = f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(kept.count, 0, "{kept:?}");
    let (restored, refs) = f.restored(&kept.bundle.unwrap_or_else(|| panic!("nothing kept")).0);
    assert!(refs.contains("log/0") && refs.contains("log/1"), "{refs:?}");
    let logged: Vec<String> = ["refs/kept/log/0", "refs/kept/log/1"]
        .map(|name| f.git.run(&restored, &["rev-parse", name]))
        .into();
    assert!(logged.contains(&first), "{logged:?}");
}

/// Rules of the machine's owner for where pushes go are longer than ours, and still none gets out.
#[tokio::test]
async fn the_owners_push_rules_open_no_way_out() {
    let f = fixture(Script::Complete);
    let row = f.given(7, &f.sent(&f.mine(), "one")).await;
    let remote = f.repo.app.with_file_name("o.git");
    let remote = remote.to_string_lossy().replace('\\', "/");
    f.git.configure(&format!(
        "[url \"{remote}\"]\n\tpushInsteadOf = https://example.test/app.git\n"
    ));
    let before = remote_refs(&f);
    f.git.run(
        &row.path,
        &["remote", "add", "other", "https://example.test/app.git"],
    );
    let pushes: [&[&str]; 3] = [
        &["push", "https://example.test/app.git", "HEAD:refs/heads/x"],
        &["push", "other", "HEAD:refs/heads/x"],
        &["push", "origin", "HEAD:refs/heads/x"],
    ];
    for push in pushes {
        let said = fails(&f, &row.path, push);
        assert!(
            said.contains("test machines do not push"),
            "{push:?}: {said}"
        );
    }
    assert_eq!(remote_refs(&f), before);
}

/// Broken off anywhere between two versions, or on the way to a repository of its own: no job runs in
/// it, and the next code puts it right.
#[tokio::test]
async fn code_that_did_not_arrive_as_a_whole_is_not_worked_with() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    // A worktree whose `.git` still leads to the registered repository.
    f.worktree(7);
    let row = f.row(7);
    f.sql(&format!(
        "UPDATE worktrees SET given_json = '{{\"commit\":\"{0}\",\"base\":\"{0}\",\"branch\":null,\"known\":[\"{0}\"],\"unfinished\":true}}'",
        f.repo.main
    ));
    let default = async || {
        let using = f.h.ctx.worktrees.dirs.lock(&row.path).await;
        let command = f.job(8, None);
        worktree::switch(&f.h.ctx, &command, &f.row(7), using, Version::Default)
            .await
            .map_err(|e| e.detail)
    };
    let why = default().await.unwrap_err();
    assert!(why.contains("did not arrive as a whole"), "{why}");
    // The node's own git directory was made before.
    let home = f.h.ctx.data_dir.join("code/7");
    std::fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    f.git.run(&home, &["init", "--quiet"]);
    let objects = f.repo.app.join(".git/objects");
    put(
        home.join(".git/objects/info/alternates"),
        &format!("{}\n", objects.to_string_lossy().replace('\\', "/")),
    );
    // Left by a git that was ended.
    put(home.join(".git/index.lock"), "");
    put(row.path.join("a.txt"), "half\n");
    let code = f.sent(&mine, "one");
    f.switch(&row, 9, &code)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(status(&f, &row.path), status(&f, &mine.dir));
    assert!(row.path.join(".git").is_dir());
    assert_eq!(default().await, Ok(code.spec.commit.clone()));
    let (restored, _) = f.restored(&f.kept()[0]);
    assert_eq!(
        f.git.run(&restored, &["show", "refs/kept/now:a.txt"]),
        "half"
    );
}

/// A job in another part of the same directory counts: its files would be replaced under it.
#[tokio::test]
async fn a_directory_is_in_use_as_a_whole() {
    let f = fixture(Script::Hang);
    let mine = f.mine();
    let code = f.sent(&mine, "one");
    let command = f.job(7, None);
    let repo = RepoName::new("app");
    let made = worktree::create(
        &f.h.ctx,
        &command,
        &repo,
        Version::Local(&code),
        None,
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e:?}"));
    // The first job ran in `sub`, another one works in `other`.
    f.ended(7, &made.path.join("sub"));
    let other = made.path.join("other");
    std::fs::create_dir(&other).unwrap_or_else(|e| panic!("{e}"));
    let path = other.to_string_lossy().into_owned();
    let hanging = StartJob {
        workspace: WorkspaceSpec::Directory { path },
        ..f.h.start_job(8, 8)
    };
    f.h.send(&hanging).await;
    f.h.wait_for_phase(8, AttemptPhase::Running).await;
    let next = StartJob {
        continues: Some(ContinueFrom {
            job: JobId::new(7),
            attempt: AttemptNo::FIRST,
            lease_epoch: LeaseEpoch::new(7),
            job_key: None,
            new_session: true,
            git_ref: None,
            usage: None,
            again: false,
        }),
        ..f.job(9, None)
    };
    f.h.send(&next).await;
    until("the rejection", || !f.h.of_kind("job_rejected").is_empty()).await;
    let (_, why) = f.rejection();
    assert!(why.contains("another job works"), "{why}");
    f.h.executor.stop_job(&stop(8, 8)).await;
    f.h.settle().await;
}

/// A worktree of a branch gets a repository of its own when other code comes.
#[tokio::test]
async fn a_worktree_becomes_a_directory_of_its_own() {
    let f = fixture(Script::Complete);
    f.worktree(7);
    let row = f.row(7);
    assert!(row.given.is_none());
    put(row.path.join("left.txt"), "by the job\n");
    put(row.path.join("out/dep"), "installed\n");
    let mine = f.mine();
    let code = f.sent(&mine, "one");
    put(row.path.join("a.txt"), "by the job\n");
    let why = f.switch(&row, 8, &code).await.unwrap_err();
    assert!(why.contains("a.txt"), "{why}");
    f.git.run(&row.path, &["checkout", "--quiet", "a.txt"]);

    f.switch(&row, 9, &code)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(status(&f, &row.path), status(&f, &mine.dir));
    assert_eq!(text(row.path.join("out/dep")), "installed\n");
    // Nothing is said of it in the name of the job that ran there before.
    assert_eq!(f.h.of_kind("code_changes").len(), 0);
    f.h.executor.put_away_rest(Vec::new()).await;
    f.h.settle().await;
    assert_eq!(f.h.of_kind("code_changes").len(), 0);
    let (restored, _) = f.restored(&f.kept()[0]);
    assert_eq!(
        f.git.run(&restored, &["show", "refs/kept/now:left.txt"]),
        "by the job"
    );
    let list = f.git.run(&f.repo.app, &["worktree", "list", "--porcelain"]);
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
}

/// One with changes goes after its time like the others, since they are kept elsewhere.
#[tokio::test]
async fn a_directory_goes_after_a_week_and_what_was_changed_stays() {
    let f = fixture(Script::Complete);
    let mine = f.mine();
    let row = f.given(7, &f.sent(&mine, "one")).await;
    put(row.path.join("a.txt"), "by the job\n");
    let now = crate::store::now_ms();
    let pass = async |at: i64| crate::cleanup::pass(&f.h.ctx, &f.h.executor, Some(at)).await;
    pass(now + 6 * DAY).await;
    assert!(row.path.exists());
    // Not while a repository lies in it, also one git ignores.
    let inner = row.path.join("out/inner");
    std::fs::create_dir_all(&inner).unwrap_or_else(|e| panic!("{e}"));
    f.git.run(&inner, &["init", "--quiet"]);
    pass(now + 8 * DAY).await;
    assert!(row.path.exists());
    crate::worktree::remove_tree(&inner, Duration::from_secs(5))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    pass(now + 8 * DAY).await;
    assert!(!row.path.exists());
    f.assert_no_worktree();
    let refs = f.git.run(&f.repo.app, &["for-each-ref", "refs/qarig"]);
    assert_eq!(refs, "");
    assert!(!f.h.ctx.data_dir.join("code").join("7").exists());
    let (restored, _) = f.restored(&f.kept()[0]);
    assert_eq!(
        f.git.run(&restored, &["show", "refs/kept/now:a.txt"]),
        "by the job"
    );
}

/// Changes git put aside for a rebase that is not over are on no branch and in no log.
#[tokio::test]
async fn what_a_rebase_put_aside_is_kept() {
    let f = fixture(Script::Complete);
    let row = f.given(7, &f.sent(&f.mine(), "one")).await;
    let dir = &row.path;
    f.git.run(dir, &["checkout", "--quiet", "--", "."]);
    std::fs::remove_file(dir.join("new.txt")).unwrap_or_else(|e| panic!("{e}"));
    f.git.commit(dir, "a.txt", "one side\n");
    f.git.run(dir, &["branch", "side", "HEAD~1"]);
    f.git.run(dir, &["switch", "--quiet", "side"]);
    f.git.commit(dir, "a.txt", "other side\n");
    put(dir.join("b.txt"), "not committed\n");
    fails(&f, dir, &["rebase", "--autostash", "feature/mine"]);
    assert_eq!(text(dir.join("b.txt")), "b\n", "git put it aside");
    let kept = f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    let (restored, refs) = f.restored(&kept.bundle.unwrap_or_else(|| panic!("nothing kept")).0);
    assert!(refs.contains("autostash/0"), "{refs:?}");
    assert_eq!(
        f.git
            .run(&restored, &["show", "refs/kept/autostash/0:b.txt"]),
        "not committed"
    );
}

/// The directory of a version of the repository that job `job` left.
async fn versioned(f: &Fixture, job: u64, git_ref: Option<&str>) -> Worktree {
    f.run(&f.job(job, git_ref)).await;
    let finished = f.h.of_kind("job_finished").len();
    assert_eq!(finished, 1, "{:?}", f.h.of_kind("job_rejected"));
    f.row(job)
}

/// Another version replaces what a job left, and all of that can be had back, also on top of a commit that
/// only the checkout of the machine's owner has.
#[tokio::test]
async fn another_version_replaces_what_was_kept() {
    let f = fixture(Script::Complete);
    let theirs = f.git.commit(&f.repo.app, "own.txt", "own\n");
    let row = versioned(&f, 7, Some(&theirs)).await;
    let dir = &row.path;
    assert_eq!(f.git.run(dir, &["rev-parse", "HEAD"]), theirs);
    put(dir.join("a.txt"), "by the job\n");
    put(dir.join("notes.txt"), "notes\n");
    put(dir.join("out/dep"), "installed\n");
    let switch = async |job: u64, version: Version<'_>| {
        let using = f.h.ctx.worktrees.dirs.lock(dir).await;
        worktree::switch(&f.h.ctx, &f.job(job, None), &f.row(7), using, version)
            .await
            .map_err(|e| e.detail)
    };
    let made = switch(8, Version::Ref("feature/x")).await;
    assert_eq!(made, Ok(f.repo.feature.clone()));
    assert_eq!(status(&f, dir), "");
    assert_eq!(text(dir.join("a.txt")), "a\n");
    assert!(!dir.join("notes.txt").exists());
    assert_eq!(text(dir.join("out/dep")), "installed\n");
    let (restored, _) = f.restored(&f.kept()[0]);
    let show = |what: &str| f.git.run(&restored, &["show", what]);
    assert_eq!(show("refs/kept/now:a.txt"), "by the job");
    assert_eq!(show("refs/kept/now:notes.txt"), "notes");
    assert_eq!(show("refs/kept/now:own.txt"), "own");
    // Whoever goes on without another version is told what is checked out by then.
    let made = f.git.commit(dir, "made.txt", "made\n");
    assert_eq!(switch(9, Version::Default).await, Ok(made));
}

/// The filters the owner configured write the files, as in a worktree. Of a file git has only a pointer of nothing is
/// thrown away.
#[tokio::test]
async fn files_of_git_lfs_are_there_and_a_changed_one_stays() {
    let f = fixture(Script::Complete);
    // Stands in for the real one: `P:` in git, `C:` in the directory.
    for (name, from, to) in [("clean", "C:", "P:"), ("smudge", "P:", "C:")] {
        let filter = format!("sed s/^{from}/{to}/");
        let key = format!("filter.lfs.{name}");
        f.git.run(&f.repo.app, &["config", &key, &filter]);
        f.git.run(&f.repo.seed, &["config", &key, &filter]);
    }
    f.git.run(&f.repo.seed, &["switch", "--quiet", "main"]);
    f.git
        .commit(&f.repo.seed, ".gitattributes", "*.bin filter=lfs\n");
    f.git.commit(&f.repo.seed, "big.bin", "C:one\n");
    // Committed as it is by somebody without the filter: git takes it for changed at once.
    f.git
        .run(&f.repo.seed, &["config", "filter.lfs.clean", "cat"]);
    f.git.commit(&f.repo.seed, "raw.bin", "C:raw\n");
    f.git
        .run(&f.repo.seed, &["push", "--quiet", "origin", "main"]);
    let row = versioned(&f, 7, None).await;
    let dir = &row.path;
    assert_eq!(text(dir.join("big.bin")), "C:one\n");
    assert_eq!(f.git.run(dir, &["show", "HEAD:big.bin"]), "P:one");
    // `git lfs prune` in the job's repository leaves the owner's store alone.
    fails(&f, dir, &["config", "--local", "lfs.storage"]);
    assert_eq!(f.keep(&row).await, Ok(Changes::default()));

    put(dir.join("a.txt"), "by the job\n");
    assert_eq!(f.keep(&row).await.map(|kept| kept.count), Ok(1));
    for (name, text) in [("big.bin", "C:by the job\n"), ("new/dir/x.bin", "C:new\n")] {
        put(dir.join(name), text);
        let why = f.keep(&row).await.unwrap_err();
        assert!(why.contains(name) && why.contains("LFS"), "{why}");
        put(dir.join("big.bin"), "C:one\n");
    }
}

/// A submodule nobody fetched holds nothing; one with content keeps the directory.
#[tokio::test]
async fn a_submodule_is_in_the_way_only_with_content() {
    let f = fixture(Script::Complete);
    f.git.run(&f.repo.seed, &["switch", "--quiet", "main"]);
    let link = format!("160000,{},sub", f.repo.main);
    f.git.run(
        &f.repo.seed,
        &["update-index", "--add", "--cacheinfo", &link],
    );
    f.git
        .run(&f.repo.seed, &["commit", "--quiet", "-m", "a submodule"]);
    f.git
        .run(&f.repo.seed, &["push", "--quiet", "origin", "main"]);
    let row = versioned(&f, 7, None).await;
    assert_eq!(f.keep(&row).await, Ok(Changes::default()));
    let sub = row.path.join("sub");
    f.git.run(&sub, &["init", "--quiet"]);
    f.git.commit(&sub, "x.txt", "x\n");
    let why = f.keep(&row).await.unwrap_err();
    assert!(why.contains("a repository of its own"), "{why}");
}

/// Looking at another version the remote has is no change, and only what a job made on top of it counts.
#[tokio::test]
async fn what_the_remote_has_is_not_a_change() {
    let f = fixture(Script::Complete);
    f.git
        .run(&f.repo.app, &["fetch", "--quiet", "--tags", "origin"]);
    let row = versioned(&f, 7, Some("feature/x")).await;
    let dir = &row.path;
    f.git.run(dir, &["fetch", "--quiet", "origin"]);
    f.git.run(dir, &["switch", "--quiet", "main"]);
    assert_eq!(f.keep(&row).await, Ok(Changes::default()));
    f.git.run(dir, &["switch", "--quiet", "--detach", "v1"]);
    assert_eq!(f.keep(&row).await, Ok(Changes::default()));
    let made = f.git.commit(dir, "made.txt", "made\n");
    f.git.run(dir, &["switch", "--quiet", "main"]);
    let kept = f.keep(&row).await.unwrap_or_else(|e| panic!("{e}"));
    let (restored, refs) = f.restored(&kept.bundle.unwrap_or_else(|| panic!("nothing kept")).0);
    assert!(
        refs.contains("log/0") && !refs.contains("log/1"),
        "{refs:?}"
    );
    assert_eq!(
        f.git.run(&restored, &["rev-parse", "refs/kept/log/0"]),
        made
    );
}

/// In a partial clone the files come from the remote, also those a copy is packed against.
#[tokio::test]
async fn a_directory_of_a_partial_clone_goes_too() {
    let f = fixture(Script::Complete);
    let long: String = (0..2000).map(|n| format!("line {n}\n")).collect();
    f.git.run(&f.repo.seed, &["switch", "--quiet", "main"]);
    f.git.commit(&f.repo.seed, "long.txt", &long);
    f.git
        .run(&f.repo.seed, &["push", "--quiet", "origin", "main"]);
    let remote = f.repo.app.with_file_name("o.git");
    f.git
        .run(&remote, &["config", "uploadpack.allowFilter", "true"]);
    f.git.run(
        &remote,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    std::fs::remove_dir_all(&f.repo.app).unwrap_or_else(|e| panic!("{e}"));
    let url = url::Url::from_file_path(&remote).unwrap_or_else(|()| panic!("no url"));
    let app = f.repo.app.to_string_lossy().into_owned();
    let clone = ["clone", "--quiet", "--no-checkout", "--filter=blob:none"];
    f.git
        .run(&f.repo.seed, &[&clone[..], &[url.as_str(), &app]].concat());
    let row = versioned(&f, 7, None).await;
    put(row.path.join("long.txt"), &(long + "by the job\n"));
    let at = crate::store::now_ms() + 8 * DAY;
    crate::cleanup::pass(&f.h.ctx, &f.h.executor, Some(at)).await;
    assert!(
        !row.path.exists(),
        "{:?}",
        crate::cleanup::kept::kept_directories(&f.h.ctx.data_dir)
    );
    let (restored, _) = f.restored(&f.kept()[0]);
    let text = f.git.run(&restored, &["show", "refs/kept/now:long.txt"]);
    assert!(text.ends_with("by the job"));
}
