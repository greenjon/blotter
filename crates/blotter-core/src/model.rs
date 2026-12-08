use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::control::ControlSettings;
use crate::geom::{Homography, UNIT_SQUARE, Vec2, clamp_unit, constrain_quad_corner};
use crate::mask::Mask;
use crate::mesh::Mesh;
use crate::scene::{Scene, SceneSettings};

/// Stable identifier for a surface within a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SurfaceId(pub u32);

/// Where a surface's pixels come from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Source {
    /// Built-in calibration pattern.
    TestPattern,
    /// Alignment grid: thin white lines on black (8×8 cells, a border, and a
    /// circle), the same pixel width at any size.
    Grid,
    /// A PipeWire video source (Linux), identified by its `node.name`.
    PipeWire { node: String },
    /// A camera, built in or a USB webcam or capture card (Android,
    /// Windows, macOS), identified by the id the platform gives it. On
    /// Linux, cameras are PipeWire sources instead.
    Camera { id: String },
    /// One colour, as sRGB bytes.
    Solid { color: [u8; 3] },
    /// A still image file (PNG, JPEG, WebP or BMP).
    Image { path: PathBuf },
    /// A video file. Formats depend on the installed GStreamer plugins
    /// (H.264 and HEVC MP4/MOV, VP8/VP9 WebM, ...).
    Video {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Playback::is_default")]
        playback: Playback,
    },
    // Planned: Syphon, Spout, Ndi.
}

impl Source {
    /// Live sources (PipeWire, cameras, files) can be missing or drop out; the
    /// built-in ones are always there.
    pub fn can_be_lost(&self) -> bool {
        !matches!(self, Self::TestPattern | Self::Grid | Self::Solid { .. })
    }
}

/// What a surface shows while its source is lost: a PipeWire source that
/// went away, or a file that is missing or failed to play.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum WhenLost {
    /// Keep the last picture it had.
    #[default]
    Hold,
    /// Black (masks and opacity still apply).
    Black,
    /// Another source until it comes back.
    Show(Source),
}

impl WhenLost {
    pub fn is_default(&self) -> bool {
        *self == Self::Hold
    }
}

/// How a video file plays.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Playback {
    /// 1 is normal speed.
    pub speed: f32,
    /// Where playback starts (and loops back to), in seconds.
    pub start: f32,
    /// Where it ends, in seconds; `None` plays to the end of the file.
    pub end: Option<f32>,
    /// Loop, or play once and hold the last frame.
    pub looping: bool,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            speed: 1.0,
            start: 0.0,
            end: None,
            looping: true,
        }
    }
}

impl Playback {
    pub const SPEED: std::ops::RangeInclusive<f32> = 0.1..=4.0;

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Every value in range; an end before the start is dropped.
    pub fn clamped(self) -> Self {
        let speed = if self.speed.is_finite() {
            self.speed.clamp(*Self::SPEED.start(), *Self::SPEED.end())
        } else {
            1.0
        };
        let start = if self.start.is_finite() {
            self.start.max(0.0)
        } else {
            0.0
        };
        let end = self.end.filter(|e| e.is_finite() && *e > start);
        Self {
            speed,
            start,
            end,
            looping: self.looping,
        }
    }
}

/// Where to look for a file a project refers to, in order: the path as
/// stored, then (relative paths, or a project folder moved to another
/// machine) next to the project file, by the same relative path and then by
/// file name alone.
pub fn file_candidates(stored: &Path, project_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = vec![];
    if stored.is_absolute() {
        out.push(stored.to_owned());
    }
    if let Some(dir) = project_dir {
        if stored.is_relative() {
            out.push(dir.join(stored));
        }
        if let Some(name) = stored.file_name() {
            out.push(dir.join(name));
        }
    }
    out.dedup();
    out
}

