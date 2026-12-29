//! The directory of a series and what is sent back from it, on the node.

use qarig_protocol::node::SavedFile;

use super::*;

/// A harness whose node runs commands.
fn commands() -> Harness {
    let runtime = FakeRuntime::new(Script::Complete);
    let (ctx, runtime, work, dir) = harness_parts(runtime, |config| {
        config.policy.allow_commands = true;
        config.policy.max_permissions = Permissions::FullAccess;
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
fn write(h: &Harness, job: u64, epoch: u64, file: &str) -> StartJob {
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

fn after(mut command: StartJob, job: u64, epoch: u64) -> StartJob {
    command.continues = Some(ContinueFrom {
        job: JobId::new(job),
        attempt: AttemptNo::FIRST,
        lease_epoch: LeaseEpoch::new(epoch),
        job_key: None,
        new_session: true,
        git_ref: None,
        usage: None,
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
/// made stays, however old.
#[tokio::test]
async fn cleaning_up_removes_only_what_no_job_used() {
    let h = commands();
    h.send(&write(&h, 7, 3, "{out}/r.ini")).await;
    h.settle().await;
    let begun = write(&h, 8, 4, "{out}/r.ini");
    let (places, using) = series::open(&h.ctx, &begun)
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    drop(using);
    std::fs::write(places.files.join("half"), "x").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(trees(&h), ["j-7-3", "j-8-4"]);
    cleanup::pass(&h.ctx, &h.executor, Some(i64::MAX)).await;
    assert_eq!(trees(&h), ["j-7-3"]);
    assert!(!places.temp.exists());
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
