//! Writing into a checkout, with real git repositories in temporary directories.

use std::process::Command;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const JOB: JobId = JobId::new(7);

struct Fixture {
    /// The checkout.
    top: PathBuf,
    dir: tempfile::TempDir,
    sent: LocalChanges,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
        .args(["-c", "core.autocrlf=false", "-c", "init.defaultBranch=main"])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {error}");
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned()
}

fn put(path: PathBuf, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(&path, text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
}

impl Fixture {
    /// A checkout with files `a`, `b`, `c` and `d/e`, of which `a` has a change that is not
    /// committed, and `out/` ignored.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        git(dir.path(), &["init", "-q", "--bare", "o.git"]);
        git(dir.path(), &["clone", "-q", "o.git", "top"]);
        let top = dir.path().join("top");
        git(&top, &["config", "core.autocrlf", "false"]);
        put(top.join(".gitignore"), "out/\n");
        for name in ["a", "b", "c", "d/e"] {
            put(top.join(name), &format!("{name}\n"));
        }
        git(&top, &["add", "."]);
        git(&top, &["commit", "-q", "-m", "one"]);
        git(&top, &["push", "-q", "origin", "HEAD:main"]);
        git(&top, &["fetch", "-q"]);
        put(top.join("a"), "mine\n");
        let sent = LocalChanges {
            base: git(&top, &["rev-parse", "HEAD"]),
            branch: Some(git(&top, &["branch", "--show-current"])),
            unpushed_commits: 0,
            changed_files: Vec::new(),
            changed_count: 0,
        };
        Self { top, dir, sent }
    }

    /// The bundle a node makes when a job did `work` to a copy of the checkout as it is now.
    fn bundle(&self, work: impl FnOnce(&Path)) -> PathBuf {
        let there = self.dir.path().join("there");
        git(self.dir.path(), &["clone", "-q", "o.git", "there"]);
        git(&there, &["config", "core.autocrlf", "false"]);
        let commit = |name: &str| {
            git(&there, &["add", "--all", "--force", ":!out"]);
            git(&there, &["commit", "-q", "--allow-empty", "-m", name]);
            git(
                &there,
                &["update-ref", &format!("refs/qarig/changes/{name}"), "HEAD"],
            );
        };
        for name in git(
            &self.top,
            &["ls-files", "--cached", "--others", "--exclude-standard"],
        )
        .lines()
        {
            let from = self.top.join(name);
            if from.exists() {
                put(
                    there.join(name),
                    &std::fs::read_to_string(from).unwrap_or_default(),
                );
            } else {
                let _ = std::fs::remove_file(there.join(name));
            }
        }
        commit("sent");
        work(&there);
        commit("now");
        let bundle = self.dir.path().join("changes.bundle");
        git(
            &there,
            &[
                "bundle",
                "create",
                "-q",
                &bundle.to_string_lossy(),
                "--glob=refs/qarig/changes/*",
                "^origin/main",
            ],
        );
        bundle
    }

    fn apply(&self, bundle: &Path) -> Result<Applied, String> {
        let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let home = self.dir.path().join("home");
        apply(JOB, &self.top, bundle, &self.sent, temp.path(), &home).map_err(|e| e.error.message)
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.top.join(name)).ok()
    }

    /// Every file, to see that nothing changed.
    fn all(&self) -> Vec<(String, Option<String>)> {
        let mut names: Vec<String> = Vec::new();
        let mut pending = vec![self.top.clone()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if entry.file_name() == ".git" {
                    continue;
                }
                if path.is_dir() {
                    pending.push(path);
                } else if let Ok(name) = path.strip_prefix(&self.top) {
                    names.push(name.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        names.sort();
        names
            .into_iter()
            .map(|name| (name.clone(), self.read(&name)))
            .collect()
    }
}

/// New, changed and deleted files are written; the index, the branch and the stash stay.
#[test]
fn files_are_written_and_nothing_else_changes() -> TestResult {
    let f = Fixture::new();
    git(&f.top, &["add", "a"]);
    let index = git(&f.top, &["ls-files", "--stage"]);
    let bundle = f.bundle(|there| {
        put(there.join("b"), "theirs\n");
        put(there.join("new/x"), "x\n");
        let _ = std::fs::remove_file(there.join("d/e"));
    });
    // Changed here meanwhile, but not there.
    put(f.top.join("c"), "mine, later\n");
    let applied = f.apply(&bundle)?;
    let mut written = applied.written.clone();
    written.sort();
    assert_eq!(written, ["b", "d/e", "new/x"]);
    assert_eq!(f.read("b").as_deref(), Some("theirs\n"));
    assert_eq!(f.read("new/x").as_deref(), Some("x\n"));
    assert_eq!(f.read("a").as_deref(), Some("mine\n"));
    assert_eq!(f.read("c").as_deref(), Some("mine, later\n"));
    assert!(!f.top.join("d").exists());
    assert_eq!(git(&f.top, &["ls-files", "--stage"]), index);
    assert_eq!(git(&f.top, &["rev-parse", "HEAD"]), f.sent.base);
    // What was here is kept, and a second time there is nothing to do.
    let before = applied.before.ok_or("no copy")?;
    let restored = f.dir.path().join("restored");
    git(f.dir.path(), &["clone", "-q", "o.git", "restored"]);
    let from = before.to_string_lossy().into_owned();
    git(&restored, &["fetch", "-q", &from, "refs/qarig/snapshot"]);
    assert_eq!(git(&restored, &["show", "FETCH_HEAD:c"]), "mine, later");
    assert_eq!(git(&restored, &["show", "FETCH_HEAD:b"]), "b");
    assert_eq!(f.apply(&bundle)?, Applied::default());
    let left = std::fs::read_dir(f.top.join(".git"))?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("qarig-apply")
        });
    assert!(!left);
    Ok(())
}

