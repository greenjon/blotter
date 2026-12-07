//! Remote and hardware control: which MIDI controls do what, and whether
//! to listen for OSC. Part of the project, so a show file brings its
//! controller setup with it.

use serde::{Deserialize, Serialize};

use crate::model::{Project, SurfaceId};
use crate::scene::SceneId;

/// Something a control can do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ControlAction {
    RecallScene(SceneId),
    NextScene,
    PreviousScene,
    /// Toggles the blackout.
    Blackout,
    /// Sets the master level (a fader or knob).
    Master,
    /// Sets a surface's opacity (a fader or knob).
    Opacity(SurfaceId),
    /// Restarts every video together.
    RestartVideos,
}

impl ControlAction {
    /// Follows a fader or knob, rather than firing on a press.
    pub fn is_continuous(&self) -> bool {
        matches!(self, Self::Master | Self::Opacity(_))
    }

    /// A label for the editor, using the project's scene and surface names.
    pub fn label(&self, project: &Project) -> String {
        match self {
            Self::RecallScene(id) => match project.scene(*id) {
                Some(s) => format!("Scene: {}", s.name),
                None => "Scene (deleted)".to_owned(),
            },
            Self::NextScene => "Next scene".to_owned(),
            Self::PreviousScene => "Previous scene".to_owned(),
            Self::Blackout => "Blackout".to_owned(),
            Self::Master => "Master level".to_owned(),
            Self::Opacity(id) => match project.surface(*id) {
                Some(s) => format!("Opacity: {}", s.name),
                None => "Opacity (deleted surface)".to_owned(),
            },
            Self::RestartVideos => "Restart videos".to_owned(),
        }
    }
}

/// A MIDI control: a key or pad (note), or a fader, knob or button (CC).
/// Channels count from 1, as on hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MidiInput {
    Note { channel: u8, note: u8 },
    Cc { channel: u8, controller: u8 },
}

impl std::fmt::Display for MidiInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Note { channel, note } => write!(f, "Note {note} ch {channel}"),
            Self::Cc {
                channel,
                controller,
            } => write!(f, "CC {controller} ch {channel}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MidiBinding {
    pub input: MidiInput,
    pub action: ControlAction,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlSettings {
    /// Listen for OSC on this UDP port (all network interfaces).
    pub osc_port: Option<u16>,
    pub midi: Vec<MidiBinding>,
}

/// The usual OSC port for show control apps.
pub const DEFAULT_OSC_PORT: u16 = 9000;
