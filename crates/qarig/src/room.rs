//! Whether this machine runs out of space, which nobody would be told otherwise: jobs do not run
//! here, so none waits for room.

use std::path::{Path, PathBuf};

use qarig_client::room::low_places;
use qarig_protocol::api::NodeView;

use crate::client::{ApiClient, decode};
use crate::home::Home;

/// One line for whoever is about to do something here, when a disk that work on this machine fills
/// is nearly full: which, and which machine has room. `None` while there is enough, or when that
/// cannot be told.
pub async fn note(client: &ApiClient, home: &Home, dir: Option<&Path>) -> Option<String> {
    let room = home.hub_config().ok()?.hub.room_bytes;
    let mut places = vec![("qarig's data", home.dir.clone())];
    places.push(("temporary files", std::env::temp_dir()));
    let here = dir.map(Path::to_path_buf).or(std::env::current_dir().ok());
    places.extend(here.map(|dir: PathBuf| ("the current directory", dir)));
    let low = low_places(&places, room);
    let (what, free) = low.first()?;
    let mut line = format!(
        "This machine runs out of space: {} GiB left for {what}. Installing, building and testing much belongs on another \
         one now: `qarig run --local -- COMMAND`",
        free >> 30
    );
    if let Some(other) = roomiest(client, room).await {
        line.push_str(&format!(" ({other})"));
    }
    Some(line)
}

/// The machine with the most room that takes commands.
async fn roomiest(client: &ApiClient, room: u64) -> Option<String> {
    let nodes: Vec<NodeView> =
        decode(client.get(&["api", "v1", "nodes"], &[]).await.ok()?).ok()?;
    nodes
        .iter()
        .filter(|node| node.online && node.commands && !node.local)
        .filter_map(|node| Some((node, node.storage.as_ref()?.free_bytes?)))
        .filter(|(_, free)| *free > room)
        .max_by_key(|(_, free)| *free)
        .map(|(node, free)| format!("{} has {} GiB", node.name, free >> 30))
}
