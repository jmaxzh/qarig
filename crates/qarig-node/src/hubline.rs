//! Asking the hub something outside the event stream (protocol 1.11): whether a directory may be
//! removed. Nothing is queued: without a connection there is no answer, and whoever asks has to
//! manage without one.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use qarig_protocol::node::{AskRemoval, NodeFrame, ProtocolVersion, RemovalAnswer, UsedBy};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::cleanup::kept::Asked;

/// The version that defines `ask_removal`, `storage` and `remove_directory`.
const SINCE: ProtocolVersion = ProtocolVersion::new(1, 11);

/// How long an answer may take. The hub only looks into its database.
const PATIENCE: Duration = Duration::from_secs(30);

/// Why there is no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoAnswer {
    /// The hub is not connected, or did not answer in time.
    Away,
    /// The hub is of a version that does not know the question.
    Older,
}

#[derive(Debug, Default)]
enum Line {
    #[default]
    Away,
    Older,
    Open(mpsc::UnboundedSender<NodeFrame>),
}

#[derive(Debug, Default)]
struct State {
    line: Line,
    asked: u64,
    waiting: HashMap<u64, oneshot::Sender<RemovalAnswer>>,
}

/// The line to the hub, for everyone but the connection itself, which opens and closes it.
#[derive(Debug, Default)]
pub(crate) struct HubLine {
    state: Mutex<State>,
    /// What jobs left has changed: `storage` is sent again.
    pub storage_due: Notify,
    /// The directories a person named, by path, until they are gone.
    asked: Mutex<HashMap<String, Asked>>,
}

impl HubLine {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What became of the directories a person named.
    pub fn asked(&self) -> std::sync::MutexGuard<'_, HashMap<String, Asked>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the line of a new connection; what is asked arrives at the receiver.
    pub fn open(&self, negotiated: Option<ProtocolVersion>) -> mpsc::UnboundedReceiver<NodeFrame> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = self.state();
        state.waiting.clear();
        state.line = match negotiated {
            Some(_) if Self::known(negotiated) => Line::Open(sender),
            Some(_) => Line::Older,
            // Of another major version: nothing is known of what it would say.
            None => Line::Away,
        };
        receiver
    }

    /// Whether a hub of this version knows `storage`.
    pub fn known(negotiated: Option<ProtocolVersion>) -> bool {
        negotiated.is_some_and(|version| version >= SINCE)
    }

    /// The connection is over: nobody gets an answer any more.
    pub fn close(&self) {
        let mut state = self.state();
        state.line = Line::Away;
        state.waiting.clear();
    }

    /// Hands an answer to whoever asked.
    pub fn answered(&self, answer: RemovalAnswer) {
        let waiting = self.state().waiting.remove(&answer.question);
        if let Some(waiting) = waiting {
            let _ = waiting.send(answer);
        }
    }

    /// Asks whether a directory these attempts used may be removed.
    pub async fn ask_removal(&self, attempts: Vec<UsedBy>) -> Result<RemovalAnswer, NoAnswer> {
        let (question, answer) = {
            let mut state = self.state();
            state.asked += 1;
            let question = state.asked;
            let Line::Open(sender) = &state.line else {
                return Err(match state.line {
                    Line::Older => NoAnswer::Older,
                    _ => NoAnswer::Away,
                });
            };
            let frame = NodeFrame::AskRemoval(AskRemoval { question, attempts });
            if sender.send(frame).is_err() {
                return Err(NoAnswer::Away);
            }
            let (tell, answer) = oneshot::channel();
            state.waiting.insert(question, tell);
            (question, answer)
        };
        match tokio::time::timeout(PATIENCE, answer).await {
            Ok(Ok(answer)) => Ok(answer),
            _ => {
                self.state().waiting.remove(&question);
                Err(NoAnswer::Away)
            }
        }
    }
}

/// A hub that lets everything go, for tests of what else keeps a directory.
#[cfg(test)]
pub(crate) fn lets_everything_go(ctx: &std::sync::Arc<crate::context::Context>) {
    let mut questions = ctx.hub.open(Some(qarig_protocol::node::PROTOCOL_VERSION));
    let ctx = std::sync::Arc::downgrade(ctx);
    tokio::spawn(async move {
        while let Some(NodeFrame::AskRemoval(ask)) = questions.recv().await {
            let Some(ctx) = ctx.upgrade() else { return };
            ctx.hub.answered(RemovalAnswer {
                question: ask.question,
                verdict: qarig_protocol::node::RemovalVerdict::Free,
                job: None,
                ended_ms_ago: None,
                directories: Vec::new(),
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use qarig_protocol::node::{PROTOCOL_VERSION, RemovalVerdict};

    use super::*;

    fn free(question: u64) -> RemovalAnswer {
        RemovalAnswer {
            question,
            verdict: RemovalVerdict::Free,
            job: None,
            ended_ms_ago: None,
            directories: Vec::new(),
        }
    }

    #[tokio::test]
    async fn an_answer_reaches_whoever_asked_and_a_lost_connection_is_none() {
        let line = HubLine::default();
        assert_eq!(line.ask_removal(vec![]).await, Err(NoAnswer::Away));
        let _old = line.open(Some(ProtocolVersion::new(1, 10)));
        assert_eq!(line.ask_removal(vec![]).await, Err(NoAnswer::Older));
        let _other = line.open(None);
        assert_eq!(line.ask_removal(vec![]).await, Err(NoAnswer::Away));

        let mut hub = line.open(Some(PROTOCOL_VERSION));
        let (first, second, ()) =
            tokio::join!(line.ask_removal(vec![]), line.ask_removal(vec![]), async {
                let mut asked = Vec::new();
                for _ in 0..2 {
                    if let Some(NodeFrame::AskRemoval(ask)) = hub.recv().await {
                        asked.push(ask.question);
                    }
                }
                // One of another connection answers nobody.
                line.answered(free(99));
                line.answered(free(asked[1]));
                line.close();
            });
        let answers = [first, second];
        assert_eq!(answers.iter().filter(|a| a.is_ok()).count(), 1);
        assert!(answers.contains(&Err(NoAnswer::Away)), "{answers:?}");
        assert_eq!(line.ask_removal(vec![]).await, Err(NoAnswer::Away));
    }
}
