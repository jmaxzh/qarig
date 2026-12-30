//! Directories for code that came along with a job (ADR 0041).
//!
//! Such a directory has a repository of its own, which borrows the objects of the registered one: its
//! branches, stashes and settings are nobody else's, it is on the commit and the branch the code
//! was on where it came from, with the changes that were not committed there not committed here, and
//! nothing can be pushed from it ([`face`]).
//!
//! A job may do anything to that repository, also name programs for git to run. So the node never
//! runs a git command that reads files with it. It has a git directory of its own for each such
//! directory, in its data directory (`code/<lease epoch>/`), whose index says what the files were:
//! with it the node checks code out and finds what changed.
//!
//! **Nothing is replaced or removed that was not kept first** ([`keep`]): every file git does not
//! ignore, the branches and commits made there and the stashes go into a git bundle in the node's
//! data directory (`kept/`), which stays for `[node] keep_code_days` whatever becomes of the
//! directory. What was there before a job counts as well, whoever made it. Ignored files are not in
//! it, so whatever would overwrite one is refused.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_platform::paths;
use qarig_protocol::Sha256Digest;
use qarig_protocol::domain::{
    CHANGES_NOW_REF, CHANGES_SENT_REF, ChangeKind, ChangedFile, NO_PUSH,
};
use qarig_protocol::ids::LeaseEpoch;
use qarig_protocol::node::blob::BlobRef;
use qarig_protocol::node::limits::{MAX_KEPT_CODE_BYTES, MAX_LISTED_CHANGES, MAX_PATH_BYTES};
use rusqlite::{OptionalExtension, params};

use crate::blob::digest_file;
use crate::context::Context;
use crate::db::DbError;
use crate::files::{check_room, clear};
use crate::repos::{Git, GitCommand, GitOwner, REMOTE};
use crate::store::{Store, epoch_i64, now_ms};
use crate::worktree::{full_form, remove_tree, root_is_there};

/// Where the node's own git directories are, in its data directory.
const CODE: &str = "code";

/// Where what was kept lies, in its data directory.
const KEPT: &str = "kept";

/// The media type of a git bundle.
const BUNDLE_MEDIA_TYPE: &str = "application/x-git-bundle";

/// How long one git command may take that looks at every file.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The most output read of a command that lists files.
const LIST_LIMIT: usize = 256 * 1024 * 1024;

/// Settings of the registered repository that a directory needs as well: how files are written, and
/// how to reach the remote.
const TAKEN_SETTINGS: &str = r"^(core\.(autocrlf|eol|longpaths|sshcommand)|credential\..*|http\..*|url\..*\.insteadof|extensions\.partialclone|remote\.origin\.(url|promisor|partialclonefilter))$";

/// Who makes the commit of what a job left: always the same, so that the same content gives the same
/// commit.
const AUTHOR: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "qarig"),
    ("GIT_AUTHOR_EMAIL", "qarig@localhost"),
    ("GIT_COMMITTER_NAME", "qarig"),
    ("GIT_COMMITTER_EMAIL", "qarig@localhost"),
];

/// Why something was not done. For people.
type Problem = String;

/// The code a directory was given last.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Given {
    /// The commit with every file as it was sent.
    pub commit: String,
    /// The commit that was checked out where it came from.
    pub base: String,
    /// The branch, if it was on one.
    pub branch: Option<String>,
    /// Commits both sides have: what need not be kept.
    pub known: Vec<String>,
}

/// A directory with a repository of its own.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    /// The directory.
    pub path: PathBuf,
    /// The attempt it was made for.
    pub epoch: LeaseEpoch,
    /// The registered repository.
    pub checkout: PathBuf,
}

/// What a look at a directory found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// The changed files, the first ones.
    pub files: Vec<ChangedFile>,
    /// How many there are.
    pub count: u32,
    /// How many commits were made.
    pub commits: u32,
    /// The bundle, unless nothing changed.
    pub bundle: Option<(PathBuf, BlobRef)>,
}

fn said(error: impl std::fmt::Display) -> Problem {
    error.to_string()
}

