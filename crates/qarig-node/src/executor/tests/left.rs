//! Programs a command leaves running for the commands that go on from it.

use qarig_protocol::node::{KeepRunning, LetGo};

use super::places::{after, commands_with, write};
use super::*;

const SERIES: KeepRunning = KeepRunning {
    series: JobId::new(7),
    for_s: 600,
};

fn commands() -> Harness {
    commands_with(|config| {
        let device = toml::from_str("description = \"a device\"").unwrap_or_else(|e| panic!("{e}"));
        config.resources.insert(ResourceName::new("phone"), device);
    })
}

/// A command that starts a program and ends at once. The program writes to its output, which it got
/// from the command, and then to `beat` in the working directory, again and again: it stops when it
/// cannot print any more.
fn starts_a_program(h: &Harness, job: u64, epoch: u64) -> StartJob {
    let mut command = write(h, job, epoch, "x");
    command.resources = vec![ResourceName::new("phone")];
    command.places = false;
    let parts = if cfg!(windows) {
        let script = "$ErrorActionPreference = 'Stop'\nwhile ($true) { [Console]::Out.WriteLine('on'); [Console]::Out.Flush(); \
                      [IO.File]::AppendAllText(\"$PSScriptRoot\\beat\", 'x'); Start-Sleep -Milliseconds 50 }";
        std::fs::write(h.work.join("on.ps1"), script).unwrap_or_else(|e| panic!("{e}"));
        serde_json::json!([
            "powershell",
            "-NoProfile",
            "-Command",
            "Start-Process -NoNewWindow powershell -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','on.ps1'; \
             while (-not (Test-Path beat)) { Start-Sleep -Milliseconds 50 }"
        ])
    } else {
        serde_json::json!([
            "sh",
            "-c",
            "(while echo on; do printf x >> beat; sleep 0.05; done) & while [ ! -e beat ]; do sleep 0.05; done"
        ])
    };
    command.prompt = parts.to_string();
    command.keep = Some(SERIES);
    command
}

/// Whether the program runs: whether it goes on writing.
async fn beats(h: &Harness) -> bool {
    let size = || std::fs::metadata(h.work.join("beat")).map_or(0, |m| m.len());
    let before = size();
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if size() > before {
            return true;
        }
    }
    false
}

async fn finished(h: &Harness, count: usize) {
    let ended = || h.of_kind("job_finished").len() == count;
    until("the job's end", || {
        let rejected = h.of_kind("job_rejected");
        assert!(rejected.is_empty(), "{rejected:?}");
        ended()
    })
    .await;
}

/// The program stays, with somebody to read what it prints, while its series goes on, also with a
/// command that names no device. Before others get the device it is gone.
#[tokio::test]
async fn a_program_stays_open_for_the_next_command_and_not_for_others() {
    let h = commands();
    h.send(&starts_a_program(&h, 7, 3)).await;
    finished(&h, 1).await;
    let end = &h.of_kind("job_finished")[0];
    assert_eq!(end["outcome"], "completed", "{end}");
    assert_eq!(end["treeGone"], true, "nothing holds the device: {end}");
    assert!(beats(&h).await && h.executor.keeps(LeaseEpoch::new(3)));
    // The device is the hub's to give away.
    assert!(h.executor.held_resources(None).is_empty());

    let mut next = after(write(&h, 8, 4, "r.ini"), 7, 3);
    next.keep = Some(SERIES);
    h.send(&next).await;
    finished(&h, 2).await;
    assert!(beats(&h).await);
    // Neither does a job that needs no device end it.
    h.send(&write(&h, 9, 5, "r.ini")).await;
    finished(&h, 3).await;
    assert!(beats(&h).await);

    let mut other = write(&h, 10, 6, "r.ini");
    other.resources = vec![ResourceName::new("phone")];
    h.send(&other).await;
    finished(&h, 4).await;
    assert!(!h.executor.keeps(LeaseEpoch::new(3)));
    assert!(!beats(&h).await);
    assert!(h.ctx.store.kept_running().is_ok_and(|rows| rows.is_empty()));
}