/// A mapped surface: a source drawn into a quad on the output.
///
/// Corner positions are in normalized output coordinates: `(0, 0)` is the
/// output's top-left, `(1, 1)` its bottom-right. Corners may go outside 0..1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Surface {
    pub id: SurfaceId,
    pub name: String,
    pub source: Source,
    /// Top-left, top-right, bottom-right, bottom-left (of the source image).
    /// These set the surface's perspective.
    pub corners: [Vec2; 4],
    /// Bends the surface within its corners. Older files have none: a plain quad.
    #[serde(default)]
    pub mesh: Mesh,
    /// Applied in order: "show only" masks combine as a union, "hide" masks
    /// then cut holes.
    #[serde(default)]
    pub masks: Vec<Mask>,
    /// The region of the source the surface shows: where its top-left,
    /// top-right, bottom-right and bottom-left land in the source image,
    /// with `(0, 0)` the source's top-left and `(1, 1)` its bottom-right.
    /// Any convex quad, so a skewed source can be straightened too.
    #[serde(default = "full_input")]
    pub input: [Vec2; 4],
    pub opacity: f32,
    pub visible: bool,
    /// How the surface combines with the surfaces under it.
    #[serde(default)]
    pub blend: BlendMode,
    /// Colour correction of the surface's source.
    #[serde(default)]
    pub color: ColorAdjust,
    /// While any visible surface is soloed, only soloed surfaces are drawn.
    #[serde(default)]
    pub solo: bool,
    /// Protects the mapping (corners, mesh, masks, input region) from
    /// accidental edits in the editor. Looks (source, opacity, blend) stay
    /// adjustable for live use.
    #[serde(default)]
    pub locked: bool,
    /// What to show while the source is lost.
    #[serde(default, skip_serializing_if = "WhenLost::is_default")]
    pub when_lost: WhenLost,
}

/// Colour correction, applied in this order: contrast (around mid-grey),
/// brightness, saturation, gamma, then tint. The default changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorAdjust {
    /// Added to every channel, `-1..=1`.
    pub brightness: f32,
    /// Scales the distance from mid-grey, `0..=2`.
    pub contrast: f32,
    /// 0 is greyscale, 1 unchanged, 2 doubly vivid, `0..=2`.
    pub saturation: f32,
    /// Above 1 lifts the midtones, below 1 darkens them, `0.2..=5`.
    pub gamma: f32,
    /// Multiplies the colour, as sRGB bytes. White leaves it unchanged.
    pub tint: [u8; 3],
}

impl Default for ColorAdjust {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            tint: [255; 3],
        }
    }
}

impl ColorAdjust {
    pub const BRIGHTNESS: std::ops::RangeInclusive<f32> = -1.0..=1.0;
    pub const CONTRAST: std::ops::RangeInclusive<f32> = 0.0..=2.0;
    pub const SATURATION: std::ops::RangeInclusive<f32> = 0.0..=2.0;
    pub const GAMMA: std::ops::RangeInclusive<f32> = 0.2..=5.0;

    /// Every value in range; non-finite ones (a hand-edited file) reset.
    pub fn clamped(self) -> Self {
        let d = Self::default();
        let c = |v: f32, r: std::ops::RangeInclusive<f32>, default: f32| {
            if v.is_finite() {
                v.clamp(*r.start(), *r.end())
            } else {
                default
            }
        };
        Self {
            brightness: c(self.brightness, Self::BRIGHTNESS, d.brightness),
            contrast: c(self.contrast, Self::CONTRAST, d.contrast),
            saturation: c(self.saturation, Self::SATURATION, d.saturation),
            gamma: c(self.gamma, Self::GAMMA, d.gamma),
            tint: self.tint,
        }
    }

    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }
}

/// How a surface's colour combines with what is already drawn under it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlendMode {
    /// Covers what is under it, by its opacity.
    #[default]
    Normal,
    /// Adds light: brighter where surfaces overlap.
    Add,
    /// Darkens what is under it: white leaves it unchanged, black blacks it out.
    Multiply,
    /// Lightens what is under it, more gently than Add.
    Screen,
}

impl BlendMode {
    pub const ALL: [Self; 4] = [Self::Normal, Self::Add, Self::Multiply, Self::Screen];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Add => "Add",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
        }
    }
}

