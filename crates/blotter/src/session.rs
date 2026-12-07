//! Autosave and resume, so an unattended show survives crashes, power cuts and
//! reboots: Blotter relaunches with the same project on the same monitor.
//!
//! Two files live in the per-user data directory (for example
//! `~/.local/share/blotter` on Linux):
//! - `autosave.blotter`: the current project, including unsaved changes
//! - `session.json`: which file it belongs to, whether it has unsaved
//!   changes, and where the output window was open

use std::path::{Path, PathBuf};

use blotter_core::{Project, SceneId, file};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    /// The project file the autosave belongs to, if it has been saved.
    pub project_path: Option<PathBuf>,
    /// The autosave has changes not yet saved to `project_path`.
    pub dirty: bool,
    /// Name of the monitor the output window was open on.
    pub output_monitor: Option<String>,
    /// Show mode was on.
    #[serde(default)]
    pub show_mode: bool,
    /// The scene recalled last.
    #[serde(default)]
    pub active_scene: Option<SceneId>,
    /// The master level (blackout is deliberately not kept).
    #[serde(default = "full")]
    pub master: f32,
}

fn full() -> f32 {
    1.0
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            project_path: None,
            dirty: false,
            output_monitor: None,
            show_mode: false,
            active_scene: None,
            master: 1.0,
        }
    }
}

pub struct Session {
    dir: PathBuf,
}

/// Where to keep the session instead of the platform's data directory
/// (Android gives each app its own).
static DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn set_data_dir(dir: PathBuf) {
    let _ = DATA_DIR.set(dir);
}

impl Session {
    /// The session in the per-user data directory, or `None` if the platform
    /// has none.
    pub fn in_data_dir() -> Option<Self> {
        if let Some(dir) = DATA_DIR.get() {
            return Some(Self::at(dir.clone()));
        }
        dirs::data_dir().map(|d| Self::at(d.join("blotter")))
    }

    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn autosave_path(&self) -> PathBuf {
        self.dir.join(format!("autosave.{}", file::EXTENSION))
    }

    fn state_path(&self) -> PathBuf {
        self.dir.join("session.json")
    }

    /// The last session's project and state, if there is a readable one.
    pub fn resume(&self) -> Option<(Project, SessionState)> {
        let project = match file::load(&self.autosave_path()) {
            Ok(p) => p,
            Err(file::FileError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                log::warn!("ignoring unreadable autosave: {e}");
                return None;
            }
        };
        let state = std::fs::read_to_string(self.state_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Some((project, state))
    }

    /// Writes the project and state. Both writes are atomic.
    pub fn save(&self, project: &Project, state: &SessionState) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("could not create {}: {e}", self.dir.display()))?;
        file::save(&self.autosave_path(), project).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(state).expect("session state serializes");
        file::write_atomically(&self.state_path(), json.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_then_resume() {
        let dir = std::env::temp_dir().join(format!("blotter-session-{}", std::process::id()));
        let session = Session::at(dir.clone());
        assert!(session.resume().is_none());

        let project = Project::with_default_surface();
        let state = SessionState {
            project_path: Some("/shows/festival.blotter".into()),
            dirty: true,
            output_monitor: Some("HDMI-1".into()),
            show_mode: true,
            active_scene: Some(SceneId(2)),
            master: 0.5,
        };
        session.save(&project, &state).unwrap();
        assert_eq!(session.resume(), Some((project, state)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
