//! The tray's connection to the hub, on a thread of its own: follows the board's events and
//! does what the menu asks for.

use std::time::Duration;

use anyhow::Context as _;
use qarig_client::client::{ApiClient, REQUEST_TIMEOUT, decode};
use qarig_client::failure::Failure;
use qarig_client::home::Home;
use qarig_platform::service::BackgroundProgram;
use qarig_protocol::Timestamp;
use qarig_protocol::api::{BoardEvent, BoardLoginLink};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{Instant, sleep};

use crate::state::{Model, View};

/// Between two attempts to connect.
const RETRY: Duration = Duration::from_secs(2);

/// How long the hub may be away, for example for an upgrade, before the icon says so.
const PATIENCE: Duration = Duration::from_secs(10);

/// How often to look whether time alone changed something: a question waits too long, the
/// taskbar has another colour.
const TICK: Duration = Duration::from_secs(15);

/// What the menu and the window ask for.
#[derive(Debug)]
pub enum Ask {
    /// A link that logs the board's window in.
    Login(Login),
    /// Give a machine no new jobs, or jobs again.
    Pause {
        /// The machine.
        node: String,
        /// Whether to pause it.
        pause: bool,
    },
    /// Start the hub.
    Start,
}

/// What to do with a login link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Login {
    /// The job to show.
    pub job: Option<u64>,
    /// Whether the person asked for the window just now.
    pub show: bool,
}

/// What the thread tells.
#[derive(Debug)]
pub enum Told {
    /// How things stand.
    View(View),
    /// The hub is back after it was gone: it knows no session of before.
    Back,
    /// The answer to [`Ask::Login`].
    Link(Login, Result<String, String>),
    /// Something asked for did not work.
    Failed(String),
    /// Time passed.
    Tick,
}

/// Follows the hub until `tell` says that nobody listens.
pub async fn follow(home: Home, mut asks: UnboundedReceiver<Ask>, tell: impl Fn(Told) -> bool) {
    let mut lost = Instant::now();
    let mut was_up = false;
    let mut shown = None;
    let mut show = |view: View| {
        if shown.as_ref() == Some(&view) {
            return true;
        }
        shown = Some(view.clone());
        tell(Told::View(view))
    };
    loop {
        match connect(&home).await {
            Ok((client, mut events)) => {
                if was_up && !tell(Told::Back) {
                    return;
                }
                was_up = true;
                let mut model = Model::default();
                let mut ready = false;
                let mut tick = tokio::time::interval(TICK);
                loop {
                    tokio::select! {
                        event = events.next() => match event {
                            Ok(event) => {
                                ready |= matches!(event, BoardEvent::Snapshot { .. });
                                model.apply(event);
                            }
                            Err(e) => {
                                tracing::info!("the hub is gone: {e}");
                                break;
                            }
                        },
                        ask = asks.recv() => {
                            let Some(ask) = ask else { return };
                            if !answer(&home, Some(&client), ask, &tell).await {
                                return;
                            }
                        }
                        _ = tick.tick() => if !tell(Told::Tick) { return },
                    }
                    let (free, room) = here(&home);
                    model.free_here(free, room);
                    if ready && !show(model.view(&Timestamp::now())) {
                        return;
                    }
                }
                lost = Instant::now();
            }
            Err(e) => tracing::debug!("no hub: {e}"),
        }
        if lost.elapsed() >= PATIENCE && !show(View::default()) {
            return;
        }
        tokio::select! {
            () = sleep(RETRY) => {}
            ask = asks.recv() => {
                let Some(ask) = ask else { return };
                if !answer(&home, None, ask, &tell).await {
                    return;
                }
            }
        }
        if !tell(Told::Tick) {
            return;
        }
    }
}

/// The free bytes on the fullest disk that work on this machine fills, and how many there should be.
fn here(home: &Home) -> (Option<u64>, u64) {
    let room = home.hub_config().map_or(0, |config| config.hub.room_bytes);
    let places = [
        ("data", Some(home.dir.clone())),
        ("temporary files", Some(std::env::temp_dir())),
        ("code", qarig_client::room::last_checkout(&home.dir)),
    ];
    let places: Vec<_> = places
        .into_iter()
        .filter_map(|(what, dir)| Some((what, dir?)))
        .collect();
    let free = qarig_client::room::low_places(&places, u64::MAX);
    (free.first().map(|(_, free)| *free), room)
}

async fn connect(home: &Home) -> Result<(ApiClient, qarig_client::events::Events), Failure> {
    // Read again each time: the port may have changed.
    let client = home.api_client()?;
    let events = client.events().await?;
    Ok((client, events))
}

/// Does what was asked. `false` when nobody listens any more.
async fn answer(
    home: &Home,
    client: Option<&ApiClient>,
    ask: Ask,
    tell: &impl Fn(Told) -> bool,
) -> bool {
    let fresh;
    let client = match client {
        Some(client) => Ok(client),
        None => {
            fresh = home.api_client();
            fresh.as_ref().map_err(Clone::clone)
        }
    };
    let done = match ask {
        Ask::Login(login) => {
            let link = match client {
                Ok(client) => link(client).await,
                Err(e) => Err(e),
            };
            return tell(Told::Link(login, link.map_err(|e| e.error.message)));
        }
        Ask::Pause { node, pause } => {
            let action = if pause { "drain" } else { "resume" };
            match client {
                Ok(client) => client
                    .post(
                        &["api", "v1", "nodes", &node, action],
                        &json!({}),
                        REQUEST_TIMEOUT,
                    )
                    .await
                    .map(drop)
                    .map_err(|e| e.error.message),
                Err(e) => Err(e.error.message),
            }
        }
        Ask::Start => {
            let spec = home.service_spec(BackgroundProgram::Hub);
            let started = tokio::task::spawn_blocking(move || {
                let service = qarig_platform::service::system_service(spec)?;
                anyhow::ensure!(service.registered()?, "qarig is not installed");
                service.start().context("cannot start qarig")
            });
            started
                .await
                .map_err(anyhow::Error::from)
                .and_then(|started| started)
                .map_err(|e| format!("{e:#}"))
        }
    };
    match done {
        Ok(()) => true,
        Err(why) => {
            tracing::warn!("{why}");
            tell(Told::Failed(why))
        }
    }
}

async fn link(client: &ApiClient) -> Result<String, Failure> {
    let answer = client
        .post(
            &["api", "v1", "board", "login-links"],
            &json!({}),
            REQUEST_TIMEOUT,
        )
        .await?;
    Ok(decode::<BoardLoginLink>(answer)?.url)
}