fn at(path: &Path) -> impl Fn(io::Error) -> Problem + '_ {
    move |e| format!("`{}`: {e}", path.display())
}

/// A path as git's files want it.
fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The object id at the start of git's output.
fn id(text: &str) -> Result<String, Problem> {
    let text = text.trim();
    if matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(text.to_ascii_lowercase());
    }
    Err("git did not name a commit".to_owned())
}

/// Runs git for one directory.
struct Look<'a> {
    git: &'a Git,
    place: &'a Place,
    /// The node's own git directory for it.
    git_dir: PathBuf,
}

impl<'a> Look<'a> {
    fn new(ctx: &'a Context, place: &'a Place) -> Self {
        Self {
            git: &ctx.worktrees.git,
            place,
            git_dir: home(&ctx.data_dir, place.epoch).join(".git"),
        }
    }

    /// A command on the directory's files with the node's own git directory, never the one the job had.
    fn command(&self, args: &[&str]) -> GitCommand<'_> {
        let mut command = GitCommand::new(&self.place.path, args)
            .timeout(TIMEOUT)
            .limit(LIST_LIMIT)
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.place.path)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        for setting in [
            "core.untrackedCache=false",
            "core.splitIndex=false",
            "core.sparseCheckout=false",
            "core.checkStat=default",
            "core.longpaths=true",
            "core.safecrlf=false",
            // Only the repository's own `.gitignore` files say what is not worth keeping.
            "core.excludesFile=/dev/null",
            // Files are kept as they are, not as pointers to a store that goes with the directory.
            "filter.lfs.clean=",
            "filter.lfs.smudge=",
            "filter.lfs.process=",
            "filter.lfs.required=false",
        ] {
            command = command.setting(setting);
        }
        command
    }

    async fn run(&self, args: &[&str]) -> Result<String, Problem> {
        self.git.run(self.command(args)).await.map_err(said)
    }

    /// The output of a command on the job's repository. Only for commands that read no files.
    async fn theirs(&self, args: &[&str]) -> Result<String, Problem> {
        let command = GitCommand::new(&self.place.path, args)
            .timeout(TIMEOUT)
            .limit(LIST_LIMIT)
            .env("GIT_DIR", self.place.path.join(".git"))
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        self.git
            .run(command)
            .await
            .map_err(|e| format!("its repository cannot be read: {e}"))
    }
}

/// The node's directory for the directory made for `epoch`.
fn home(data_dir: &Path, epoch: LeaseEpoch) -> PathBuf {
    data_dir.join(CODE).join(epoch.get().to_string())
}

/// The objects of the registered repository, and its `info` directory.
async fn borrowed(git: &Git, checkout: &Path) -> Result<PathBuf, Problem> {
    let common = GitCommand::new(checkout, ["rev-parse", "--git-common-dir"]).timeout(TIMEOUT);
    let common = git.run(common).await.map_err(said)?;
    let common = checkout.join(common.trim_end());
    let common = std::fs::canonicalize(&common).map_err(at(&common))?;
    Ok(paths::plain(&common))
}

