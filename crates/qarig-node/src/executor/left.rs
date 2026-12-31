//! Programs that a command leaves running for the commands that go on from it (ADR 0044): between
//! two commands that share a screen, the window on it stays open.
//!
//! The hub says for which commands ([`KeepRunning`]) and when it is over ([`LetGo`]). The node ends
//! them by itself when it hears nothing, before a job of another series takes one of their devices,
//! before other code comes into their directory, and when it stops.

use qarig_platform::ProcessTree;
use qarig_protocol::node::{KeepRunning, LetGo};

use super::*;

/// How long ending the programs of a command may take.
const END_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the node looks whether programs it keeps are over.
const LOOK_INTERVAL: Duration = Duration::from_secs(5);

/// What a command left running.
#[derive(Debug)]
pub(super) struct Left {
    ids: AttemptIds,
    keep: KeepRunning,
    resources: Vec<ResourceName>,
    tree: ProcessTree,
    /// Until when it stays without another job of the series.
    until: Instant,
}

impl Executor {
    fn left(&self) -> MutexGuard<'_, Vec<Left>> {
        self.left.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps what an attempt left running, unless its series was let go of meanwhile: then the tree
    /// comes back. Called before the attempt's end is committed.
    fn keep_left(&self, ids: AttemptIds, tree: ProcessTree) -> Option<ProcessTree> {
        // Together with `let_go`, which takes the same locks in the same order.
        let attempts = self.attempts();
        let Some((keep, resources)) = attempts
            .get(&ids.epoch.get())
            .and_then(|a| Some((a.keep?, a.resources.clone())))
        else {
            return Some(tree);
        };
        self.left().push(Left {
            ids,
            keep,
            resources,
            tree,
            until: Instant::now() + Duration::from_secs(keep.for_s.into()),
        });
        None
    }

    /// Takes over what an attempt left running, and looks after it until it is over.
    pub(super) async fn take_left(self: &Arc<Self>, ids: AttemptIds, tree: Option<ProcessTree>) {
        let Some(tree) = tree else { return };
        if let Err(e) = self.note_kept(ids.epoch, true) {
            // A restart would not find them (Unix).
            tracing::error!(error = %e, "cannot record programs that stay open; ending them");
            self.end_tree(ids, Vec::new(), tree).await;
            return;
        }
        if let Some(tree) = self.keep_left(ids, tree) {
            self.end_tree(ids, Vec::new(), tree).await;
            return;
        }
        tracing::info!(job = %ids.job, "programs of a command stay open for the next one");
        let this = Arc::clone(self);
        self.spawn(async move {
            while this.look_after(ids.epoch).await {
                tokio::time::sleep(LOOK_INTERVAL).await;
            }
        });
    }

    /// Ends what the attempt left when its time is over. Returns whether it goes on.
    async fn look_after(&self, epoch: LeaseEpoch) -> bool {
        let now = Instant::now();
        let over = {
            let attempts = self.attempts();
            let mut left = self.left();
            let Some(at) = left.iter().position(|l| l.ids.epoch == epoch) else {
                return false;
            };
            let entry = &mut left[at];
            let series = entry.keep.series;
            if attempts
                .values()
                .any(|a| a.is_active() && a.keep.is_some_and(|k| k.series == series))
            {
                entry.until = now + Duration::from_secs(entry.keep.for_s.into());
            }
            now >= entry.until || !entry.tree.descendants_alive().unwrap_or(true)
        };
        if over {
            self.end_left(|l| l.ids.epoch == epoch).await;
        }
        !over
    }

    /// The devices of a series are free for others.
    pub fn let_go(self: &Arc<Self>, command: LetGo) {
        for attempt in self.attempts().values_mut() {
            attempt.keep = attempt.keep.filter(|k| k.series != command.series);
        }
        let this = Arc::clone(self);
        self.spawn(async move { this.end_left(|l| l.keep.series == command.series).await });
    }

    /// Before a job is prepared: ends what others left on its devices, and what its own series left
    /// when it brings other code.
    pub(super) async fn make_way(&self, command: &StartJob) {
        let own = command.keep.map(|k| k.series);
        let other_code = command.code.is_some()
            || command
                .continues
                .as_ref()
                .is_some_and(|from| from.git_ref.is_some());
        self.end_left(|left| {
            if own == Some(left.keep.series) {
                other_code
            } else {
                left.resources.iter().any(|r| command.resources.contains(r))
            }
        })
        .await;
    }

    /// Ends the programs `which` picks. Returns when they are gone, also those that another call is
    /// ending.
    async fn end_left(&self, which: impl Fn(&Left) -> bool) {
        let _ending = self.ending_left.lock().await;
        let picked: Vec<Left> = {
            let mut left = self.left();
            let (picked, rest) = std::mem::take(&mut *left).into_iter().partition(&which);
            *left = rest;
            picked
        };
        for Left {
            ids,
            resources,
            tree,
            ..
        } in picked
        {
            self.end_tree(ids, resources, tree).await;
        }
    }

    async fn end_tree(&self, ids: AttemptIds, resources: Vec<ResourceName>, mut tree: ProcessTree) {
        match tree.kill_tree(END_TIMEOUT).await {
            Ok(_) => tracing::info!(job = %ids.job, "programs a command left open are ended"),
            Err(e) => {
                tracing::warn!(error = %e, job = %ids.job, "programs a command left open may still run");
                let recorded = RecordedLaunch {
                    root: Some(tree.identity()),
                    boot_id: self.ctx.store.boot_id().as_str().to_owned(),
                    marker: self.ctx.store.marker(ids.epoch),
                };
                self.lingering().insert(
                    ids.epoch.get(),
                    Lingering {
                        job: ids.job,
                        resources,
                        recorded,
                    },
                );
                return;
            }
        }
        if let Err(e) = self.note_kept(ids.epoch, false) {
            tracing::warn!(error = %e, "cannot record that kept programs are ended");
        }
    }

    pub(super) fn note_kept(
        &self,
        epoch: LeaseEpoch,
        kept: bool,
    ) -> Result<(), crate::db::DbError> {
        self.ctx.store.with_conn(|conn| {
            conn.execute(
                "UPDATE launches SET kept_running = ?2 WHERE lease_epoch = ?1",
                params![epoch_i64(epoch), kept],
            )
        })?;
        Ok(())
    }

    /// Ends at once what is kept: the node program stops.
    pub(super) fn drop_left(&self) {
        self.left().clear();
    }

    /// Whether programs of an ended command are kept open.
    pub(super) fn keeps(&self, epoch: LeaseEpoch) -> bool {
        self.left().iter().any(|l| l.ids.epoch == epoch)
    }
}
