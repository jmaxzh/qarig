//! Recovery after a restart: attempts an earlier run left unfinished are ended and
//! reported `lost`, never run again.

use super::*;

/// How long the node waits for a recorded process tree to end after a restart.
const RECOVERY_KILL_TIMEOUT: Duration = Duration::from_secs(10);

impl Executor {
    /// Startup recovery: every attempt left in `launching`, `running` or `stopping` by an
    /// earlier run is ended (its recorded process tree killed, or found by its marker) and
    /// reported `lost`. Nothing is started again. Processes of ended attempts that an earlier
    /// run could not end keep their resources busy, as they did before the restart. Returns the
    /// attempts that were lost.
    pub async fn recover(&self) -> Vec<AttemptIds> {
        match self.ctx.store.left_running() {
            Ok(rows) => {
                for row in rows.iter().filter(|row| self.may_run(row)) {
                    self.keep_busy(row, self.recorded(row));
                }
            }
            Err(e) => tracing::error!(error = %e, "cannot read launch records"),
        }
        self.end_kept_by_an_earlier_run().await;
        let rows = match self.ctx.store.open_launches() {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(error = %e, "cannot read launch records");
                return Vec::new();
            }
        };
        let boot = self.ctx.store.boot_id().as_str().to_owned();
        let mut lost = Vec::new();
        for row in rows {
            let recorded = self.recorded(&row);
            let tree =
                qarig_platform::kill_recorded_tree(&recorded, &boot, RECOVERY_KILL_TIMEOUT).await;
            let tree_gone = matches!(tree, Ok(RecordedTree::Gone | RecordedTree::Killed));
            if let Err(e) = &tree {
                tracing::warn!(error = %e, epoch = row.lease_epoch, "a recorded process tree may still run");
            }
            if !tree_gone {
                self.keep_busy(&row, recorded);
            }
            let ids = AttemptIds {
                job: JobId::new(row.job),
                attempt: AttemptNo::new(row.attempt),
                epoch: LeaseEpoch::new(row.lease_epoch),
            };
            let end = End {
                outcome: Outcome::Lost,
                verdict: None,
                exit: Some(ExitInfo {
                    code: None,
                    signal: None,
                    end: ProcessEnd::Unknown,
                }),
                stop_requested: row.stop_requested,
                duration_ms: None,
                error: Some(
                    "the node program stopped while the attempt was running; it is not run again"
                        .to_owned(),
                ),
                tree_gone,
                // Recovered after a restart: the node holds no quota of that time.
                quota_end: None,
                checks: vec![],
                left: None,
            };
            self.commit_finished(ids, end, None, "lost").await;
            lost.push(ids);
        }
        lost
    }

    /// Programs an earlier run kept open for the next command of a series: nobody waits for them any
    /// more. (On Windows they ended with it.)
    async fn end_kept_by_an_earlier_run(&self) {
        let rows = match self.ctx.store.kept_running() {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(error = %e, "cannot read launch records");
                return;
            }
        };
        let boot = self.ctx.store.boot_id().as_str().to_owned();
        for row in rows {
            let recorded = self.recorded(&row);
            match qarig_platform::kill_recorded_tree(&recorded, &boot, RECOVERY_KILL_TIMEOUT).await
            {
                Ok(RecordedTree::Gone | RecordedTree::Killed) => {
                    if let Err(e) = self.note_kept(LeaseEpoch::new(row.lease_epoch), false) {
                        tracing::warn!(error = %e, "cannot record that kept programs are ended");
                    }
                }
                other => {
                    tracing::warn!(
                        ?other,
                        epoch = row.lease_epoch,
                        "kept programs may still run"
                    );
                    self.keep_busy(&row, recorded);
                }
            }
        }
    }

    /// Keeps the resources of an ended attempt busy until its processes are gone.
    fn keep_busy(&self, row: &LaunchRow, recorded: RecordedLaunch) {
        self.lingering().insert(
            row.lease_epoch,
            Lingering {
                job: JobId::new(row.job),
                resources: row.resources.iter().map(ResourceName::new).collect(),
                recorded,
            },
        );
    }
}
