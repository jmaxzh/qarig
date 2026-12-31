//! What keeps the directories of a series, one rule at a time, and that nothing goes without the
//! hub's word.

use super::*;
use crate::series;

/// The directories of a series.
struct Dirs {
    path: PathBuf,
    temp: PathBuf,
}

impl Dirs {
    fn there(&self) -> bool {
        self.path.join("out").join("r.txt").is_file() && self.temp.join("t.txt").is_file()
    }

    fn gone(&self) -> bool {
        [&self.path, &self.temp]
            .into_iter()
            .all(|dir| !dir.exists() && !removed_form(dir).exists())
    }
}

impl Fixture {
    /// A series whose jobs, one per entry, ended that many days ago. The first has the lease epoch
    /// `first`, which is also its number.
    fn series(&self, first: i64, ended: &[i64]) -> Dirs {
        let dirs = Dirs {
            path: self.root.join(format!("j-{first}-{first}")),
            temp: self.ctx.temp_dir.join(format!("qarig-abcdef-{first}")),
        };
        write(dirs.path.join("out").join("r.txt"), "made");
        write(dirs.temp.join("t.txt"), "temporary");
        check(self.ctx.store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO series (id, job, path, temp_path, created_at_ms) VALUES (?1, ?1, ?2, ?3, 1)",
                params![first, dirs.path.to_string_lossy(), dirs.temp.to_string_lossy()],
            )
        }));
        for (epoch, days) in (first..).zip(ended) {
            check(self.ctx.store.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO series_uses (lease_epoch, series, job, out_name)
                     VALUES (?1, ?2, ?1, '' || ?1)",
                    [epoch, first],
                )?;
                conn.execute(
                    "INSERT INTO launches (lease_epoch, job, attempt, task, runtime, state, working_dir,
                                           boot_id, marker, accepted_at_ms, ended_at_ms, outcome,
                                           process_end, tree_gone)
                     VALUES (?1, ?1, 1, 't', 'command', 'ended', ?2, ?3, 'm-' || ?1, 1, ?4,
                             'completed', 'exited', 1)",
                    params![
                        epoch,
                        self.repo.app.to_string_lossy(),
                        boot_id(),
                        self.now - days * DAY_MS
                    ],
                )
            }));
        }
        dirs
    }

    fn says(&self, verdict: RemovalVerdict, job: Option<u64>) {
        let mut hub = self.hub.lock().unwrap_or_else(|e| e.into_inner());
        hub.verdict = verdict;
        hub.job = job;
    }

    /// Cleans up, and checks that the series stays whole for a reason with `expected` in it.
    async fn keeps_series(&self, dirs: &Dirs, expected: &str) {
        self.pass().await;
        assert!(dirs.there(), "{expected}: removed");
        let reason = self.reason(&dirs.path).unwrap_or_default();
        assert!(reason.contains(expected), "`{reason}` is not `{expected}`");
    }

    async fn named(&self, path: &Path) -> Option<String> {
        kept::remove_named(&self.ctx, &self.executor, &path.to_string_lossy());
        self.executor.idle().await;
        let report = kept::report(&self.ctx).unwrap_or_default();
        let dir = report
            .kept
            .into_iter()
            .find(|dir| Path::new(&dir.path) == path)?;
        assert!(!dir.removing);
        dir.refused
    }
}

#[tokio::test]
async fn a_series_goes_whole_a_week_after_its_last_job() {
    let f = fixture();
    let old = f.series(10, &[30, 8]);
    let young = f.series(20, &[30, 6]);
    // Not recorded, so not the node's.
    write(f.root.join("j-99-99").join("out").join("r.txt"), "mine");
    let outside = f.root.with_file_name("outside");
    write(outside.join("precious"), "keep me");
    link_dir(&outside, &old.path.join("out").join("link"));
    link_dir(&outside, &old.temp.join("link"));
    f.pass().await;
    assert!(old.gone());
    assert!(young.there());
    assert_eq!(f.reason(&young.path), None, "its time has not come");
    assert!(f.root.join("j-99-99").join("out").join("r.txt").is_file());
    assert!(outside.join("precious").is_file(), "a link was followed");
    // Asked about every job, before looking and again before removing.
    let asked = f
        .hub
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .asked
        .clone();
    assert_eq!(asked, [[10, 11], [10, 11]]);
    // The hub hears that nothing is left; the record stays for a job that would go on from it.
    let said: i64 = check(f.ctx.store.with_conn(|conn| {
        conn.query_row(
            "SELECT count(*) FROM outbox WHERE kind = 'series_directory' AND job = 11
                AND json_extract(event_json, '$.bytes') = 0",
            [],
            |r| r.get(0),
        )
    }));
    assert_eq!(said, 1);
    let row = check(series::by_id(&f.ctx.store, LeaseEpoch::new(10)));
    assert!(row.is_some_and(|row| row.removed && !row.emptied));

    let f = fixture_with(|config| config.node.keep_series_days = 0);
    let kept = f.series(10, &[1000]);
    f.pass().await;
    assert!(kept.there());
}