/// The settings a directory takes over: name and value.
async fn taken_settings(git: &Git, checkout: &Path) -> Result<Vec<(String, String)>, Problem> {
    let list = GitCommand::new(
        checkout,
        ["config", "--local", "-z", "--get-regexp", TAKEN_SETTINGS],
    );
    let list = git.output(list.timeout(TIMEOUT)).await.map_err(said)?;
    // It ends with 1 when there is none.
    if !list.success && !list.stderr.is_empty() {
        return Err(list.stderr);
    }
    Ok(list
        .stdout
        .split('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect())
}

/// Makes an empty repository in `dir` that borrows the objects of the registered one.
async fn init(git: &Git, place: &Place, dir: &Path) -> Result<PathBuf, Problem> {
    let common = borrowed(git, &place.checkout).await?;
    let format = GitCommand::new(&place.checkout, ["rev-parse", "--show-object-format"]);
    let format = git.run(format.timeout(TIMEOUT)).await.map_err(said)?;
    let init = GitCommand::new(dir, ["init", "--quiet", "--template="])
        .arg(format!("--object-format={}", format.trim()))
        // Its refs are written as files.
        .env("GIT_DEFAULT_REF_FORMAT", "files")
        .timeout(TIMEOUT);
    git.run(init).await.map_err(said)?;
    let own = dir.join(".git");
    for (name, value) in taken_settings(git, &place.checkout).await? {
        set(git, &own, &name, &value).await?;
    }
    write(
        &own.join("objects").join("info").join("alternates"),
        &format!("{}\n", slashes(&common.join("objects"))),
    )?;
    for (from, to) in [
        (common.join("shallow"), own.join("shallow")),
        (
            common.join("info").join("attributes"),
            own.join("info").join("attributes"),
        ),
    ] {
        if from.is_file() {
            let text = std::fs::read(&from).map_err(at(&from))?;
            write(&to, text)?;
        }
    }
    Ok(own)
}

async fn set(git: &Git, own: &Path, name: &str, value: &str) -> Result<(), Problem> {
    let file = own.join("config");
    let command = GitCommand::new(own, ["config", "--file"])
        .arg(&file)
        .arg("--add")
        .arg(name)
        .arg(value)
        .timeout(TIMEOUT);
    git.run(command).await.map(drop).map_err(said)
}

fn write(path: &Path, content: impl AsRef<[u8]>) -> Result<(), Problem> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(at(parent))?;
    }
    std::fs::write(path, content).map_err(at(path))
}

/// Puts `given` into the empty directory of a new place.
pub(crate) async fn fill(
    ctx: &Context,
    place: &Place,
    given: &Given,
    pins: &str,
    owner: &GitOwner<'_>,
) -> Result<(), Problem> {
    let home = home(&ctx.data_dir, place.epoch);
    // Left by an earlier try.
    remove_tree(&home, Duration::ZERO)
        .await
        .map_err(at(&home))?;
    std::fs::create_dir_all(&home).map_err(at(&home))?;
    init(&ctx.worktrees.git, place, &home).await?;
    check_out(ctx, place, given, owner).await?;
    face(ctx, place, given, pins).await
}

/// Gives a git worktree of the registered repository, in which nothing git knows is changed, a
/// repository of its own on the way to other code ([`replace`]): `commit` is checked out there.
pub(crate) async fn adopt(
    ctx: &Context,
    place: &Place,
    commit: &str,
    owner: &GitOwner<'_>,
) -> Result<Given, Problem> {
    let home = home(&ctx.data_dir, place.epoch);
    remove_tree(&home, Duration::ZERO)
        .await
        .map_err(at(&home))?;
    std::fs::create_dir_all(&home).map_err(at(&home))?;
    init(&ctx.worktrees.git, place, &home).await?;
    let look = Look::new(ctx, place);
    // Knows no sizes and times: what is there is compared by its content.
    let read = look.command(&["read-tree", commit]).for_attempt(owner);
    look.git.run(read).await.map_err(said)?;
    look.run(&["update-ref", "--no-deref", "HEAD", commit])
        .await?;
    // It leads to the registered repository, whose branches are not the job's.
    clear(&place.path.join(".git")).await.map_err(said)?;
    Ok(Given {
        commit: commit.to_owned(),
        base: commit.to_owned(),
        branch: None,
        known: vec![commit.to_owned()],
    })
}

/// Puts `given` where other code is. Whatever is there is kept first. An ignored file that would be
/// overwritten refuses it: it may be the only copy of something.
pub(crate) async fn replace(
    ctx: &Context,
    place: &Place,
    before: &Given,
    given: &Given,
    pins: &str,
    owner: &GitOwner<'_>,
) -> Result<(), Problem> {
    keep(ctx, place, before, None)
        .await
        .map_err(|why| format!("what is there cannot be kept, so nothing was replaced: {why}"))?;
    check_out(ctx, place, given, owner).await?;
    face(ctx, place, given, pins).await
}