/// Line ends are as a checkout here would write them, also when the file that says so is not in the
/// working directory: a sparse checkout leaves files out.
#[test]
fn files_are_written_as_a_checkout_would() -> TestResult {
    let mut f = Fixture::new();
    put(f.top.join(".gitattributes"), "*.bat text eol=crlf\n");
    put(f.top.join("x.bat"), "one\n");
    git(&f.top, &["add", ".gitattributes", "x.bat"]);
    git(&f.top, &["commit", "-q", "-m", "two"]);
    git(&f.top, &["push", "-q", "origin", "HEAD:main"]);
    git(&f.top, &["fetch", "-q"]);
    f.sent.base = git(&f.top, &["rev-parse", "HEAD"]);
    git(
        &f.top,
        &["update-index", "--skip-worktree", ".gitattributes"],
    );
    std::fs::remove_file(f.top.join(".gitattributes"))?;
    let bundle = f.bundle(|there| put(there.join("x.bat"), "two\n"));
    assert_eq!(f.apply(&bundle)?.written, ["x.bat"]);
    assert_eq!(f.read("x.bat").as_deref(), Some("two\r\n"));
    Ok(())
}

/// One conflict, whatever it is, and no file is written.
#[test]
fn one_conflict_and_nothing_is_written() {
    type Work = fn(&Path);
    type Meanwhile = fn(&Fixture);
    let other: Work = |there| {
        put(there.join("b"), "theirs\n");
        put(there.join("new"), "theirs\n");
    };
    let cases: [(&str, Work, Meanwhile, &str); 6] = [
        (
            "changed here",
            other,
            |f| put(f.top.join("b"), "mine\n"),
            "you changed it meanwhile",
        ),
        (
            "made here",
            other,
            |f| put(f.top.join("new"), "mine\n"),
            "you changed it meanwhile",
        ),
        (
            "deleted here",
            other,
            |f| drop(std::fs::remove_file(f.top.join("b"))),
            "you changed it meanwhile",
        ),
        (
            "hidden here",
            other,
            |f| {
                put(f.top.join(".git/info/exclude"), "new\n");
                put(f.top.join("new"), "only mine\n");
            },
            "a file of that name git does not show",
        ),
        (
            "undone there",
            |there| {
                put(there.join("a"), "a\n");
                put(there.join("b"), "theirs\n");
            },
            |_| {},
            "undid a change of yours",
        ),
        (
            "another commit",
            other,
            |f| drop(git(&f.top, &["commit", "-q", "--allow-empty", "-m", "two"])),
            "another commit or branch",
        ),
    ];
    for (name, work, meanwhile, why) in cases {
        let f = Fixture::new();
        let bundle = f.bundle(work);
        meanwhile(&f);
        let before = f.all();
        let said = f.apply(&bundle).unwrap_err();
        assert!(
            said.starts_with("nothing was written") && said.contains(why),
            "{name}: {said}"
        );
        assert_eq!(f.all(), before, "{name}");
    }
}

/// A file that cannot be replaced: those before it are put back.
#[test]
fn what_was_written_is_put_back_when_the_rest_cannot_be() -> TestResult {
    let f = Fixture::new();
    let bundle = f.bundle(|there| {
        for name in ["b", "c"] {
            put(there.join(name), "theirs\n");
        }
        let _ = std::fs::remove_file(there.join("d/e"));
        put(there.join("e/new"), "theirs\n");
        // A directory where a file was.
        let _ = std::fs::remove_file(there.join("a"));
        put(there.join("a/x"), "theirs\n");
    });
    // Another program has it open so that nobody can move it; elsewhere, its directory is closed.
    #[cfg(windows)]
    let _held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(f.top.join("c"))?
    };
    #[cfg(unix)]
    put(f.top.join("e"), "");
    #[cfg(unix)]
    git(&f.top, &["config", "core.excludesFile", "/dev/null"]);
    let before = f.all();
    let said = f.apply(&bundle).unwrap_err();
    assert!(said.contains("Everything is as it was"), "{said}");
    assert_eq!(f.all(), before);
    Ok(())
}

/// A directory here that leads elsewhere is not the checkout's.
#[cfg(unix)]
#[test]
fn nothing_is_written_through_a_link() -> TestResult {
    let f = Fixture::new();
    let outside = f.dir.path().join("outside");
    std::fs::create_dir(&outside)?;
    let bundle = f.bundle(|there| put(there.join("out2/x"), "theirs\n"));
    std::os::unix::fs::symlink(&outside, f.top.join("out2"))?;
    let said = f.apply(&bundle).unwrap_err();
    assert!(said.contains("a link leads there"), "{said}");
    assert!(!outside.join("x").exists());
    Ok(())
}