/// No answer, an answer of an older or a restored hub, and a job it does not know: nothing goes, and
/// it goes as soon as the hub says so.
#[tokio::test]
async fn without_the_hubs_word_nothing_goes() {
    let f = fixture();
    let dirs = f.series(10, &[8]);
    let tree = f.worktree(1, 8);
    f.says(RemovalVerdict::Unknown, Some(10));
    f.keeps_series(&dirs, "no record of job 10").await;
    assert!(tree.is_dir());
    for verdict in [RemovalVerdict::Later, RemovalVerdict::Other] {
        f.says(verdict, None);
        f.keeps_series(&dirs, "cannot say yet").await;
        assert!(tree.is_dir());
    }
    f.ctx.hub.close();
    f.keeps_series(&dirs, "could not be asked").await;
    assert!(tree.is_dir());

    // An older hub cannot be asked: worktrees go as they did before, series stay.
    let _older = f.ctx.hub.open(Some(ProtocolVersion::new(1, 10)));
    f.keeps_series(&dirs, "earlier version").await;
    assert!(!tree.exists());

    let hub = hub(&f.ctx);
    f.pass().await;
    assert!(dirs.gone());
    assert_eq!(hub.lock().map(|hub| hub.asked.len()).ok(), Some(2));
}

/// However long a job waits: also what its conversation is read from stays.
#[tokio::test]
async fn a_job_that_waits_keeps_what_it_goes_on_from() {
    let f = fixture();
    let dirs = f.series(10, &[100]);
    let tree = f.worktree(1, 100);
    let record = f.job_dir(2, 100, SAVED, "exited");
    f.says(RemovalVerdict::Needed, Some(77));
    f.keeps_series(&dirs, "job 77 has not finished").await;
    assert!(tree.is_dir() && record.is_dir());
    for path in [&tree, &record] {
        let reason = f.reason(path).unwrap_or_default();
        assert!(reason.contains("job 77"), "{reason}");
        // Nor does it go when a person names it.
        let refused = f.named(path).await.unwrap_or_default();
        assert!(refused.contains("job 77"), "{refused}");
    }
    assert!(f.named(&dirs.path).await.is_some() && dirs.there());
    f.says(RemovalVerdict::Free, None);
    f.pass().await;
    assert!(dirs.gone() && !tree.exists() && !record.exists());
}

/// A job may name a directory instead of the job that made it, by any path that leads there.
#[tokio::test]
async fn a_directory_a_waiting_job_names_stays() {
    let f = fixture();
    let dirs = f.series(10, &[8]);
    let tree = f.worktree(1, 8);
    let other = f.worktree(2, 8);
    let alias = f.root.with_file_name("alias");
    link_dir(&tree, &alias);
    let shown = |path: PathBuf| path.to_string_lossy().into_owned();
    f.hub.lock().unwrap_or_else(|e| e.into_inner()).directories = vec![
        "relative".to_owned(),
        shown(alias.join("src")),
        shown(dirs.path.join("out")),
    ];
    f.keeps_series(&dirs, "is to work in").await;
    assert!(tree.is_dir());
    assert!(!other.exists(), "{:?}", f.reason(&other));
}

/// Two jobs of a series, or one that works in it by its path: the last one counts.
#[tokio::test]
async fn a_series_somebody_works_in_stays() {
    let f = fixture();
    let running = f.series(10, &[30, 30]);
    f.sql("UPDATE launches SET state = 'running', ended_at_ms = NULL, outcome = NULL WHERE lease_epoch = 11");
    let inside = f.series(20, &[30]);
    let visitor = f.series(30, &[1]);
    f.sql(&format!(
        "UPDATE launches SET working_dir = '{}' WHERE lease_epoch = 30",
        inside.path.join("out").to_string_lossy()
    ));
    let lingering = f.series(40, &[30]);
    f.sql("UPDATE launches SET tree_gone = 0 WHERE lease_epoch = 40");
    f.pass().await;
    assert!(running.there() && inside.there() && visitor.there() && lingering.there());
    assert_eq!(f.reason(&running.path), None);
    let reason = f.reason(&lingering.path).unwrap_or_default();
    assert!(reason.contains("may still run"), "{reason}");
    let refused = f.named(&lingering.path).await.unwrap_or_default();
    assert!(refused.contains("may still run"), "{refused}");
    assert!(lingering.there());
}

