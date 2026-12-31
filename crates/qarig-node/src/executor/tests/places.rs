//! The directory of a series and what is sent back from it, on the node.

use qarig_protocol::node::SavedFile;

use super::*;
use crate::hubline::lets_everything_go;

/// A harness whose node runs commands.
fn commands() -> Harness {
    commands_with(|_| {})
}

pub(super) fn commands_with(more: impl FnOnce(&mut NodeConfig)) -> Harness {
    let runtime = FakeRuntime::new(Script::Complete);
    let (ctx, runtime, work, dir) = harness_parts(runtime, |config| {
        config.policy.allow_commands = true;
        config.policy.max_permissions = Permissions::FullAccess;
        more(config);
    });
    let ctx = Arc::new(ctx.with_commands(false));
    Harness {
        executor: Executor::new(ctx.clone()),
        ctx,
        runtime,
        work,
        _dir: dir,
    }
}

/// `git config --file <file> a.round <n>`, which writes a file on every machine.
pub(super) fn write(h: &Harness, job: u64, epoch: u64, file: &str) -> StartJob {
    let mut command = start_job_in(&h.work, job, epoch, Permissions::FullAccess);
    let mut definition = command.agent.definition.clone();
    definition.runtime = RuntimeId::Command;
    command.agent = AgentDefSnapshot::new(AgentName::new("command"), false, definition)
        .unwrap_or_else(|e| panic!("{e}"));
    let epoch = epoch.to_string();
    command.prompt =
        serde_json::json!(["git", "config", "--file", file, "a.round", epoch]).to_string();
    command.places = true;
    command
}

pub(super) fn after(mut command: StartJob, job: u64, epoch: u64) -> StartJob {
    command.continues = Some(ContinueFrom {
        job: JobId::new(job),
        attempt: AttemptNo::FIRST,
        lease_epoch: LeaseEpoch::new(epoch),
        job_key: None,
        new_session: true,
        git_ref: None,
        usage: None,
        again: false,
    });
    command
}

fn trees(h: &Harness) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(&h.ctx.worktrees.root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".qarig-worktrees")
        .collect();
    names.sort();
    names
}