/// Checks out the files. The index says that every file there was kept, so git replaces and
/// deletes them; it still refuses to touch any it does not know and any that changed since.
async fn check_out(
    ctx: &Context,
    place: &Place,
    given: &Given,
    owner: &GitOwner<'_>,
) -> Result<(), Problem> {
    let look = Look::new(ctx, place);
    let command = look
        .command(&["checkout", "--quiet", "--detach", "--no-overwrite-ignore"])
        .arg(&given.commit)
        .arg("--")
        .for_attempt(owner);
    look.git.run(command).await.map(drop).map_err(said)
}

/// Gives the directory a new repository for the job: on the commit and the branch the code came
/// from, with the changes that were not committed there still not committed, and with the tags. What
/// an earlier job made of its repository was kept.
async fn face(ctx: &Context, place: &Place, given: &Given, pins: &str) -> Result<(), Problem> {
    let git = &ctx.worktrees.git;
    let look = Look::new(ctx, place);
    let own = place.path.join(".git");
    clear(&own).await.map_err(at(&own))?;
    init(git, place, &place.path).await?;
    for (name, value) in [
        (
            format!("remote.{REMOTE}.fetch"),
            format!("+refs/heads/*:refs/remotes/{REMOTE}/*"),
        ),
        (format!("remote.{REMOTE}.pushurl"), NO_PUSH.to_owned()),
        // Every other address.
        (format!("url.{NO_PUSH} .pushInsteadOf"), String::new()),
    ] {
        set(git, &own, &name, &value).await?;
    }
    let branch = match &given.branch {
        Some(branch) if is_branch(git, &place.checkout, branch).await => Some(branch),
        _ => None,
    };
    let mut refs = taken_refs(git, place, branch, pins).await?;
    if let Some(branch) = branch {
        if refs.contains(&format!(" refs/remotes/{REMOTE}/{branch}\n")) {
            set(git, &own, &format!("branch.{branch}.remote"), REMOTE).await?;
            let merge = format!("refs/heads/{branch}");
            set(git, &own, &format!("branch.{branch}.merge"), &merge).await?;
        }
        refs.push_str(&format!("{} refs/heads/{branch}\n", given.base));
    }
    write(&own.join("packed-refs"), refs)?;
    let head = match branch {
        Some(branch) => format!("ref: refs/heads/{branch}\n"),
        None => format!("{}\n", given.base),
    };
    write(&own.join("HEAD"), head)?;
    // The node's index knows the sizes and times of the files just written, so that git need not
    // read them all again.
    let index = home(&ctx.data_dir, place.epoch).join("index");
    let from = look.git_dir.join("index");
    std::fs::copy(&from, &index).map_err(at(&from))?;
    if given.commit != given.base {
        let command = look
            .command(&["read-tree", "-m", &given.base])
            .env("GIT_INDEX_FILE", &index);
        look.git.run(command).await.map_err(said)?;
    }
    let to = own.join("index");
    std::fs::copy(&index, &to).map_err(at(&to))?;
    let _ = std::fs::remove_file(&index);
    Ok(())
}

async fn is_branch(git: &Git, dir: &Path, name: &str) -> bool {
    let command = GitCommand::new(dir, ["check-ref-format"])
        .arg(format!("refs/heads/{name}"))
        .timeout(TIMEOUT);
    !name.contains(['\n', '\r']) && git.run(command).await.is_ok()
}