#[tokio::test]
async fn files_that_did_not_arrive_keep_a_series() {
    let f = fixture();
    for (n, sql) in [
        "INSERT INTO saves (lease_epoch, asked_json) VALUES (?, '[\"x\"]')",
        "INSERT INTO saves (lease_epoch, asked_json, done, missed) VALUES (?, '[\"x\"]', 1, 1)",
        "INSERT INTO evidence (lease_epoch, sha256, name, size, saved) VALUES (?, printf('%064d', 1), 'x', 1, 1)",
    ]
    .into_iter()
    .enumerate()
    {
        let epoch = 10 * (i64::try_from(n).unwrap_or_default() + 1);
        let dirs = f.series(epoch, &[30]);
        f.sql(&sql.replace('?', &epoch.to_string()));
        f.keeps_series(&dirs, "to send back").await;
        // Whoever names it does without them.
        assert_eq!(f.named(&dirs.path).await, None);
        assert!(dirs.gone());
    }
    // One that was never there, and one that arrived.
    let dirs = f.series(50, &[30]);
    f.sql(
        "INSERT INTO saves (lease_epoch, asked_json, done) VALUES (50, '[\"x\"]', 1);
         INSERT INTO evidence (lease_epoch, sha256, name, size, saved, uploaded)
         VALUES (50, printf('%064d', 1), 'x', 1, 1, 1)",
    );
    f.pass().await;
    assert!(dirs.gone());
}

/// Nothing says whether what is in a repository exists anywhere else, so not even a person's word
/// removes it.
#[tokio::test]
async fn a_repository_keeps_a_series() {
    let f = fixture();
    let nested = f.series(10, &[30]);
    f.git.run(
        &f.repo.app,
        &[
            "init",
            "--quiet",
            &shell(&nested.path.join("out").join("x")),
        ],
    );
    let own = f.series(20, &[30]);
    f.git
        .run(&f.repo.app, &["init", "--quiet", &shell(&own.path)]);
    let temporary = f.series(30, &[30]);
    f.git.run(
        &f.repo.app,
        &[
            "init",
            "--quiet",
            "--bare",
            &shell(&temporary.temp.join("b")),
        ],
    );
    f.pass().await;
    for dirs in [&nested, &own, &temporary] {
        f.keeps_series(dirs, "repository").await;
        let refused = f.named(&dirs.path).await.unwrap_or_default();
        assert!(refused.contains("repository"), "{refused}");
        assert!(dirs.there());
    }
}

/// Jobs of an earlier registration are nobody's any more: they stay, are listed, and go when a
/// person names them, but nothing goes that was used again since it was listed.
#[tokio::test]
async fn a_person_can_remove_what_the_hub_does_not_know() {
    let f = fixture();
    let dirs = f.series(10, &[30]);
    let tree = f.worktree(1, 30);
    let changed = f.worktree(2, 30);
    write(changed.join("new.txt"), "work");
    f.sql("UPDATE launches SET foreign_attempt = 1");
    f.keeps_series(&dirs, "earlier registration").await;
    let asked = f
        .hub
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .asked
        .clone();
    assert!(asked.iter().all(Vec::is_empty), "{asked:?}");
    for path in [&tree, &changed] {
        let reason = f.reason(path).unwrap_or_default();
        assert!(reason.contains("earlier registration"), "{reason}");
    }
    assert_eq!(f.named(&changed).await, None);
    assert!(!changed.exists());
    let kept: i64 = check(f.ctx.store.with_conn(|conn| {
        conn.query_row(
            "SELECT count(*) FROM kept_code WHERE worktree = 2 AND path IS NOT NULL",
            [],
            |r| r.get(0),
        )
    }));
    assert_eq!(kept, 1);
    // Used again since the list was made.
    f.sql(&format!(
        "UPDATE launches SET ended_at_ms = {} WHERE lease_epoch = 10",
        f.now - DAY_MS
    ));
    let refused = f.named(&dirs.path).await.unwrap_or_default();
    assert!(refused.contains("did lately"), "{refused}");
    assert!(dirs.there());
    f.sql("UPDATE launches SET ended_at_ms = 1 WHERE lease_epoch = 10");
    assert_eq!(f.named(&dirs.path).await, None);
    assert_eq!(f.named(&tree).await, None);
    assert!(dirs.gone() && !tree.exists());
    // Nor anything that is not recorded.
    let theirs = f.root.join("theirs");
    write(theirs.join("notes"), "mine");
    assert_eq!(f.named(&theirs).await, None);
    assert!(theirs.join("notes").is_file());
}

