//! Asking about a job the hub has taken while the hub restarts, for example for an upgrade: the job goes
//! on meanwhile, so whoever waits for its end waits for the hub as well.

use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

use crate::client::ApiClient;
use crate::commands::jobs::is_transient;
use crate::failure::Failure;

/// How long the hub may be away.
const AWAY: Duration = Duration::from_secs(280);

const MAX_PAUSE: Duration = Duration::from_secs(5);

/// The pauses between two tries.
#[derive(Debug)]
pub struct Patience {
    /// When it ends; [`AWAY`] after the first failure while there was none.
    until: Option<Instant>,
    pause: Duration,
}

impl Patience {
    /// Until the hub has been away for [`AWAY`].
    pub fn long() -> Self {
        Self {
            until: None,
            pause: Duration::from_millis(250),
        }
    }

    /// Until then, for a caller that has to answer.
    pub fn until(until: Instant) -> Self {
        Self {
            until: Some(until),
            ..Self::long()
        }
    }

    /// Pauses before the next try, or gives `failure` back: the hub is not restarting, or it takes too long.
    pub async fn after(&mut self, failure: Failure) -> Result<(), Failure> {
        let now = Instant::now();
        let until = *self.until.get_or_insert(now + AWAY);
        let left = until.saturating_duration_since(now);
        if !is_transient(&failure) || left.is_zero() {
            return Err(failure);
        }
        tokio::time::sleep(self.pause.min(left)).await;
        self.pause = (self.pause * 2).min(MAX_PAUSE);
        Ok(())
    }
}

/// `GET` of something of a job the hub has taken.
pub async fn get(
    client: &ApiClient,
    path: &[&str],
    mut patience: Patience,
) -> Result<Value, Failure> {
    loop {
        match client.get(path, &[]).await {
            Ok(value) => return Ok(value),
            Err(failure) => patience.after(failure).await?,
        }
    }
}