/// The tags of the registered repository, its remote's default branch and `branch` there, as
/// `packed-refs` has them. Refs below `pins` keep the two branches' commits.
async fn taken_refs(
    git: &Git,
    place: &Place,
    branch: Option<&String>,
    pins: &str,
) -> Result<String, Problem> {
    let read = |args: Vec<String>| {
        let command = GitCommand::new(&place.checkout, args)
            .timeout(TIMEOUT)
            .limit(LIST_LIMIT);
        async move { git.output(command).await.map_err(said) }
    };
    let words = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let mut wanted = Vec::new();
    let default = read(words(&[
        "symbolic-ref",
        "--quiet",
        &format!("refs/remotes/{REMOTE}/HEAD"),
    ]))
    .await?;
    if default.success {
        wanted.push(default.stdout.trim().to_owned());
    }
    if let Some(branch) = branch {
        wanted.push(format!("refs/remotes/{REMOTE}/{branch}"));
    }
    wanted.sort();
    wanted.dedup();
    let list = read(words(&[
        "for-each-ref",
        "--format=%(objectname) %(refname)",
        "refs/tags",
        &format!("refs/remotes/{REMOTE}"),
    ]))
    .await?;
    if !list.success {
        return Err(list.stderr);
    }
    let mut refs = String::new();
    let mut pinned = 0;
    for line in list.stdout.lines() {
        let Some((commit, name)) = line.split_once(' ') else {
            continue;
        };
        if !name.starts_with("refs/tags/") {
            if !wanted.iter().any(|w| w == name) {
                continue;
            }
            let pin = GitCommand::new(&place.checkout, ["update-ref"])
                .arg(format!("{pins}/remote-{pinned}"))
                .arg(commit)
                .timeout(TIMEOUT);
            git.run(pin).await.map_err(said)?;
            pinned += 1;
        }
        refs.push_str(line);
        refs.push('\n');
    }
    Ok(refs)
}

/// What the job's repository holds that is not in its files.
#[derive(Debug, Default)]
struct Made {
    /// The commit checked out.
    head: Option<String>,
    /// Names below [`CHANGES_NOW_REF`]'s directory, and what they lead to.
    refs: Vec<(String, String)>,
}

/// Refuses a repository of a job in which git would follow a path the job chose, already to read its
/// refs: settings that include other files, objects borrowed from elsewhere. Windows logs in to another
/// machine that such a path names.
fn leads_nowhere(look: &Look<'_>, own: &Path) -> Result<(), Problem> {
    for name in ["config", "config.worktree"] {
        let file = own.join(name);
        let text = match file.symlink_metadata() {
            Ok(meta) if meta.is_file() => std::fs::read(&file).map_err(at(&file))?,
            Ok(_) => return Err(format!("its `{name}` was replaced by something else")),
            Err(_) => continue,
        };
        let text = String::from_utf8_lossy(&text).to_ascii_lowercase();
        // `[include]` and `[includeIf "..."]`, wherever the line has it.
        if text.replace([' ', '\t'], "").contains("[include") {
            return Err("its git settings include other files".to_owned());
        }
    }
    let read = |dir: &Path| {
        std::fs::read_to_string(dir.join("objects").join("info").join("alternates"))
            .unwrap_or_default()
    };
    let ours = read(&look.git_dir);
    let ours = ours.lines().next().unwrap_or_default();
    if read(own).lines().any(|line| line != ours) {
        return Err("its repository borrows objects from elsewhere".to_owned());
    }
    Ok(())
}

/// Reads the refs a job made. Whatever else it did to its repository, only commits come from it.
async fn made(look: &Look<'_>, given: &Given) -> Result<Made, Problem> {
    let own = look.place.path.join(".git");
    match own.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        // It was deleted, and its commits with it, before the node could see them.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Made::default()),
        Err(e) => return Err(at(&own)(e)),
        Ok(_) => return Err("its `.git` was replaced by something else".to_owned()),
    }
    // Another repository's branches are not the job's.
    if own.join("commondir").symlink_metadata().is_ok() {
        return Err("its `.git` leads to another repository".to_owned());
    }
    leads_nowhere(look, &own)?;
    let mut made = Made {
        head: look
            .theirs(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
            .await
            .ok()
            .and_then(|text| id(&text).ok()),
        refs: Vec::new(),
    };
    let registered = GitCommand::new(
        &look.place.checkout,
        [
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/tags",
        ],
    );
    let registered = look
        .git
        .run(registered.timeout(TIMEOUT).limit(LIST_LIMIT))
        .await
        .map_err(said)?;
    let registered: std::collections::HashSet<&str> = registered.lines().collect();
    let list = look
        .theirs(&[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/heads",
            "refs/tags",
        ])
        .await?;
    for line in list.lines().filter(|line| !registered.contains(line)) {
        let Some((commit, name)) = line.split_once(' ') else {
            continue;
        };
        let short = name.strip_prefix("refs/").unwrap_or(name);
        let untouched = given.branch.as_deref() == short.strip_prefix("heads/")
            && commit.eq_ignore_ascii_case(&given.base);
        if !untouched {
            made.refs.push((short.to_owned(), id(commit)?));
        }
    }
    if look
        .theirs(&["for-each-ref", "refs/stash"])
        .await?
        .trim()
        .is_empty()
    {
        return Ok(made);
    }
    // The earlier ones are only in the log of the ref.
    let stashes = look
        .theirs(&["rev-list", "--walk-reflogs", "refs/stash"])
        .await?;
    for (index, commit) in stashes.lines().enumerate() {
        made.refs.push((format!("stash/{index}"), id(commit)?));
    }
    Ok(made)
}