/// Wherever a crash interrupted it: what was decided goes, what was not is whole again.
#[tokio::test]
async fn an_interrupted_removal_of_a_series_goes_on() {
    let f = fixture();
    let marked = f.series(10, &[30]);
    let half = f.series(20, &[30]);
    check(std::fs::rename(&half.temp, removed_form(&half.temp)));
    let renamed = f.series(30, &[30]);
    for dir in [&renamed.path, &renamed.temp] {
        check(std::fs::rename(dir, removed_form(dir)));
    }
    let deleted = f.series(40, &[30]);
    for dir in [&deleted.path, &deleted.temp] {
        check(std::fs::remove_dir_all(dir));
    }
    f.sql("UPDATE series SET removing_at_ms = 5");
    // It is examined again, so what changed since counts.
    f.says(RemovalVerdict::Needed, Some(77));
    f.pass().await;
    assert!(marked.there() && half.there());
    assert!(renamed.gone() && deleted.gone());
    f.keeps_series(&marked, "job 77").await;
    f.keeps_series(&half, "job 77").await;
    let removed: i64 = check(f.ctx.store.with_conn(|conn| {
        conn.query_row(
            "SELECT count(*) FROM series WHERE removed_at_ms IS NOT NULL AND removing_at_ms IS NULL",
            [],
            |r| r.get(0),
        )
    }));
    assert_eq!(removed, 2);
}

/// With its disk away nothing is taken for gone; a link in its place is not followed.
#[tokio::test]
async fn a_series_that_is_not_where_it_was_made_stays_recorded() {
    let f = fixture();
    let dirs = f.series(10, &[30]);
    let away = f.root.with_file_name("root-away");
    check(std::fs::rename(&f.root, &away));
    f.pass().await;
    let reason = f.reason(&dirs.path).unwrap_or_default();
    assert!(reason.contains("not be mounted"), "{reason}");
    check(std::fs::rename(&away, &f.root));
    let moved = f.root.with_file_name("moved");
    check(std::fs::rename(&dirs.path, &moved));
    link_dir(&moved, &dirs.path);
    f.pass().await;
    assert!(moved.join("out").join("r.txt").is_file() && dirs.temp.is_dir());
    assert!(f.reason(&dirs.path).is_some());
    let row = check(series::by_id(&f.ctx.store, LeaseEpoch::new(10)));
    assert!(row.is_some_and(|row| !row.removed));
}

/// Temporary files alone go too, and the series can still be gone on from.
#[tokio::test]
async fn temporary_files_of_a_series_without_a_directory_go() {
    let f = fixture();
    let dirs = f.series(10, &[30]);
    check(std::fs::remove_dir_all(&dirs.path));
    f.sql("UPDATE series SET emptied = 1");
    f.pass().await;
    assert!(dirs.gone());
    let row = check(series::by_id(&f.ctx.store, LeaseEpoch::new(10)));
    assert!(row.is_some_and(|row| row.emptied && !row.removed && !row.removing));
}

/// Windows does not rename a directory while a program has something in it open; then both stay.
#[cfg(windows)]
#[tokio::test]
async fn a_series_a_program_uses_is_not_removed() {
    let f = fixture();
    let dirs = f.series(10, &[30]);
    let open = check(std::fs::File::open(dirs.path.join("out").join("r.txt")));
    f.keeps_series(&dirs, "in use").await;
    drop(open);
    let open = check(std::fs::File::open(dirs.temp.join("t.txt")));
    f.keeps_series(&dirs, "in use").await;
    drop(open);
    f.pass().await;
    assert!(dirs.gone());
}

