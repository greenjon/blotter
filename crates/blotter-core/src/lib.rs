//! Blotter's project model: the single source of truth for what is mapped where.
//!
//! The model only changes through [`Command`]s. Applying a command returns its
//! inverse, which [`History`] keeps for undo/redo. A remote editor can send the
//! same commands over the network.

mod command;
mod control;
pub mod file;
mod geom;
mod mask;
mod mesh;
mod model;
mod scene;

pub use command::{Command, CommandError, History};
pub use control::{
    ControlAction, ControlSettings, DEFAULT_OSC_PORT, DEFAULT_REMOTE_PORT, MidiBinding, MidiInput,
};
pub use geom::{Homography, UNIT_SQUARE, Vec2, is_convex_quad};
pub use mask::{MAX_FEATHER, Mask, MaskMode};
pub use mesh::{Interpolation, MAX_POINTS, Mesh};
pub use model::{
    BlendMode, ColorAdjust, Playback, Project, Source, Surface, SurfaceId, WhenLost,
    file_candidates,
};
pub use scene::{Look, Looks, Scene, SceneId, SceneSettings, capture_looks};
