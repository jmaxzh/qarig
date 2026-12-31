//! Directories with the code of a job (ADRs 0041 and 0048): a version of the repository, or code that came along.
//!
//! Such a directory has a repository of its own, which borrows the objects of the registered one: its
//! branches, stashes and settings are nobody else's, and nothing can be pushed from it ([`face`]). With code that
//! came along it is on the commit and the branch the code was on where it came from, with the changes that were not
//! committed there not committed here; with a version of the repository it is on that commit and on no branch.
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
//! it, so whatever would overwrite one is refused. The git worktrees of the registered repository that nodes made before
//! ADR 0048 are kept the same way before they go for their age ([`keep_worktree`], ADR 0047).

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use qarig_platform::paths;
use qarig_protocol::Sha256Digest;
use qarig_protocol::domain::{CHANGES_NOW_REF, CHANGES_SENT_REF, ChangeKind, ChangedFile, NO_PUSH};
use qarig_protocol::ids::LeaseEpoch;
use qarig_protocol::node::blob::BlobRef;
use qarig_protocol::node::limits::{MAX_KEPT_CODE_BYTES, MAX_LISTED_CHANGES, MAX_PATH_BYTES};
use rusqlite::{OptionalExtension, params};

use crate::blob::digest_file;
use crate::context::Context;
use crate::db::DbError;
use crate::files::{check_room, clear};
use crate::readahead::read_ahead;
use crate::repos::{Git, GitCommand, GitOwner, Hooks, REMOTE, known_below};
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

/// Settings of the registered repository that a directory needs as well: how files are written, also by
/// the filters its owner configured, and how to reach the remote.
const TAKEN_SETTINGS: &str = r"^(core\.(autocrlf|eol|longpaths|sshcommand)|credential\..*|filter\..*|http\..*|lfs\..*|url\..*\.insteadof|extensions\.partialclone|remote\.origin\.(url|promisor|partialclonefilter))$";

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
    /// Other code was on its way into the directory and has not arrived as a whole: only code may go
    /// there next, no job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unfinished: bool,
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
    hooks: Hooks,
}

impl<'a> Look<'a> {
    fn new(ctx: &'a Context, place: &'a Place) -> Self {
        Self {
            git: &ctx.worktrees.git,
            place,
            git_dir: home(&ctx.data_dir, place.epoch).join(".git"),
            hooks: Hooks::new(),
        }
    }