fn round(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A hub restored from a backup gives job numbers out again: neither the directory of a series
/// nor that of a job in it is taken for the earlier one's.
#[tokio::test]
async fn a_job_number_given_out_twice_does_not_find_the_earlier_ones_files() {
    let h = commands();
    for (job, epoch) in [(7, 3), (7, 9)] {
        h.send(&write(&h, job, epoch, "{out}/r.ini")).await;
        h.settle().await;
    }
    assert_eq!(trees(&h), ["j-7-3", "j-7-9"]);
    // Job 8 goes on from the first, twice.
    for epoch in [10, 11] {
        h.send(&after(write(&h, 8, epoch, "{out}/r.ini"), 7, 3))
            .await;
        h.settle().await;
    }
    let out = h.ctx.worktrees.root.join("j-7-3").join("out");
    assert_eq!(round(&out.join("7").join("r.ini")), "[a]\n\tround = 3\n");
    assert_eq!(round(&out.join("8").join("r.ini")), "[a]\n\tround = 10\n");
    assert_eq!(
        round(&out.join("8-11").join("r.ini")),
        "[a]\n\tround = 11\n"
    );
    let places = series::places(&h.ctx.store, LeaseEpoch::new(11));
    let places = places.ok().flatten().unwrap_or_else(|| panic!("no places"));
    let again = places.outs.get(&8).unwrap_or_else(|| panic!("no out"));
    assert!(again.ends_with("j-7-3/out/8-11"), "{}", again.display());
    assert_eq!(round(&again.join("r.ini")), "[a]\n\tround = 11\n");
}

/// A directory nobody recorded is somebody else's.
#[tokio::test]
async fn a_directory_in_the_way_is_left_alone() {
    let h = commands();
    let there = h.ctx.worktrees.root.join("j-7-3");
    std::fs::create_dir_all(&there).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(there.join("mine"), "x").unwrap_or_else(|e| panic!("{e}"));
    h.send(&write(&h, 7, 3, "{out}/r.ini")).await;
    h.settle().await;
    let rejected = h.of_kind("job_rejected");
    let detail = rejected[0]["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("did not create it"), "{detail}");
    assert_eq!(round(&there.join("mine")), "x");
    assert_eq!(std::fs::read_dir(&there).map(Iterator::count).ok(), Some(1));
}

/// An attempt that never started takes back its directories, and only its own.
#[tokio::test]
async fn an_attempt_that_never_started_leaves_nothing() {
    let h = commands();
    let mut busy = write(&h, 7, 3, "{out}/r.ini");
    busy.resources = vec![ResourceName::new("phone")];
    h.send(&busy).await;
    h.settle().await;
    assert_eq!(h.of_kind("job_rejected").len(), 1);
    assert_eq!(trees(&h), [""; 0]);

    h.send(&write(&h, 8, 4, "{out}/r.ini")).await;
    h.settle().await;
    let mut next = after(write(&h, 9, 5, "{out}/r.ini"), 8, 4);
    next.resources = vec![ResourceName::new("phone")];
    h.send(&next).await;
    // A program that is not there: accepted by nobody either.
    let mut none = after(write(&h, 10, 6, "x"), 8, 4);
    none.prompt = r#"["no-such-program-anywhere"]"#.into();
    h.send(&none).await;
    h.settle().await;
    assert_eq!(h.of_kind("job_rejected").len(), 3);
    let out = h.ctx.worktrees.root.join("j-8-4").join("out");
    let left: Vec<_> = std::fs::read_dir(&out)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(left, ["8"]);
    assert_eq!(series::unused(&h.ctx.store).ok(), Some(vec![]));
}

/// What a crash left of an attempt that was being prepared goes with the next look; what a job
/// made stays, however old, while the hub cannot be asked.
#[tokio::test]
async fn cleaning_up_removes_only_what_no_job_used() {
    let h = commands();
    h.send(&write(&h, 7, 3, "{out}/r.ini")).await;
    h.settle().await;
    let begun = write(&h, 8, 4, "{out}/r.ini");
    let opened = series::open(&h.ctx, &begun).await;
    let series::Opened { places, using, .. } = opened.unwrap_or_else(|e| panic!("{e:?}"));
    drop(using);
    std::fs::write(places.files.join("half"), "x").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(trees(&h), ["j-7-3", "j-8-4"]);
    cleanup::pass(&h.ctx, &h.executor, Some(i64::MAX)).await;
    assert_eq!(trees(&h), ["j-7-3"]);
    assert!(!places.temp.exists());
}

/// A series that was removed for its age is not made again without a word, and one whose removal a
/// crash interrupted before it was decided can be gone on from.
#[tokio::test]
async fn a_job_does_not_go_on_from_a_series_that_was_removed() {
    let h = commands();
    lets_everything_go(&h.ctx);
    for (job, epoch) in [(7, 3), (8, 4)] {
        h.send(&write(&h, job, epoch, "{out}/r.ini")).await;
        h.settle().await;
    }
    let sql = |sql: &str| {
        let done = h.ctx.store.with_conn(|conn| conn.execute_batch(sql));
        done.unwrap_or_else(|e| panic!("{e}"));
    };
    sql("UPDATE launches SET ended_at_ms = 1 WHERE lease_epoch = 3");
    cleanup::pass(&h.ctx, &h.executor, Some(now_ms())).await;
    assert_eq!(trees(&h), ["j-8-4"]);
    h.send(&after(write(&h, 9, 5, "{out}/r.ini"), 7, 3)).await;
    h.settle().await;
    let rejected = h.of_kind("job_rejected");
    let detail = rejected[0]["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("was removed: start a new job"), "{detail}");
    assert_eq!(rejected[0]["reason"], "workspace_unavailable");
    assert_eq!(trees(&h), ["j-8-4"]);
    // Unless all of it runs again: then the series has its directory back, and later jobs find it.
    let mut again = after(write(&h, 11, 7, "{out}/r.ini"), 7, 3);
    again
        .continues
        .iter_mut()
        .for_each(|from| from.again = true);
    h.send(&again).await;
    h.settle().await;
    h.send(&after(write(&h, 12, 8, "{out:11}/r.ini"), 11, 7))
        .await;
    h.settle().await;
    let back = h.ctx.worktrees.root.join("j-7-3");
    let made = back.join("out").join("11").join("r.ini");
    assert_eq!(round(&made), "[a]\n\tround = 8\n");
    sql("UPDATE launches SET ended_at_ms = 1 WHERE lease_epoch IN (7, 8)");
    cleanup::pass(&h.ctx, &h.executor, Some(now_ms())).await;
    assert_eq!(trees(&h), ["j-8-4"]);

    sql("UPDATE series SET removing_at_ms = 5 WHERE id = 4");
    h.send(&after(write(&h, 10, 6, "{out}/r.ini"), 8, 4)).await;
    h.settle().await;
    let ends = h.of_kind("job_finished");
    let last = ends.last().unwrap_or_else(|| panic!("no job ended"));
    assert_eq!(
        (&last["job"], &last["verdict"]["verdict"]),
        (&serde_json::json!(10), &serde_json::json!("passed")),
        "{last} {:?}",
        h.of_kind("job_rejected")
    );
    let out = h.ctx.worktrees.root.join("j-8-4").join("out");
    assert_eq!(round(&out.join("8").join("r.ini")), "[a]\n\tround = 4\n");
    assert_eq!(round(&out.join("10").join("r.ini")), "[a]\n\tround = 6\n");
    // Its time counts from the last job, which has just ended.
    sql("UPDATE launches SET ended_at_ms = 1 WHERE lease_epoch = 4");
    cleanup::pass(&h.ctx, &h.executor, Some(now_ms())).await;
    assert_eq!(trees(&h), ["j-8-4"]);
}

/// While a job runs, or another of its series, nothing of it goes, whatever the clock says.
#[tokio::test]
async fn a_series_stays_while_a_job_of_it_runs() {
    let h = harness(Script::Hang);
    lets_everything_go(&h.ctx);
    let first = h.start_job(7, 3);
    h.send(&first).await;
    let runs = |epoch: u64| {
        let running = h.executor.running();
        running
            .iter()
            .any(|r| r.lease_epoch.get() == epoch && r.phase == AttemptPhase::Running)
    };
    until("the first job", || runs(3)).await;
    let out = h.ctx.worktrees.root.join("j-7-3").join("out").join("7");
    std::fs::write(out.join("made"), "x").unwrap_or_else(|e| panic!("{e}"));
    let late = Some(now_ms() + 1000 * 24 * 3600 * 1000);
    cleanup::pass(&h.ctx, &h.executor, late).await;
    assert!(out.join("made").is_file());
    h.executor.stop_job(&stop(7, 3)).await;
    h.settle().await;
    h.send(&after(h.start_job(8, 4), 7, 3)).await;
    until("the second job", || runs(4)).await;
    cleanup::pass(&h.ctx, &h.executor, late).await;
    assert!(out.join("made").is_file());
    h.executor.stop_job(&stop(8, 4)).await;
    h.settle().await;
    let tree_gone = h
        .ctx
        .store
        .with_conn(|conn| conn.execute("UPDATE launches SET tree_gone = 1", []));
    tree_gone.unwrap_or_else(|e| panic!("{e}"));
    cleanup::pass(&h.ctx, &h.executor, late).await;
    assert_eq!(trees(&h), [""; 0]);
}

/// Files the node had not sent back when it stopped are sent after the next start.
#[tokio::test]
async fn files_are_sent_back_after_a_restart_too() {
    let h = commands();
    let mut command = write(&h, 7, 3, "{out}/r.ini");
    command.save = vec!["{out}/r.ini".into(), "missing.txt".into()];
    h.send(&command).await;
    // Nobody takes the upload here: only what is reported counts.
    let saved = || async {
        for _ in 0..500 {
            let events = h.of_kind("saved_files");
            if !events.is_empty() {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("nothing was reported");
    };
    let files: Vec<SavedFile> =
        serde_json::from_value(saved().await[0]["files"].clone()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(files[0].path, "r.ini");
    assert_eq!(files[0].blob.as_ref().map(|b| b.size), Some(15));
    assert_eq!(files[1].problem.as_deref(), Some("it does not exist"));
    h.executor.shutdown();

    let undo = h.ctx.store.with_conn(|conn| {
        conn.execute_batch(
            "UPDATE saves SET done = 0; DELETE FROM evidence;
             DELETE FROM outbox WHERE kind = 'saved_files';",
        )
    });
    undo.unwrap_or_else(|e| panic!("{e}"));
    let next = Executor::new(h.ctx.clone());
    // While its disk is away nothing is said of a file, or it would pass for never made.
    let marker = h.ctx.worktrees.root.join(worktree::ROOT_MARKER);
    std::fs::remove_file(&marker).unwrap_or_else(|e| panic!("{e}"));
    next.put_away_rest(Vec::new()).await;
    next.idle().await;
    assert!(h.of_kind("saved_files").is_empty());
    std::fs::write(&marker, "").unwrap_or_else(|e| panic!("{e}"));
    next.put_away_rest(Vec::new()).await;
    let again: Vec<SavedFile> =
        serde_json::from_value(saved().await[0]["files"].clone()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(again, files);
    next.shutdown();
}

/// A command's temporary files go to a directory of the series, which is gone when nothing is
/// left in it.
#[tokio::test]
async fn commands_get_a_temporary_directory_of_their_own() {
    let h = commands();
    let mut command = write(&h, 7, 3, "x");
    let print = if cfg!(windows) {
        serde_json::json!(["cmd", "/c", "echo %TEMP%& echo x> %TMP%\\left.txt"])
    } else {
        serde_json::json!(["sh", "-c", "echo $TMPDIR; echo x > $TMPDIR/left.txt"])
    };
    command.prompt = print.to_string();
    h.send(&command).await;
    h.settle().await;
    let series = series::of_epoch(&h.ctx.store, LeaseEpoch::new(3))
        .ok()
        .flatten();
    let series = series.unwrap_or_else(|| panic!("no series"));
    assert!(series.temp.join("left.txt").is_file());
    let shown = h.of_kind("step").iter().any(|s| {
        s["step"]["payload"]["markdown"].as_str().is_some_and(|m| {
            m.contains(
                &*series
                    .temp
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
            )
        })
    });
    assert!(shown, "{:?}", h.of_kind("step"));
    let left = &h.of_kind("series_directory")[0];
    assert!(left["bytes"].as_u64() > Some(0), "{left}");
    // An agent keeps the machine's own.
    h.send(&h.start_job(8, 4)).await;
    h.settle().await;
    assert_eq!(trees(&h), [""; 0]);
}

/// With its disk away nothing is known of a directory: it does not count as empty.
#[tokio::test]
async fn a_directory_whose_disk_is_away_is_not_taken_for_empty() {
    let h = commands();
    h.send(&write(&h, 7, 3, "{out}/r.ini")).await;
    h.settle().await;
    let (root, away) = (h.ctx.worktrees.root.clone(), h.ctx.data_dir.join("away"));
    std::fs::rename(&root, &away).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir(&root).unwrap_or_else(|e| panic!("{e}"));
    series::tidy(&h.ctx, &h.executor, LeaseEpoch::new(3));
    h.send(&after(write(&h, 8, 4, "{out}/r.ini"), 7, 3)).await;
    h.settle().await;
    let rejected = h.of_kind("job_rejected");
    assert_eq!(rejected[0]["reason"], "repo_unavailable", "{rejected:?}");
    assert_eq!(std::fs::read_dir(&root).map(Iterator::count).ok(), Some(0));

    std::fs::remove_dir(&root).unwrap_or_else(|e| panic!("{e}"));
    std::fs::rename(&away, &root).unwrap_or_else(|e| panic!("{e}"));
    h.send(&after(write(&h, 8, 5, "{out}/r.ini"), 7, 3)).await;
    h.settle().await;
    let out = root.join("j-7-3").join("out");
    assert_eq!(round(&out.join("7").join("r.ini")), "[a]\n\tround = 3\n");
    assert!(out.join("8").join("r.ini").is_file());
}