/// Nothing stays of a command that is not to keep anything, that was stopped, or whose series let go
/// while it ran.
#[tokio::test]
async fn nothing_stays_of_other_commands() {
    let h = commands();
    let mut plain = starts_a_program(&h, 7, 3);
    plain.keep = None;
    h.send(&plain).await;
    finished(&h, 1).await;
    assert!(!beats(&h).await);

    for (job, epoch, stopped) in [(8, 4, true), (9, 5, false)] {
        let _ = std::fs::remove_file(h.work.join("beat"));
        let mut slow = starts_a_program(&h, job, epoch);
        let more = if cfg!(windows) {
            "; Start-Sleep 4\"]"
        } else {
            "; sleep 4\"]"
        };
        slow.prompt = slow.prompt.replace("\"]", more);
        h.send(&slow).await;
        until("the program", || h.work.join("beat").exists()).await;
        if stopped {
            h.executor.stop_job(&stop(job, epoch)).await;
        } else {
            h.executor.let_go(LetGo {
                series: SERIES.series,
            });
        }
        finished(&h, epoch as usize - 2).await;
        assert!(!h.executor.keeps(LeaseEpoch::new(epoch)));
        assert!(!beats(&h).await, "stopped: {stopped}");
    }
}

/// It ends when the hub says so, when other code comes into the directory, when nobody comes back,
/// and with the node.
#[tokio::test]
async fn a_program_that_stayed_open_ends() {
    let h = commands();
    for (epoch, how) in ["let go", "other code", "time", "node"]
        .into_iter()
        .enumerate()
    {
        let epoch = epoch as u64 + 3;
        let _ = std::fs::remove_file(h.work.join("beat"));
        let mut command = starts_a_program(&h, epoch, epoch);
        if how == "time" {
            command.keep = Some(KeepRunning { for_s: 1, ..SERIES });
        }
        h.send(&command).await;
        until("the program is kept", || {
            h.executor.keeps(LeaseEpoch::new(epoch))
        })
        .await;
        match how {
            "let go" => {
                assert!(beats(&h).await);
                h.executor.let_go(LetGo {
                    series: SERIES.series,
                });
            }
            "other code" => {
                let mut next = after(write(&h, 90, 90, "r.ini"), epoch, epoch);
                next.keep = Some(SERIES);
                if let Some(from) = &mut next.continues {
                    from.git_ref = Some("other".into());
                }
                h.send(&next).await;
            }
            "node" => h.executor.shutdown(),
            _ => {}
        }
        until(how, || !h.executor.keeps(LeaseEpoch::new(epoch))).await;
        assert!(!beats(&h).await, "{how}");
    }
}

/// What a node that was killed kept open is ended when it starts again.
#[tokio::test]
async fn a_restart_ends_what_was_kept() {
    let h = commands();
    let tree = stand_in_tree();
    let root = tree.identity();
    h.ctx
        .store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO launches (lease_epoch, job, attempt, task, runtime, state, boot_id, marker, pid,
                                       process_start_time, accepted_at_ms, ended_at_ms, outcome, tree_gone, kept_running)
                 VALUES (7, 3, 1, 'cli:1', 'command', 'ended', 'boot-1', 'm-7', ?1, ?2, 1, 2, 'completed', 1, 1)",
                params![root.pid, i64::try_from(root.start_time).unwrap_or(i64::MAX)],
            )
        })
        .unwrap_or_else(|e| panic!("{e}"));
    h.executor.recover().await;
    assert!(!root.is_running());
    assert!(h.ctx.store.kept_running().is_ok_and(|rows| rows.is_empty()));
    assert!(h.of_kind("job_finished").is_empty(), "its end is known");
}