    /// A command on the directory's files with the node's own git directory, never the one the job had.
    fn command(&self, args: &[&str]) -> GitCommand<'_> {
        let mut command = GitCommand::new(&self.place.path, args)
            .timeout(TIMEOUT)
            .limit(LIST_LIMIT)
            .hooks(&self.hooks)
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.place.path)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        for setting in [
            "core.untrackedCache=false",
            "core.splitIndex=false",
            "core.sparseCheckout=false",
            "core.checkStat=default",
            // Otherwise a checkout marks every file as one not to look at again.
            "core.ignoreStat=false",
            "core.longpaths=true",
            "core.safecrlf=false",
            // Only the repository's own `.gitignore` files say what is not worth keeping.
            "core.excludesFile=/dev/null",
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
        self.theirs_with(args, "").await
    }

    /// The same with something to read.
    async fn theirs_with(&self, args: &[&str], input: &str) -> Result<String, Problem> {
        let command = GitCommand::new(&self.place.path, args)
            .timeout(TIMEOUT)
            .limit(LIST_LIMIT)
            .input(input)
            .env("GIT_DIR", self.place.path.join(".git"))
            // Not where its settings say.
            .env("GIT_WORK_TREE", &self.place.path)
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

/// The git directory of the registered repository, whose objects are borrowed, and its object format.
async fn borrowed(git: &Git, checkout: &Path) -> Result<(PathBuf, String), Problem> {
    let what = ["rev-parse", "--show-object-format", "--git-common-dir"];
    let what = git.run(GitCommand::new(checkout, what).timeout(TIMEOUT));
    let what = what.await.map_err(said)?;
    let (format, common) = what.split_once('\n').unwrap_or_default();
    let common = checkout.join(common.trim_end());
    let common = std::fs::canonicalize(&common).map_err(at(&common))?;
    Ok((paths::plain(&common), format.trim().to_owned()))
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

/// Makes the node's own repository in `dir`, as [`init`] does. It shares the store of Git LFS, so that nothing is
/// downloaded twice; a job's repository only looks there (git-lfs goes by the borrowed objects), since `git lfs prune`
/// there would remove what it does not know. The owner's programs that write files run from the owner's checkout, not as
/// a job left them.
async fn init_own(git: &Git, place: &Place, dir: &Path) -> Result<PathBuf, Problem> {
    let own = init(git, place, dir).await?;
    let ((common, _), settings) = tokio::try_join!(
        borrowed(git, &place.checkout),
        taken_settings(git, &place.checkout)
    )?;
    let store = settings
        .iter()
        .rev()
        .find(|(name, _)| name == "lfs.storage");
    let store = common.join(store.map_or("lfs", |(_, store)| store));
    let mut more = vec![("lfs.storage".to_owned(), slashes(&store))];
    for (name, value) in &settings {
        let program = [".clean", ".smudge", ".process"]
            .iter()
            .any(|end| name.ends_with(end));
        if name.starts_with("filter.") && program {
            more.push((name.clone(), from_checkout(value, &place.checkout)));
        }
    }
    add_settings(&own, &more)?;
    Ok(own)
}

/// A command line in which files of the registered checkout are named by their whole path.
fn from_checkout(command: &str, checkout: &Path) -> String {
    let words = command.split(' ').map(|word| {
        let plain = word.trim_matches(['"', '\'']);
        let relative = !plain.is_empty() && Path::new(plain).is_relative();
        if relative && checkout.join(plain).is_file() {
            format!("\"{}\"", slashes(&checkout.join(plain)))
        } else {
            word.to_owned()
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

/// Makes an empty repository in `dir` that borrows the objects of the registered one.
async fn init(git: &Git, place: &Place, dir: &Path) -> Result<PathBuf, Problem> {
    let ((common, format), settings) = tokio::try_join!(
        borrowed(git, &place.checkout),
        taken_settings(git, &place.checkout)
    )?;
    let init = GitCommand::new(dir, ["init", "--quiet", "--template="])
        .arg(format!("--object-format={format}"))
        // Its refs are written as files.
        .env("GIT_DEFAULT_REF_FORMAT", "files")
        .timeout(TIMEOUT);
    git.run(init).await.map_err(said)?;
    let own = dir.join(".git");
    let mut settings = settings;
    settings.retain(|(name, _)| name != "lfs.storage");
    add_settings(&own, &settings)?;
    write(
        &own.join("objects").join("info").join("alternates"),
        format!("{}\n", slashes(&common.join("objects"))),
    )?;
    // The keys of git-crypt, whose filter was taken over.
    let keys = common.join("git-crypt");
    if keys.is_dir() {
        copy_directory(&keys, &own.join("git-crypt"))?;
    }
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

/// Copies the files of a directory of the registered repository.
fn copy_directory(from: &Path, to: &Path) -> Result<(), Problem> {
    std::fs::create_dir_all(to).map_err(at(to))?;
    for entry in std::fs::read_dir(from).map_err(at(from))? {
        let entry = entry.map_err(at(from))?;
        let (path, to) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            copy_directory(&path, &to)?;
        } else {
            std::fs::copy(&path, &to).map_err(at(&path))?;
        }
    }
    Ok(())
}

/// Adds to the settings of a repository only the node has used so far.
fn add_settings(own: &Path, settings: &[(String, String)]) -> Result<(), Problem> {
    let file = own.join("config");
    let mut text = std::fs::read_to_string(&file).map_err(at(&file))?;
    for (name, value) in settings {
        text.push_str(&setting(name, value));
    }
    write(&file, text)
}

/// `section.subsection.name` and its value as a configuration file has them.
fn setting(name: &str, value: &str) -> String {
    let (section, name) = name.split_once('.').unwrap_or((name, ""));
    let (sub, name) = match name.rsplit_once('.') {
        Some((sub, name)) => (Some(sub), name),
        None => (None, name),
    };
    let quoted = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
    let sub = sub.map(|sub| format!(" \"{}\"", quoted(sub)));
    format!(
        "[{section}{}]\n\t{name} = \"{}\"\n",
        sub.unwrap_or_default(),
        quoted(value).replace('\n', "\\n")
    )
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
    init_own(&ctx.worktrees.git, place, &home).await?;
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
    compare_with(ctx, place, commit, Some(owner)).await?;
    Ok(Given {
        commit: commit.to_owned(),
        base: commit.to_owned(),
        branch: None,
        known: known_below(&ctx.worktrees.git, &place.checkout, commit)
            .await
            .map_err(said)?,
        // Its `.git` still leads to the registered repository.
        unfinished: true,
    })
}

/// Makes the node's own git directory for a git worktree of the registered repository, in which the files
/// there are compared with those of `commit`.
async fn compare_with<'a>(
    ctx: &'a Context,
    place: &'a Place,
    commit: &str,
    owner: Option<&GitOwner<'_>>,
) -> Result<Look<'a>, Problem> {
    let home = home(&ctx.data_dir, place.epoch);
    remove_tree(&home, Duration::ZERO)
        .await
        .map_err(at(&home))?;
    std::fs::create_dir_all(&home).map_err(at(&home))?;
    init_own(&ctx.worktrees.git, place, &home).await?;
    let look = Look::new(ctx, place);
    // Knows no sizes and times: what is there is compared by its content.
    let mut read = look.command(&["read-tree", commit]);
    if let Some(owner) = owner {
        read = read.for_attempt(owner);
    }
    look.git.run(read).await.map_err(said)?;
    look.run(&["update-ref", "--no-deref", "HEAD", commit])
        .await?;
    let files = look.run(&["ls-files", "-z"]).await?;
    read_ahead(&place.path, &files).await;
    Ok(look)
}

/// What only a git worktree of the registered repository has ([`keep_worktree`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Own {
    /// What is checked out.
    pub head: String,
    /// The latest commits below it that the repository's remote or a tag has: what need not be kept.
    /// The first is what changes are measured from.
    pub known: Vec<String>,
    /// Commits that were checked out in it and that nothing else leads to.
    pub commits: Vec<String>,
}

/// Keeps what only a git worktree has, before it is removed: every file git does not ignore that differs,
/// and the commits made there. Afterwards all of it is in a bundle, which was read back. Returns the commit
/// the changes are measured from as well. The caller holds the directory's lock, nothing runs there,
/// and it is still a worktree of the registered repository.
pub(crate) async fn keep_worktree(
    ctx: &Context,
    place: &Place,
    own: Own,
) -> Result<(String, Changes), Problem> {
    let Some(from) = own.known.first().cloned() else {
        return Err("none of its commits is on the remote or a tag".to_owned());
    };
    let look = compare_with(ctx, place, &from, None).await?;
    let given = Given {
        commit: from.clone(),
        base: from.clone(),
        branch: None,
        known: own.known,
        unfinished: false,
    };
    let differs = check_files(&look).await?;
    let tree = tree(&look, &differs).await?;
    let made = Made {
        head: Some(own.head),
        refs: (0..)
            .zip(own.commits)
            .map(|(n, commit): (u32, _)| (format!("log/{n}"), commit))
            .collect(),
        ..Made::default()
    };
    let changes = changes_of(ctx, &look, &given, &tree, made, None).await?;
    if let Some((path, _)) = &changes.bundle {
        read_back(ctx, place, path, &tree).await?;
    }
    Ok((from, changes))
}

/// Unpacks a bundle into a repository that has only what the registered one has, which checks every
/// object, and looks whether its files are `tree`: after this the originals go.
async fn read_back(ctx: &Context, place: &Place, bundle: &Path, tree: &str) -> Result<(), Problem> {
    let git = &ctx.worktrees.git;
    let dir = home(&ctx.data_dir, place.epoch).join("check");
    std::fs::create_dir_all(&dir).map_err(at(&dir))?;
    let own = init(git, place, &dir).await?;
    let command = |args: &[&str]| {
        GitCommand::new(&dir, args)
            .timeout(TIMEOUT)
            .limit(LIST_LIMIT)
            .env("GIT_DIR", &own)
            // In a partial clone what the copy builds on can be at the remote only.
            .env("GIT_NO_LAZY_FETCH", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
    };
    let unpacked = async {
        let heads = git
            .run(command(&["bundle", "unbundle"]).arg(bundle))
            .await
            .map_err(said)?;
        let now = heads
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find(|(_, name)| *name == CHANGES_NOW_REF)
            .map(|(commit, _)| format!("{commit}^{{tree}}"))
            .ok_or("its files are not in it")?;
        let read = git
            .run(command(&["rev-parse", "--verify", &now]))
            .await
            .map_err(said)?;
        id(&read)
    };
    let read = unpacked.await;
    let _ = remove_tree(&dir, Duration::ZERO).await;
    match read {
        Ok(read) if read == tree => Ok(()),
        Ok(_) => Err("the copy has other files than the directory".to_owned()),
        Err(why) => Err(format!("the copy cannot be read back: {why}")),
    }
}

/// Looks whether what [`keep`] kept can be had back, before the directory goes.
pub(crate) async fn check_kept(
    ctx: &Context,
    place: &Place,
    changes: &Changes,
) -> Result<(), Problem> {
    let Some((bundle, _)) = &changes.bundle else {
        return Ok(());
    };
    let look = Look::new(ctx, place);
    // Every file as it was kept, or as it was given.
    let tree = id(&look.run(&["rev-parse", "--verify", "HEAD^{tree}"]).await?)?;
    read_back(ctx, place, bundle, &tree).await
}

/// The commit a job goes on from when it takes the directory as it is: the one checked out there. That of code
/// with changes that were not committed names those too, and stays.
pub(crate) async fn head(ctx: &Context, place: &Place, given: &Given) -> String {
    let look = Look::new(ctx, place);
    let checked_out = async {
        own_repository(&look)?.ok_or("it has no repository any more")?;
        id(&look
            .theirs(&["rev-parse", "--verify", "HEAD^{commit}"])
            .await?)
    };
    if given.commit != given.base {
        return given.commit.clone();
    }
    checked_out.await.unwrap_or_else(|_| given.commit.clone())
}

/// Why other code could not be put into a directory.
pub(crate) struct Broken {
    pub why: Problem,
    /// Whether every file is as it was.
    pub untouched: bool,
}

/// Puts `given` where other code is, right after [`keep`] kept that. An ignored file that would be
/// overwritten refuses it: it may be the only copy of something.
pub(crate) async fn replace(
    ctx: &Context,
    place: &Place,
    given: &Given,
    pins: &str,
    owner: &GitOwner<'_>,
) -> Result<(), Broken> {
    if let Err(why) = check_out(ctx, place, given, owner).await {
        let look = Look::new(ctx, place);
        let same = async {
            unlock(&look);
            let differs = check_files(&look).await?;
            let now = tree(&look, &differs).await?;
            let before = id(&look.run(&["rev-parse", "--verify", "HEAD^{tree}"]).await?)?;
            Ok::<_, Problem>(now == before)
        };
        return Err(Broken {
            why,
            untouched: same.await.unwrap_or(false),
        });
    }
    let made = face(ctx, place, given, pins).await;
    made.map_err(|why| Broken {
        why,
        untouched: false,
    })
}

/// Removes locks a git left that was ended. Nobody but the node uses this git directory, and it holds
/// the lock of the place.
fn unlock(look: &Look<'_>) {
    for name in ["index.lock", "HEAD.lock", "packed-refs.lock", "config.lock"] {
        let _ = std::fs::remove_file(look.git_dir.join(name));
    }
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
        // A partial clone gets what it has not from the remote, as for any checkout.
        .env("GIT_NO_LAZY_FETCH", "0")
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
    // The node's index knows the sizes and times of the files just written, so that git need not
    // read them all again.
    let index = home(&ctx.data_dir, place.epoch).join("index");
    let make_index = async {
        // Left by a git that was ended.
        let _ = std::fs::remove_file(index.with_extension("lock"));
        let from = look.git_dir.join("index");
        std::fs::copy(&from, &index).map_err(at(&from))?;
        if given.commit != given.base {
            let command = look
                .command(&["read-tree", "-m", &given.base])
                .env("GIT_INDEX_FILE", &index);
            look.git.run(command).await.map_err(said)?;
        }
        Ok::<_, Problem>(())
    };
    let make_refs = async {
        let branch = match &given.branch {
            Some(branch) if is_branch(git, &place.checkout, branch).await => Some(branch),
            _ => None,
        };
        let refs = taken_refs(git, place, given, branch, pins).await?;
        Ok::<_, Problem>((branch, refs))
    };
    // None of them needs another. Each ends by itself: a git that is ended leaves its locks.
    let (made, indexed, refs) = tokio::join!(init(git, place, &place.path), make_index, make_refs);
    made?;
    indexed?;
    let (branch, mut refs) = refs?;
    let mut settings = vec![
        (
            format!("remote.{REMOTE}.fetch"),
            format!("+refs/heads/*:refs/remotes/{REMOTE}/*"),
        ),
        (format!("remote.{REMOTE}.pushurl"), NO_PUSH.to_owned()),
        // Every other address.
        (format!("url.{NO_PUSH} .pushInsteadOf"), String::new()),
    ];
    // Unless the user's own settings lead that address elsewhere: the longer rule counts.
    let hook = own.join("hooks").join("pre-push");
    let said = NO_PUSH.trim_start_matches("./");
    write(&hook, format!("#!/bin/sh\necho '{said}' >&2\nexit 1\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
            .map_err(at(&hook))?;
    }
    if let Some(branch) = branch {
        if refs.contains(&format!(" refs/remotes/{REMOTE}/{branch}\n")) {
            settings.extend([
                (format!("branch.{branch}.remote"), REMOTE.to_owned()),
                (
                    format!("branch.{branch}.merge"),
                    format!("refs/heads/{branch}"),
                ),
            ]);
        }
        refs.push_str(&format!("{} refs/heads/{branch}\n", given.base));
    }
    add_settings(&own, &settings)?;
    write(&own.join("packed-refs"), refs)?;
    let head = match branch {
        Some(branch) => format!("ref: refs/heads/{branch}\n"),
        None => format!("{}\n", given.base),
    };
    write(&own.join("HEAD"), head)?;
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

/// The tags of the registered repository, its remote's default branch, `branch` there and those that are on
/// the commit checked out, as `packed-refs` has them. Refs below `pins` keep the branches' commits.
async fn taken_refs(
    git: &Git,
    place: &Place,
    given: &Given,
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
            let here = commit == given.base && !name.ends_with("/HEAD");
            if !here && !wanted.iter().any(|w| w == name) {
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
    /// What the remote has, by its branches as the job's repository knows them and the tags of the registered one.
    remote: Vec<String>,
}

impl Made {
    /// Those of `commits` that the remote has: checked out or fetched by the job, not made by it.
    async fn on_remote(
        &self,
        look: &Look<'_>,
        commits: &[String],
    ) -> std::collections::HashSet<String> {
        let mut found = std::collections::HashSet::new();
        if self.remote.is_empty() || commits.is_empty() {
            return found;
        }
        let mut input = String::new();
        for commit in commits {
            input.push_str(&format!("{commit}\n"));
        }
        for commit in &self.remote {
            input.push_str(&format!("^{commit}\n"));
        }
        // When that cannot be told, all of them are kept.
        let args = ["rev-list", "--ignore-missing", "--stdin"];
        if let Ok(others) = look.theirs_with(&args, &input).await {
            let others: std::collections::HashSet<&str> = others.lines().collect();
            found.extend(
                commits
                    .iter()
                    .filter(|commit| !others.contains(commit.as_str()))
                    .cloned(),
            );
        }
        found
    }
}

/// How refs are listed: what one leads to, its name, and for an annotated tag the commit.
const REF_FORMAT: &str = "--format=%(objectname) %(refname) %(*objectname)";

fn ref_line(line: &str) -> Option<(&str, &str, &str)> {
    let mut words = line.split(' ');
    let (object, name) = (words.next()?, words.next()?);
    let commit = words.next().filter(|commit| !commit.is_empty());
    Some((object, name, commit.unwrap_or(object)))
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

/// The job's repository, `None` when there is none any more. An error when it leads elsewhere.
fn own_repository(look: &Look<'_>) -> Result<Option<PathBuf>, Problem> {
    let own = look.place.path.join(".git");
    match own.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(at(&own)(e)),
        // It was deleted, or something else is there that only leads to a repository: what was made
        // here went before the node could see it, and what is elsewhere is not the job's.
        _ => return Ok(None),
    }
    // Another repository's branches are not the job's.
    if own.join("commondir").symlink_metadata().is_ok() {
        return Err("its `.git` leads to another repository".to_owned());
    }
    leads_nowhere(look, &own)?;
    Ok(Some(own))
}

/// Where git notes the changes it put aside for the time of a rebase or a merge that is not over; no ref names
/// them (`--autostash`).
const PUT_ASIDE: [&str; 3] = [
    "rebase-merge/autostash",
    "rebase-apply/autostash",
    "MERGE_AUTOSTASH",
];

/// The commits [`PUT_ASIDE`] names.
fn put_aside(own: &Path) -> Result<Vec<String>, Problem> {
    let mut found = Vec::new();
    for name in PUT_ASIDE {
        let file = own.join(name);
        let real = file
            .parent()
            .is_some_and(|dir| dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()));
        if !real || file.symlink_metadata().is_err() {
            continue;
        }
        match file.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() < 256 => {
                found.push(id(&std::fs::read_to_string(&file).map_err(at(&file))?)?);
            }
            _ => return Err(format!("its `{name}` was replaced by something else")),
        }
    }
    Ok(found)
}

/// Reads the refs a job made. Whatever else it did to its repository, only commits come from it.
async fn made(look: &Look<'_>, given: &Given) -> Result<Made, Problem> {
    let Some(own) = own_repository(look)? else {
        return Ok(Made::default());
    };
    let registered = GitCommand::new(
        &look.place.checkout,
        ["for-each-ref", REF_FORMAT, "refs/tags"],
    );
    let remote = format!("refs/remotes/{REMOTE}");
    let refs = [
        "for-each-ref",
        REF_FORMAT,
        "refs/heads",
        "refs/tags",
        "refs/stash",
        &remote,
    ];
    let head = ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"];
    let (head, registered, list) = tokio::join!(
        look.theirs(&head),
        look.git.run(registered.timeout(TIMEOUT).limit(LIST_LIMIT)),
        look.theirs(&refs),
    );
    let mut made = Made {
        head: head.ok().and_then(|text| id(&text).ok()),
        ..Made::default()
    };
    let registered = registered.map_err(said)?;
    let registered: std::collections::HashSet<&str> = registered.lines().collect();
    let list = list?;
    let on_remote = list
        .lines()
        .filter_map(ref_line)
        .filter(|(_, name, _)| name.starts_with(&remote))
        .chain(registered.iter().copied().filter_map(ref_line));
    made.remote = on_remote.map(|(.., commit)| commit.to_owned()).collect();
    let mut leads_to = Vec::new();
    let mut stashed = false;
    for line in list.lines().filter(|line| !registered.contains(line)) {
        let Some((object, name, commit)) = ref_line(line) else {
            continue;
        };
        if name == "refs/stash" {
            stashed = true;
            continue;
        }
        if name.starts_with(&remote) {
            continue;
        }
        let short = name.strip_prefix("refs/").unwrap_or(name);
        let untouched = given.branch.as_deref() == short.strip_prefix("heads/")
            && commit.eq_ignore_ascii_case(&given.base);
        if !untouched {
            made.refs.push((short.to_owned(), id(object)?));
            leads_to.push(commit.to_owned());
        }
    }
    let theirs = made.on_remote(look, &leads_to).await;
    let mut commits = leads_to.iter();
    made.refs
        .retain(|_| commits.next().is_none_or(|commit| !theirs.contains(commit)));
    for (index, commit) in put_aside(&own)?.into_iter().enumerate() {
        made.refs.push((format!("autostash/{index}"), commit));
    }
    if !stashed {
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

/// The most of a ref's log that is read: its end.
const LOG_LIMIT: usize = 4 * 1024 * 1024;

/// The most commits that only logs name which are kept.
const MAX_LOGGED: usize = 500;

/// Commits that were checked out or on a branch and that nothing leads to any more, after an amended
/// commit or a `reset`: only the logs of the job's repository name them.
async fn logged(look: &Look<'_>, given: &Given, made: &Made) -> Result<Vec<String>, Problem> {
    let logs = look.place.path.join(".git").join("logs");
    let mut files = vec![logs.join("HEAD")];
    let mut pending = vec![logs.join("refs").join("heads")];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    let mut found: Vec<String> = Vec::new();
    for file in files {
        if !file.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let bytes = std::fs::read(&file).map_err(at(&file))?;
        let text = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(LOG_LIMIT)..]);
        for line in text.lines().rev() {
            for word in line.splitn(3, ' ').take(2) {
                if let Ok(commit) = id(word)
                    && !commit.bytes().all(|b| b == b'0')
                    && !found.contains(&commit)
                    && found.len() < MAX_LOGGED
                {
                    found.push(commit);
                }
            }
        }
    }
    if found.is_empty() {
        return Ok(found);
    }
    let mut list = look.command(&["rev-list", "--ignore-missing"]);
    for commit in &found {
        list = list.arg(commit);
    }
    list = list.arg("--not").arg(&given.base).arg(&given.commit);
    let reached = made.refs.iter().map(|(_, commit)| commit);
    for commit in given.known.iter().chain(&made.head).chain(reached) {
        list = list.arg(commit);
    }
    let lost = look.git.run(list).await.map_err(said)?;
    let lost: std::collections::HashSet<&str> = lost.lines().collect();
    Ok(found
        .into_iter()
        .filter(|commit| lost.contains(commit.as_str()))
        .collect())
}

/// What [`check_files`] found.
struct Differs {
    /// Whether any file differs from what the node's index says.
    any: bool,
    /// Files that only look so: git takes them for changed, and they are as they were given.
    same: Vec<String>,
}

/// Refuses what git would not keep as it is, and too much of it.
async fn check_files(look: &Look<'_>) -> Result<Differs, Problem> {
    // Not `ls-files --modified`, which looks at one file after the other: with 70 000 of them on
    // Windows that takes 7 s, and this less than 0.5 s.
    let list = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
        // Runs no git in repositories the job made.
        "--ignore-submodules=dirty",
    ];
    let list = look.git.output(look.command(&list)).await.map_err(said)?;
    // git goes on without a directory it cannot read, and says so.
    if !list.success || !list.stderr.is_empty() {
        return Err(list.stderr);
    }
    // `XY name`.
    let names: Vec<&str> = list
        .stdout
        .split('\0')
        .filter_map(|entry| entry.get(3..))
        .collect();
    let same = with_pointers(look, &names).await?;
    let mut bytes = 0u64;
    for name in &names {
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
    Ok(Differs {
        any: names.len() > same.len(),
        same,
    })
}

/// Of a file of Git LFS git takes a pointer, and the content stays in a store on this machine: a changed one is refused.
/// Returns those that are as they were given: git takes one that was committed as it is, before `.gitattributes` named
/// it, for changed.
async fn with_pointers(look: &Look<'_>, names: &[&str]) -> Result<Vec<String>, Problem> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let command = look
        .command(&["check-attr", "-z", "--stdin", "filter"])
        .input(names.join("\0") + "\0");
    let facts = look.git.run(command).await.map_err(said)?;
    let facts: Vec<&str> = facts.split('\0').collect();
    let mut same = Vec::new();
    for [name, _, filter] in facts.as_chunks::<3>().0 {
        let name = *name;
        if *filter != "lfs" {
            continue;
        }
        let file = look.place.path.join(name).symlink_metadata();
        if !file.is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let staged = look
            .command(&["ls-files", "--stage", "-z", "--", name])
            .env("GIT_LITERAL_PATHSPECS", "1");
        let staged = look.git.run(staged).await.map_err(said)?;
        let staged = staged.split(' ').nth(1).unwrap_or_default().to_owned();
        let content = look
            .run(&["hash-object", "--no-filters", "--", name])
            .await?;
        if content.trim() != staged {
            return Err(format!(
                "`{name}` was changed and is kept with Git LFS, whose files cannot be packed"
            ));
        }
        same.push(name.to_owned());
    }
    Ok(same)
}

/// Lets the node's git directory read the job's commits as long as it packs them, or no more. What the
/// node keeps itself never relies on them: git does not store again what it finds there, and the
/// job can delete it.
fn lend(look: &Look<'_>, lent: bool) -> Result<(), Problem> {
    let file = look.git_dir.join("objects").join("info").join("alternates");
    let text = std::fs::read_to_string(&file).map_err(at(&file))?;
    let theirs = look.place.path.join(".git").join("objects");
    let first = text.lines().next().unwrap_or_default();
    let mut wanted = format!("{first}\n");
    if lent && theirs.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        wanted.push_str(&format!("{}\n", slashes(&theirs)));
    }
    if wanted != text {
        write(&file, wanted)?;
    }
    Ok(())
}

/// Takes every file git does not ignore into the node's git directory, unless none `differs` from what
/// is there; returns the tree of them.
async fn tree(look: &Look<'_>, differs: &Differs) -> Result<String, Problem> {
    if differs.any {
        let but: String = differs
            .same
            .iter()
            .map(|name| format!(":(top,exclude,literal){name}\0"))
            .collect();
        let added = look
            .command(&[
                "add",
                "--all",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ])
            .input(format!(".\0{but}"));
        let added = look.git.output(added).await.map_err(said)?;
        if !added.success || added.stderr.contains("could not open directory") {
            return Err(added.stderr);
        }
    }
    let staged = look.run(&["ls-files", "--stage", "-z"]).await?;
    for entry in staged.split('\0').filter(|e| e.starts_with("160000 ")) {
        let name = entry.split_once('\t').map_or(entry, |(_, name)| name);
        // A submodule nobody fetched is an empty directory.
        let empty = match std::fs::read_dir(look.place.path.join(name)) {
            Ok(mut entries) => entries.next().is_none(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if !empty {
            return Err(format!("`{name}` is a repository of its own"));
        }
    }
    id(&look.run(&["write-tree"]).await?)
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
    unlock(&look);
    lend(&look, false)?;
    let files = async {
        let differs = check_files(&look).await?;
        let tree = tree(&look, &differs).await?;
        // From here on git takes every file it knows there for one that may be replaced. By itself:
        // the job's commits may be gone at the next look.
        if differs.any {
            let held = commit(&look, &tree, None).await?;
            look.run(&["update-ref", "--no-deref", "HEAD", &held])
                .await?;
        }
        Ok::<_, Problem>(tree)
    };
    // One reads the files, the other only the job's repository.
    let (tree, made) = tokio::join!(files, made(&look, given));
    let (tree, made) = (tree?, made?);
    lend(&look, true)?;
    let changes = changes_of(ctx, &look, given, &tree, made, attempt).await;
    // Not a word about the job's commits is left either: they would be missing.
    let _ = std::fs::remove_file(look.git_dir.join("packed-refs"));
    lend(&look, false)?;
    changes
}

/// The rest of [`keep`]: what differs, packed with everything the job made.
async fn changes_of(
    ctx: &Context,
    look: &Look<'_>,
    given: &Given,
    tree: &str,
    made: Made,
    attempt: Option<LeaseEpoch>,
) -> Result<Changes, Problem> {
    let place = look.place;
    let mut logged = logged(look, given, &made).await?;
    let theirs = made.on_remote(look, &logged).await;
    logged.retain(|commit| !theirs.contains(commit));
    let head = made.head.clone().unwrap_or_else(|| given.base.clone());
    let sent_tree = format!("{}^{{tree}}", given.commit);
    let sent_tree = id(&look.run(&["rev-parse", "--verify", &sent_tree]).await?)?;
    let mut changes = Changes::default();
    let mut as_given = tree == sent_tree && head == given.base;
    if !as_given && given.commit == given.base {
        // Another commit of the remote's, as it is, is nothing a job made.
        let checked_out = format!("{head}^{{tree}}");
        let checked_out = look.run(&["rev-parse", "--verify", &checked_out]).await?;
        let head = [head.clone()];
        as_given = id(&checked_out)? == tree && !made.on_remote(look, &head).await.is_empty();
    }
    if as_given && made.refs.is_empty() && logged.is_empty() {
        note(ctx, place, attempt, None)?;
        return Ok(changes);
    }
    let now = commit(look, tree, Some(&head)).await?;
    (changes.files, changes.count) = changed(look, &given.commit, &now).await?;
    let mut refs = vec![
        (CHANGES_SENT_REF.to_owned(), given.commit.clone()),
        (CHANGES_NOW_REF.to_owned(), now),
    ];
    let below = CHANGES_NOW_REF.trim_end_matches("now");
    let logged = (0..)
        .zip(logged)
        .map(|(n, commit): (u32, _)| (format!("log/{n}"), commit));
    refs.extend(
        made.refs
            .into_iter()
            .chain(logged)
            .map(|(name, commit)| (format!("{below}{name}"), commit)),
    );
    if head != given.base {
        let mut count = look
            .command(&["rev-list", "--count", &head])
            .arg("--not")
            .arg(&given.base);
        for known in &given.known {
            count = count.arg(known);
        }
        let count = look.git.run(count).await.map_err(said)?;
        changes.commits = count.trim().parse().unwrap_or(0);
    }
    let signature = Sha256Digest::of(format!("{refs:?}").as_bytes()).to_hex();
    let kept = match kept_already(&ctx.store, place.epoch, &signature).map_err(said)? {
        Some(kept) => kept,
        None => pack(ctx, look, given, &refs).await?,
    };
    note(ctx, place, attempt, Some((&kept, &signature)))?;
    changes.bundle = Some(kept);
    Ok(changes)
}

/// The commit of `tree` on top of `head`, or on nothing.
async fn commit(look: &Look<'_>, tree: &str, head: Option<&str>) -> Result<String, Problem> {
    let mut command = look.command(&["commit-tree", tree, "-m", "As the job left it"]);
    let mut date = "0".to_owned();
    if let Some(head) = head {
        date = look
            .run(&["log", "-1", "--no-show-signature", "--format=%ct", head])
            .await?;
        command = command.arg("-p").arg(head);
    }
    let date = format!("@{} +0000", date.trim());
    command = command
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
    let packed: String = refs
        .iter()
        .map(|(name, commit)| format!("{commit} {name}\n"))
        .collect();
    write(&look.git_dir.join("packed-refs"), packed)?;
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
    // A filter downloads files (Git LFS).
    [
        ".lock",
        "unable to access",
        "promisor",
        "No space",
        "external filter",
        "smudge filter",
        "clean filter",
        "did not finish",
    ]
    .iter()
    .any(|sign| why.contains(sign))
}