/// Evidence the hub never took is not removed for its age, whatever became of the rest.
#[tokio::test]
async fn evidence_that_did_not_arrive_keeps_its_job_directory() {
    let f = fixture();
    let path = f.job_dir(1, 1000, SAVED, "exited");
    f.sql("UPDATE job_dirs SET evidence_state = 'pending'");
    f.pass().await;
    assert!(path.is_dir());
    let reason = f.reason(&path).unwrap_or_default();
    assert!(reason.contains("never took evidence"), "{reason}");
    assert_eq!(f.named(&path).await, None);
    assert!(!path.exists());
    assert!(f.notices()[0].1.contains("lost: evidence"));
}

/// Sizes are counted once after each use, and not while a job is there.
#[tokio::test]
async fn what_jobs_left_is_measured_once() {
    let f = fixture();
    let dirs = f.series(10, &[1]);
    let tree = f.worktree(1, 1);
    let used = || kept::report(&f.ctx).unwrap_or_default().used_bytes;
    kept::measure(&f.ctx, &f.executor).await;
    let first = used();
    assert!(first > 13, "{first}");
    write(dirs.path.join("later"), "12345");
    write(tree.join("later"), "12345");
    kept::measure(&f.ctx, &f.executor).await;
    assert_eq!(used(), first);
    f.sql(&format!(
        "UPDATE launches SET ended_at_ms = {}",
        now_ms() + 1000
    ));
    kept::measure(&f.ctx, &f.executor).await;
    assert_eq!(used(), first + 10);
    assert_eq!(kept::size_of(&[dirs.path], || true), None);
}

/// The node's clock was wrong when the job ended: the hub's counts as well.
#[tokio::test]
async fn an_end_the_hub_heard_of_lately_is_not_old() {
    let f = fixture();
    let dirs = f.series(10, &[3000]);
    let tree = f.worktree(1, 3000);
    let record = f.job_dir(2, 3000, SAVED, "exited");
    let ended = |days: u64| {
        let mut hub = f.hub.lock().unwrap_or_else(|e| e.into_inner());
        hub.ended_ms_ago = Some(days * 24 * 3600 * 1000);
    };
    ended(6);
    f.pass().await;
    assert!(dirs.there() && tree.is_dir() && record.is_dir());
    assert_eq!(f.reason(&dirs.path), None, "its time has not come");
    ended(8);
    f.pass().await;
    assert!(dirs.gone() && !tree.exists() && !record.exists());
}

/// Its temporary directory belongs to a series as much as the other one.
#[tokio::test]
async fn a_job_in_the_temporary_directory_keeps_a_series() {
    let f = fixture();
    let dirs = f.series(10, &[30]);
    f.series(20, &[1]);
    f.sql(&format!(
        "UPDATE launches SET working_dir = '{}' WHERE lease_epoch = 20",
        dirs.temp.to_string_lossy()
    ));
    f.pass().await;
    assert!(dirs.there());
    f.sql("UPDATE launches SET ended_at_ms = 1");
    f.hub.lock().unwrap_or_else(|e| e.into_inner()).directories =
        vec![dirs.temp.join("x").to_string_lossy().into_owned()];
    f.keeps_series(&dirs, "is to work in").await;
}

/// A drive that is not there cannot be where this is, and another machine is not asked.
#[tokio::test]
async fn paths_that_lead_nowhere_here_keep_nothing() {
    let f = fixture();
    let dirs = f.series(10, &[30]);
    let taken = std::fs::read_dir("Q:/").is_ok();
    let nowhere = if taken { "relative" } else { "Q:/work" };
    f.hub.lock().unwrap_or_else(|e| e.into_inner()).directories =
        vec![nowhere.to_owned(), "//no-such-machine/share/x".to_owned()];
    f.pass().await;
    assert!(dirs.gone(), "{:?}", f.reason(&dirs.path));
}

/// A command that never started made nothing to send back.
#[tokio::test]
async fn what_a_command_that_never_started_was_to_send_keeps_nothing() {
    let f = fixture();
    let tree = f.worktree(1, 30);
    f.sql(
        "INSERT INTO launches (lease_epoch, job, attempt, task, runtime, state, working_dir, boot_id,
                               marker, accepted_at_ms, ended_at_ms, outcome, process_end, tree_gone)
         SELECT 2, 2, 1, task, runtime, state, working_dir, boot_id, 'm-2', 1, ended_at_ms, outcome,
                'not_started', 1 FROM launches WHERE lease_epoch = 1;
         INSERT INTO saves (lease_epoch, asked_json) VALUES (2, '[\"x\"]')",
    );
    f.pass().await;
    assert!(!tree.exists(), "{:?}", f.reason(&tree));
}