/// Refuses what git would not keep as it is, and too much of it.
async fn check_files(look: &Look<'_>) -> Result<(), Problem> {
    let list = [
        "ls-files",
        "--others",
        "--modified",
        "--exclude-per-directory=.gitignore",
        "-z",
    ];
    let list = look.git.output(look.command(&list)).await.map_err(said)?;
    // git goes on without a directory it cannot read, and says so.
    if !list.success || !list.stderr.is_empty() {
        return Err(list.stderr);
    }
    let mut bytes = 0u64;
    for name in list.stdout.split('\0').filter(|name| !name.is_empty()) {
        if name.ends_with('/') {
            return Err(format!(
                "`{name}` is a repository of its own, whose content git does not take"
            ));
        }
        if let Ok(meta) = look.place.path.join(name).symlink_metadata() {
            bytes = bytes.saturating_add(meta.len());
        }
    }
    if bytes > MAX_KEPT_CODE_BYTES {
        return Err(format!(
            "new and changed files that git does not ignore have {} MiB, more than the {} that are \
             kept: delete them or let `.gitignore` name them",
            bytes >> 20,
            MAX_KEPT_CODE_BYTES >> 20
        ));
    }
    Ok(())
}

/// Lets the node's git directory read the job's commits, as long as that repository is there.
fn lend(look: &Look<'_>) -> Result<(), Problem> {
    let file = look.git_dir.join("objects").join("info").join("alternates");
    let text = std::fs::read_to_string(&file).map_err(at(&file))?;
    let theirs = look.place.path.join(".git").join("objects");
    let first = text.lines().next().unwrap_or_default();
    let mut wanted = format!("{first}\n");
    if theirs.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        wanted.push_str(&format!("{}\n", slashes(&theirs)));
    }
    if wanted != text {
        write(&file, wanted)?;
    }
    Ok(())
}

