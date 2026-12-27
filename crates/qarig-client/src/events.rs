//! The board's server-sent events (`GET /api/v1/events`, `docs/api.md` §5), as a program
//! reads them.

use std::time::Duration;

use qarig_protocol::api::BoardEvent;

use crate::failure::Failure;

/// The hub sends at least a comment every 15 seconds; a connection silent for this long is
/// gone, for example because the machine slept.
const SILENCE: Duration = Duration::from_secs(45);

/// More than any event has: a snapshot is bounded, and this is no place to run out of memory.
const MAX_EVENT_BYTES: usize = 64 * 1024 * 1024;

/// An open stream of events. It starts with a snapshot.
#[derive(Debug)]
pub struct Events {
    response: reqwest::Response,
    lines: Lines,
}

impl Events {
    pub(crate) fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            lines: Lines::default(),
        }
    }

    /// The next event this version knows; others are skipped. Fails when the connection ends.
    pub async fn next(&mut self) -> Result<BoardEvent, Failure> {
        loop {
            while let Some(data) = self.lines.next() {
                match serde_json::from_str(&data) {
                    Ok(event) => return Ok(event),
                    Err(e) => tracing::debug!("skipped an event: {e}"),
                }
            }
            let chunk = tokio::time::timeout(SILENCE, self.response.chunk())
                .await
                .map_err(|_| Failure::unreachable("the hub went silent"))?
                .map_err(|e| Failure::unreachable(format!("the connection was lost: {e}")))?
                .ok_or_else(|| Failure::unreachable("the hub closed the connection"))?;
            self.lines.push(&chunk);
            if self.lines.0.len() > MAX_EVENT_BYTES {
                return Err(Failure::internal("the hub sent an event that is too large"));
            }
        }
    }
}

/// What arrived and was not read yet.
#[derive(Debug, Default)]
struct Lines(Vec<u8>);

impl Lines {
    fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// The data of the next complete event. The hub writes each event's JSON as one `data` line.
    fn next(&mut self) -> Option<String> {
        while let Some(end) = self.0.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.0.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            if let Some(data) = line.trim_end().strip_prefix("data:") {
                return Some(data.trim_start().to_owned());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_arrive_in_pieces() {
        let mut lines = Lines::default();
        lines.push(b"id: 1\nevent: counts\nda");
        assert_eq!(lines.next(), None);
        lines.push("ta: {\"a\":\"\u{952e}".as_bytes().split_at(12).0);
        assert_eq!(lines.next(), None);
        lines.push("ta: {\"a\":\"\u{952e}".as_bytes().split_at(12).1);
        lines.push(b"\"}\r\n\n: keep-alive\n\ndata: {}\n");
        assert_eq!(lines.next().as_deref(), Some("{\"a\":\"\u{952e}\"}"));
        assert_eq!(lines.next().as_deref(), Some("{}"));
        assert_eq!(lines.next(), None);
    }
}