impl Surface {
    pub fn new(id: SurfaceId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            source: Source::TestPattern,
            corners: [
                Vec2::new(0.25, 0.25),
                Vec2::new(0.75, 0.25),
                Vec2::new(0.75, 0.75),
                Vec2::new(0.25, 0.75),
            ],
            mesh: Mesh::default(),
            masks: Vec::new(),
            input: UNIT_SQUARE,
            opacity: 1.0,
            visible: true,
            blend: BlendMode::Normal,
            color: ColorAdjust::default(),
            solo: false,
            locked: false,
            when_lost: WhenLost::Hold,
        }
    }

    /// Maps the surface's local unit square onto output coordinates, or
    /// `None` if the corners are degenerate.
    pub fn homography(&self) -> Option<Homography> {
        Homography::unit_square_to_quad(self.corners)
    }

    /// Where a corner dragged towards `target` should go: `target` itself if
    /// the corners stay convex, otherwise the last convex point on the way
    /// there, so a drag stops at the fold instead of breaking the surface.
    /// Corners that are already folded (an old file) move freely.
    pub fn constrain_corner(&self, corner: usize, target: Vec2) -> Vec2 {
        constrain_quad_corner(self.corners, corner, target)
    }

    /// Like [`Self::constrain_corner`], for a corner of the input region,
    /// which also stays inside the source.
    pub fn constrain_input_corner(&self, corner: usize, target: Vec2) -> Vec2 {
        constrain_quad_corner(self.input, corner, clamp_unit(target))
    }

    /// Maps the surface's texture space onto the source image (the input
    /// region), or `None` if the region is degenerate or folded.
    pub fn input_homography(&self) -> Option<Homography> {
        Homography::unit_square_to_quad(self.input)
    }
}

fn full_input() -> [Vec2; 4] {
    UNIT_SQUARE
}

/// Everything that describes a mapping setup. Surfaces draw in list order:
/// later surfaces draw on top.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub surfaces: Vec<Surface>,
    next_id: u32,
    #[serde(default)]
    pub scenes: Vec<Scene>,
    #[serde(default)]
    pub scene_settings: SceneSettings,
    #[serde(default)]
    pub(crate) next_scene_id: u32,
    /// MIDI and OSC setup.
    #[serde(default)]
    pub control: ControlSettings,
}

impl Project {
    /// A new project with one surface, so there is something to see.
    pub fn with_default_surface() -> Self {
        let mut p = Self::default();
        let id = p.allocate_id();
        p.surfaces.push(Surface::new(id, "Surface 1"));
        p
    }

    /// Reserves an id that no surface in this project has used.
    pub fn allocate_id(&mut self) -> SurfaceId {
        let id = SurfaceId(self.next_id);
        self.next_id += 1;
        id
    }

    /// Makes sure future ids are greater than `id`.
    pub(crate) fn reserve_id(&mut self, id: SurfaceId) {
        self.next_id = self.next_id.max(id.0 + 1);
    }

    pub fn surface(&self, id: SurfaceId) -> Option<&Surface> {
        self.surfaces.iter().find(|s| s.id == id)
    }

    pub(crate) fn surface_mut(&mut self, id: SurfaceId) -> Option<&mut Surface> {
        self.surfaces.iter_mut().find(|s| s.id == id)
    }

    pub(crate) fn index_of(&self, id: SurfaceId) -> Option<usize> {
        self.surfaces.iter().position(|s| s.id == id)
    }

    /// The surfaces to draw, bottom first: visible ones, and only soloed
    /// ones while any visible surface is soloed.
    pub fn drawn_surfaces(&self) -> impl Iterator<Item = &Surface> {
        let soloing = self.surfaces.iter().any(|s| s.visible && s.solo);
        self.surfaces
            .iter()
            .filter(move |s| s.visible && (s.solo || !soloing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates() {
        let dir = Path::new("/shows/fest");
        let abs = Path::new("/media/usb/loop.png");
        assert_eq!(
            file_candidates(abs, Some(dir)),
            [abs.to_owned(), dir.join("loop.png")]
        );
        let rel = Path::new("art/loop.png");
        assert_eq!(
            file_candidates(rel, Some(dir)),
            [dir.join("art/loop.png"), dir.join("loop.png")]
        );
        assert!(file_candidates(rel, None).is_empty());
    }
}