/// Looks at what is in a directory and keeps it: afterwards every file there is either as it was
/// given, ignored by git, or in the bundle. `attempt` is the one that just ended, `None` before
/// something is replaced or removed. The caller holds the directory's lock, and nothing runs there.
///
/// The same content is not kept twice.
pub(crate) async fn keep(
    ctx: &Context,
    place: &Place,
    given: &Given,
    attempt: Option<LeaseEpoch>,
) -> Result<Changes, Problem> {
    if !root_is_there(&place.path) || full_form(&place.path).map_err(said)?.is_none() {
        return Err("the directory is not there: its disk may be away".to_owned());
    }
    let look = Look::new(ctx, place);
    let made = made(&look, given).await?;
    lend(&look)?;
    check_files(&look).await?;
    let added = look.command(&["add", "--all", "--", "."]);
    let added = look.git.output(added).await.map_err(said)?;
    if !added.success || added.stderr.contains("could not open directory") {
        return Err(added.stderr);
    }
    let staged = look.run(&["ls-files", "--stage", "-z"]).await?;
    if let Some(entry) = staged.split('\0').find(|e| e.starts_with("160000 ")) {
        let name = entry.split_once('\t').map_or(entry, |(_, name)| name);
        return Err(format!("`{name}` is a repository of its own"));
    }
    let tree = id(&look.run(&["write-tree"]).await?)?;
    let head = made.head.clone().unwrap_or_else(|| given.base.clone());
    let sent_tree = format!("{}^{{tree}}", given.commit);
    let sent_tree = id(&look.run(&["rev-parse", "--verify", &sent_tree]).await?)?;
    let now = commit(&look, &tree, &head).await?;
    // From here on git takes every file it knows there for one that may be replaced.
    look.run(&["update-ref", "--no-deref", "HEAD", &now])
        .await?;
    let mut changes = Changes::default();
    if tree == sent_tree && head == given.base && made.refs.is_empty() {
        note(ctx, place, attempt, None)?;
        return Ok(changes);
    }
    (changes.files, changes.count) = changed(&look, &given.commit, &now).await?;
    let mut refs = vec![
        (CHANGES_SENT_REF.to_owned(), given.commit.clone()),
        (CHANGES_NOW_REF.to_owned(), now),
    ];
    let below = CHANGES_NOW_REF.trim_end_matches("now");
    refs.extend(
        made.refs
            .into_iter()
            .map(|(name, commit)| (format!("{below}{name}"), commit)),
    );
    let mut count = look
        .command(&["rev-list", "--count", &head])
        .arg("--not")
        .arg(&given.base);
    for known in &given.known {
        count = count.arg(known);
    }
    let count = look.git.run(count).await.map_err(said)?;
    changes.commits = count.trim().parse().unwrap_or(0);
    let signature = Sha256Digest::of(format!("{refs:?}").as_bytes()).to_hex();
    let kept = match kept_already(&ctx.store, place.epoch, &signature).map_err(said)? {
        Some(kept) => kept,
        None => pack(ctx, &look, given, &refs).await?,
    };
    note(ctx, place, attempt, Some((&kept, &signature)))?;
    changes.bundle = Some(kept);
    Ok(changes)
}

/// The commit of `tree` on top of `head`.
async fn commit(look: &Look<'_>, tree: &str, head: &str) -> Result<String, Problem> {
    let date = look
        .run(&["log", "-1", "--no-show-signature", "--format=%ct", head])
        .await?;
    let date = format!("@{} +0000", date.trim());
    let mut command = look
        .command(&["commit-tree", tree, "-p", head, "-m", "As the job left it"])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date);
    for (name, value) in AUTHOR {
        command = command.env(name, value);
    }
    id(&look.git.run(command).await.map_err(said)?)
}

/// The files that differ: the first ones, and how many there are.
async fn changed(
    look: &Look<'_>,
    sent: &str,
    now: &str,
) -> Result<(Vec<ChangedFile>, u32), Problem> {
    let list = look
        .run(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            sent,
            now,
        ])
        .await?;
    let mut parts = list.split('\0');
    let (mut files, mut count) = (Vec::new(), 0u32);
    while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
        count = count.saturating_add(1);
        if files.len() < MAX_LISTED_CHANGES && path.len() <= MAX_PATH_BYTES / 4 {
            files.push(ChangedFile {
                path: path.to_owned(),
                change: match status {
                    "A" => ChangeKind::Added,
                    "D" => ChangeKind::Deleted,
                    _ => ChangeKind::Modified,
                },
            });
        }
    }
    Ok((files, count))
}

/// Writes the bundle.
async fn pack(
    ctx: &Context,
    look: &Look<'_>,
    given: &Given,
    refs: &[(String, String)],
) -> Result<(PathBuf, BlobRef), Problem> {
    let old = look
        .run(&["for-each-ref", "--format=%(refname)", "refs/qarig"])
        .await?;
    for name in old.lines() {
        look.run(&["update-ref", "-d", name]).await?;
    }
    for (name, commit) in refs {
        look.run(&["update-ref", name, commit]).await?;
    }
    let dir = ctx.data_dir.join(KEPT);
    std::fs::create_dir_all(&dir).map_err(at(&dir))?;
    check_room(ctx, &dir, 0).map_err(|e| e.detail)?;
    let part = dir.join(format!("{}.part", look.place.epoch.get()));
    let mut command = look
        .command(&["bundle", "create", "--quiet"])
        .arg(&part)
        .arg("--glob=refs/qarig/changes/*")
        .arg("--not");
    for known in &given.known {
        command = command.arg(known);
    }
    let packed = async {
        look.git.run(command).await.map_err(said)?;
        let (sha256, size) = digest_file(&part).await.map_err(at(&part))?;
        if size > MAX_KEPT_CODE_BYTES {
            return Err(format!(
                "what changed packs to {} MiB, more than is kept",
                size >> 20
            ));
        }
        let path = dir.join(format!("{}.bundle", sha256.to_hex()));
        std::fs::rename(&part, &path).map_err(at(&path))?;
        Ok((
            path,
            BlobRef {
                sha256,
                size,
                media_type: Some(BUNDLE_MEDIA_TYPE.to_owned()),
            },
        ))
    }
    .await;
    if packed.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    packed
}

