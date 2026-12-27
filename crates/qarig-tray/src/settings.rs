//! What the tray remembers, in `tray/settings.json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::text::Lang;

const FILE_NAME: &str = "settings.json";

/// The settings. One that cannot be read is left at its default.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// The language, if one was chosen in the menu.
    pub language: Option<Lang>,
    /// Where the board's window was.
    pub window: Option<Place>,
    #[serde(skip)]
    file: PathBuf,
}

/// A window's place, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    /// The left edge.
    pub x: i32,
    /// The top edge.
    pub y: i32,
    /// The width of its content.
    pub width: u32,
    /// The height of its content.
    pub height: u32,
    /// Whether it filled the screen; the rest is then what it was before.
    pub maximized: bool,
}

impl Settings {
    /// Reads the settings in `dir`.
    pub fn read(dir: &Path) -> Self {
        let file = dir.join(FILE_NAME);
        let read = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok());
        Self {
            file,
            ..read.unwrap_or_default()
        }
    }

    /// Writes them; without it, the next start knows less.
    pub fn write(&self) {
        let written = serde_json::to_vec_pretty(self)
            .map_err(std::io::Error::from)
            .and_then(|bytes| std::fs::write(&self.file, bytes));
        if let Err(e) = written {
            tracing::warn!("cannot write {}: {e}", self.file.display());
        }
    }
}