/// The bundle of the same content, if it is there.
fn kept_already(
    store: &Store,
    worktree: LeaseEpoch,
    signature: &str,
) -> Result<Option<(PathBuf, BlobRef)>, DbError> {
    let row: Option<(String, String, i64)> = store.with_conn(|conn| {
        conn.query_row(
            "SELECT path, sha256, size FROM kept_code
              WHERE worktree = ?1 AND signature = ?2 AND path IS NOT NULL AND removed_at_ms IS NULL
              ORDER BY id DESC LIMIT 1",
            params![epoch_i64(worktree), signature],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
    })?;
    Ok(row.and_then(|(path, sha256, size)| {
        let path = PathBuf::from(path);
        let size = u64::try_from(size).ok()?;
        let there = std::fs::metadata(&path).is_ok_and(|meta| meta.len() == size);
        let sha256 = sha256.parse().ok().filter(|_| there)?;
        Some((
            path,
            BlobRef {
                sha256,
                size,
                media_type: Some(BUNDLE_MEDIA_TYPE.to_owned()),
            },
        ))
    }))
}

/// Records that a directory was looked at, and what was kept.
fn note(
    ctx: &Context,
    place: &Place,
    attempt: Option<LeaseEpoch>,
    kept: Option<(&(PathBuf, BlobRef), &str)>,
) -> Result<(), Problem> {
    ctx.store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO kept_code (worktree, lease_epoch, path, sha256, size, signature, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    epoch_i64(place.epoch),
                    attempt.map(epoch_i64),
                    kept.map(|((path, _), _)| path.to_string_lossy().into_owned()),
                    kept.map(|((_, blob), _)| blob.sha256.to_hex()),
                    kept.map(|((_, blob), _)| i64::try_from(blob.size).unwrap_or(i64::MAX)),
                    kept.map(|(_, signature)| signature),
                    now_ms()
                ],
            )
        })
        .map(drop)
        .map_err(|e| format!("it cannot be recorded: {e}"))
}

/// Removes the node's git directory for a directory that is gone. What was kept of it stays.
pub(crate) async fn forget(data_dir: &Path, epoch: LeaseEpoch) -> Result<(), Problem> {
    let home = home(data_dir, epoch);
    remove_tree(&home, Duration::from_secs(1))
        .await
        .map_err(at(&home))
}

/// Removes what was kept before `before` (milliseconds since the Unix epoch).
pub(crate) fn expire(store: &Store, before: i64) -> Result<(), DbError> {
    let old: Vec<String> = store.with_conn(|conn| {
        conn.prepare(
            "SELECT path FROM kept_code WHERE path IS NOT NULL AND removed_at_ms IS NULL
              GROUP BY path HAVING max(created_at_ms) < ?1",
        )?
        .query_map([before], |row| row.get(0))?
        .collect()
    })?;
    for path in old {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(error = %e, path, "a copy of changed code cannot be removed yet");
                continue;
            }
            _ => {}
        }
        store.with_conn(|conn| {
            conn.execute(
                "UPDATE kept_code SET removed_at_ms = ?1 WHERE path = ?2",
                params![now_ms(), path],
            )
        })?;
    }
    Ok(())
}

/// Why git could not check out, as far as another try may help.
pub(crate) fn may_work_later(why: &str) -> bool {
    [".lock", "unable to access", "promisor", "No space"]
        .iter()
        .any(|sign| why.contains(sign))
}
