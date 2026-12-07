use std::fmt;

use serde::{Deserialize, Serialize};

use crate::control::ControlSettings;
use crate::geom::{Vec2, clamp_unit, is_convex_quad};
use crate::mask::Mask;
use crate::mesh::Mesh;
use crate::model::{BlendMode, ColorAdjust, Project, Source, Surface, SurfaceId, WhenLost};
use crate::scene::{Looks, Scene, SceneId, SceneSettings};

/// A change to a [`Project`]. Every edit goes through a command, so every edit
/// can be undone, logged, or sent to a remote render node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    /// Create a surface with a fresh id, on top of the others. A "show only"
    /// mask gives it a non-rectangular outline.
    NewSurface {
        name: String,
        masks: Vec<Mask>,
    },
    /// Insert a complete surface at `index` (clamped). Used by undo/redo.
    InsertSurface {
        surface: Box<Surface>,
        index: usize,
    },
    RemoveSurface {
        id: SurfaceId,
    },
    /// Move a surface to `index` in the drawing order (clamped); higher
    /// indices draw on top.
    MoveSurface {
        id: SurfaceId,
        index: usize,
    },
    SetBlend {
        id: SurfaceId,
        blend: BlendMode,
    },
    /// Replace the colour correction (values are clamped to their ranges).
    SetColor {
        id: SurfaceId,
        color: ColorAdjust,
    },
    SetSolo {
        id: SurfaceId,
        solo: bool,
    },
    SetLocked {
        id: SurfaceId,
        locked: bool,
    },
    SetCorner {
        id: SurfaceId,
        corner: usize,
        pos: Vec2,
    },
    /// Replace all four corners (move or nudge the whole surface).
    SetCorners {
        id: SurfaceId,
        corners: [Vec2; 4],
    },
    /// Replace the corners of several surfaces at once (move, scale or
    /// keystone a group). All or nothing.
    SetGroupCorners {
        corners: Vec<(SurfaceId, [Vec2; 4])>,
    },
    /// Move a non-corner mesh point, in the surface's local space.
    SetMeshPoint {
        id: SurfaceId,
        index: usize,
        pos: Vec2,
    },
    /// Replace the whole mesh (resize, reset, change interpolation).
    SetMesh {
        id: SurfaceId,
        mesh: Mesh,
    },
    /// Insert a mask at `index` (clamped).
    AddMask {
        id: SurfaceId,
        index: usize,
        mask: Mask,
    },
    RemoveMask {
        id: SurfaceId,
        index: usize,
    },
    /// Replace a mask (mode, feather, name, added or removed points).
    SetMask {
        id: SurfaceId,
        index: usize,
        mask: Mask,
    },
    /// Move one point of a mask, in the surface's texture space.
    SetMaskPoint {
        id: SurfaceId,
        mask: usize,
        point: usize,
        pos: Vec2,
    },
    SetOpacity {
        id: SurfaceId,
        opacity: f32,
    },
    SetVisible {
        id: SurfaceId,
        visible: bool,
    },
    /// Move one corner of the input region (source coordinates, 0..1).
    SetInputCorner {
        id: SurfaceId,
        corner: usize,
        pos: Vec2,
    },
    /// Replace the whole input region (move it, or reset to the full frame).
    SetInput {
        id: SurfaceId,
        input: [Vec2; 4],
    },
    SetSource {
        id: SurfaceId,
        source: Source,
    },
    SetWhenLost {
        id: SurfaceId,
        when_lost: WhenLost,
    },
    Rename {
        id: SurfaceId,
        name: String,
    },
    /// Save every surface's current look as a new scene with a fresh id, at
    /// `index` (clamped).
    CaptureScene {
        name: String,
        index: usize,
    },
    /// Insert a scene at `index` (clamped). Used by undo/redo.
    AddScene {
        scene: Scene,
        index: usize,
    },
    RemoveScene {
        id: SceneId,
    },
    /// Replace a scene (rename, recapture, include in the cycle or not).
    SetScene {
        scene: Scene,
    },
    MoveScene {
        id: SceneId,
        index: usize,
    },
    SetSceneSettings {
        settings: SceneSettings,
    },
    /// Give surfaces these looks (recall a scene).
    ApplyLooks {
        looks: Looks,
    },
    /// Replace the MIDI and OSC setup.
    SetControl {
        control: ControlSettings,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    NoSuchSurface(SurfaceId),
    DuplicateSurface(SurfaceId),
    NoSuchCorner(usize),
    /// Out of range, or one of the mesh's fixed corners.
    NotAMovablePoint(usize),
    NoSuchMask(usize),
    NoSuchMaskPoint(usize),
    NoSuchScene(SceneId),
    DuplicateScene(SceneId),
    /// The corner move would fold the surface (corners no longer convex).
    WouldFold,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchSurface(id) => write!(f, "no surface with id {}", id.0),
            Self::DuplicateSurface(id) => write!(f, "a surface with id {} already exists", id.0),
            Self::NoSuchCorner(i) => write!(f, "corner index {i} is out of range 0..4"),
            Self::NotAMovablePoint(i) => write!(f, "mesh point {i} does not exist or is a corner"),
            Self::NoSuchMask(i) => write!(f, "no mask {i}"),
            Self::NoSuchMaskPoint(i) => write!(f, "no mask point {i}"),
            Self::NoSuchScene(id) => write!(f, "no scene with id {}", id.0),
            Self::DuplicateScene(id) => write!(f, "a scene with id {} already exists", id.0),
            Self::WouldFold => write!(f, "that corner position would fold the surface"),
        }
    }
}

impl std::error::Error for CommandError {}

impl Command {
    /// Applies the command and returns the command that undoes it.
    /// On error the project is unchanged.
    pub fn apply(self, project: &mut Project) -> Result<Command, CommandError> {
        use Command::*;
        let missing = CommandError::NoSuchSurface;
        Ok(match self {
            NewSurface { name, masks } => {
                let id = project.allocate_id();
                let mut surface = Surface::new(id, name);
                surface.masks = masks;
                project.surfaces.push(surface);
                RemoveSurface { id }
            }
            InsertSurface { surface, index } => {
                if project.surface(surface.id).is_some() {
                    return Err(CommandError::DuplicateSurface(surface.id));
                }
                let id = surface.id;
                project.reserve_id(id);
                let index = index.min(project.surfaces.len());
                project.surfaces.insert(index, *surface);
                RemoveSurface { id }
            }
            RemoveSurface { id } => {
                let index = project.index_of(id).ok_or(missing(id))?;
                let surface = Box::new(project.surfaces.remove(index));
                InsertSurface { surface, index }
            }
            MoveSurface { id, index } => {
                let old = project.index_of(id).ok_or(missing(id))?;
                let surface = project.surfaces.remove(old);
                let index = index.min(project.surfaces.len());
                project.surfaces.insert(index, surface);
                MoveSurface { id, index: old }
            }
            SetBlend { id, blend } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.blend, blend);
                SetBlend { id, blend: old }
            }
            SetColor { id, color } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.color, color.clamped());
                SetColor { id, color: old }
            }
            SetSolo { id, solo } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.solo, solo);
                SetSolo { id, solo: old }
            }
            SetLocked { id, locked } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.locked, locked);
                SetLocked { id, locked: old }
            }
            SetCorner { id, corner, pos } => {
                if corner >= 4 {
                    return Err(CommandError::NoSuchCorner(corner));
                }
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let mut corners = s.corners;
                corners[corner] = pos;
                // Folding is refused, but a surface that is already folded
                // (from an old file) may be moved back out of it.
                if !is_convex_quad(corners) && is_convex_quad(s.corners) {
                    return Err(CommandError::WouldFold);
                }
                let old = std::mem::replace(&mut s.corners[corner], pos);
                SetCorner {
                    id,
                    corner,
                    pos: old,
                }
            }
            SetCorners { id, corners } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                if !is_convex_quad(corners) && is_convex_quad(s.corners) {
                    return Err(CommandError::WouldFold);
                }
                let old = std::mem::replace(&mut s.corners, corners);
                SetCorners { id, corners: old }
            }
            SetGroupCorners { corners } => {
                for &(id, new) in &corners {
                    let s = project.surface(id).ok_or(missing(id))?;
                    if !is_convex_quad(new) && is_convex_quad(s.corners) {
                        return Err(CommandError::WouldFold);
                    }
                }
                let old = corners
                    .into_iter()
                    .map(|(id, new)| {
                        let s = project.surface_mut(id).expect("checked above");
                        (id, std::mem::replace(&mut s.corners, new))
                    })
                    .collect();
                SetGroupCorners { corners: old }
            }
            SetMeshPoint { id, index, pos } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = s
                    .mesh
                    .set_point(index, pos)
                    .ok_or(CommandError::NotAMovablePoint(index))?;
                SetMeshPoint {
                    id,
                    index,
                    pos: old,
                }
            }
            SetMesh { id, mesh } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.mesh, mesh);
                SetMesh { id, mesh: old }
            }
            AddMask { id, index, mask } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let index = index.min(s.masks.len());
                s.masks.insert(index, mask);
                RemoveMask { id, index }
            }
            RemoveMask { id, index } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                if index >= s.masks.len() {
                    return Err(CommandError::NoSuchMask(index));
                }
                let mask = s.masks.remove(index);
                AddMask { id, index, mask }
            }
            SetMask { id, index, mask } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let slot = s
                    .masks
                    .get_mut(index)
                    .ok_or(CommandError::NoSuchMask(index))?;
                let old = std::mem::replace(slot, mask);
                SetMask {
                    id,
                    index,
                    mask: old,
                }
            }
            SetMaskPoint {
                id,
                mask,
                point,
                pos,
            } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let m = s
                    .masks
                    .get_mut(mask)
                    .ok_or(CommandError::NoSuchMask(mask))?;
                let old = m
                    .set_point(point, pos)
                    .ok_or(CommandError::NoSuchMaskPoint(point))?;
                SetMaskPoint {
                    id,
                    mask,
                    point,
                    pos: old,
                }
            }
            SetOpacity { id, opacity } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.opacity, opacity.clamp(0.0, 1.0));
                SetOpacity { id, opacity: old }
            }
            SetInputCorner { id, corner, pos } => {
                if corner >= 4 {
                    return Err(CommandError::NoSuchCorner(corner));
                }
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let mut input = s.input;
                input[corner] = clamp_unit(pos);
                let old = set_input(s, input)?;
                SetInputCorner {
                    id,
                    corner,
                    pos: old[corner],
                }
            }
            SetInput { id, input } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = set_input(s, input.map(clamp_unit))?;
                SetInput { id, input: old }
            }
            SetVisible { id, visible } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.visible, visible);
                SetVisible { id, visible: old }
            }
            SetSource { id, source } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.source, source);
                SetSource { id, source: old }
            }
            SetWhenLost { id, when_lost } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.when_lost, when_lost);
                SetWhenLost { id, when_lost: old }
            }
            Rename { id, name } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.name, name);
                Rename { id, name: old }
            }
            CaptureScene { name, index } => {
                let id = project.allocate_scene_id();
                let scene = Scene::capture(id, name, project);
                let index = index.min(project.scenes.len());
                project.scenes.insert(index, scene);
                RemoveScene { id }
            }
            AddScene { scene, index } => {
                if project.scene(scene.id).is_some() {
                    return Err(CommandError::DuplicateScene(scene.id));
                }
                let id = scene.id;
                project.reserve_scene_id(id);
                let index = index.min(project.scenes.len());
                project.scenes.insert(index, scene);
                RemoveScene { id }
            }
            RemoveScene { id } => {
                let index = project
                    .scene_index(id)
                    .ok_or(CommandError::NoSuchScene(id))?;
                let scene = project.scenes.remove(index);
                AddScene { scene, index }
            }
            SetScene { scene } => {
                let index = project
                    .scene_index(scene.id)
                    .ok_or(CommandError::NoSuchScene(scene.id))?;
                let old = std::mem::replace(&mut project.scenes[index], scene);
                SetScene { scene: old }
            }
            MoveScene { id, index } => {
                let old = project
                    .scene_index(id)
                    .ok_or(CommandError::NoSuchScene(id))?;
                let scene = project.scenes.remove(old);
                let index = index.min(project.scenes.len());
                project.scenes.insert(index, scene);
                MoveScene { id, index: old }
            }
            SetSceneSettings { settings } => {
                let old = std::mem::replace(&mut project.scene_settings, settings.clamped());
                SetSceneSettings { settings: old }
            }
            ApplyLooks { looks } => ApplyLooks {
                looks: project.apply_looks(&looks),
            },
            SetControl { control } => SetControl {
                control: std::mem::replace(&mut project.control, control),
            },
        })
    }

    /// Whether the command changes the mapping (geometry, masks, input
    /// region, which surfaces exist and their order) rather than only how
    /// surfaces look. Show mode refuses these.
    pub fn changes_mapping(&self) -> bool {
        use Command::*;
        match self {
            SetBlend { .. }
            | SetColor { .. }
            | SetSolo { .. }
            | SetOpacity { .. }
            | SetVisible { .. }
            | SetSource { .. }
            | SetWhenLost { .. }
            | CaptureScene { .. }
            | AddScene { .. }
            | RemoveScene { .. }
            | SetScene { .. }
            | MoveScene { .. }
            | SetSceneSettings { .. }
            | ApplyLooks { .. }
            | SetControl { .. } => false,
            NewSurface { .. }
            | InsertSurface { .. }
            | RemoveSurface { .. }
            | MoveSurface { .. }
            | SetLocked { .. }
            | SetCorner { .. }
            | SetCorners { .. }
            | SetGroupCorners { .. }
            | SetMeshPoint { .. }
            | SetMesh { .. }
            | AddMask { .. }
            | RemoveMask { .. }
            | SetMask { .. }
            | SetMaskPoint { .. }
            | SetInputCorner { .. }
            | SetInput { .. }
            | Rename { .. } => true,
        }
    }

    /// Commands with the same key replace each other's effect, so a run of
    /// them can share one undo step.
    fn merge_key(&self) -> Option<(u8, u32, usize)> {
        match *self {
            Command::SetCorner { id, corner, .. } => Some((0, id.0, corner)),
            Command::SetOpacity { id, .. } => Some((1, id.0, 0)),
            Command::SetInputCorner { id, corner, .. } => Some((6, id.0, corner)),
            Command::SetInput { id, .. } => Some((7, id.0, 0)),
            Command::SetColor { id, .. } => Some((9, id.0, 0)),
            Command::SetCorners { id, .. } => Some((10, id.0, 0)),
            Command::SetGroupCorners { .. } => Some((14, 0, 0)),
            // Dragging through colours in a picker, or a playback setting,
            // is one step.
            Command::SetSource {
                id,
                source: Source::Solid { .. } | Source::Video { .. },
            } => Some((8, id.0, 0)),
            Command::SetWhenLost {
                id,
                when_lost: WhenLost::Show(Source::Solid { .. } | Source::Video { .. }),
            } => Some((15, id.0, 0)),
            Command::SetMeshPoint { id, index, .. } => Some((2, id.0, index)),
            Command::SetMesh { id, .. } => Some((3, id.0, 0)),
            Command::SetMask { id, index, .. } => Some((4, id.0, index)),
            Command::SetMaskPoint {
                id, mask, point, ..
            } => Some((5, id.0, (mask << 16) | point)),
            // Typing a scene's name.
            Command::SetScene { ref scene } => Some((11, scene.id.0, 0)),
            Command::SetSceneSettings { .. } => Some((12, 0, 0)),
            // Typing a port number.
            Command::SetControl { .. } => Some((13, 0, 0)),
            _ => None,
        }
    }
}

/// Replaces a surface's input region, refusing to fold one that is not
/// folded already. Returns the old region.
fn set_input(s: &mut Surface, input: [Vec2; 4]) -> Result<[Vec2; 4], CommandError> {
    if !is_convex_quad(input) && is_convex_quad(s.input) {
        return Err(CommandError::WouldFold);
    }
    Ok(std::mem::replace(&mut s.input, input))
}

/// Undo/redo stacks.
#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Command>,
    redo: Vec<Command>,
}

impl History {
    const MAX_UNDO: usize = 1000;

    /// Applies `cmd` as a new undo step.
    pub fn apply(&mut self, project: &mut Project, cmd: Command) -> Result<(), CommandError> {
        let inverse = cmd.apply(project)?;
        self.redo.clear();
        self.undo.push(inverse);
        if self.undo.len() > Self::MAX_UNDO {
            self.undo.remove(0);
        }
        Ok(())
    }

    /// Applies `cmd` as part of the previous undo step if it continues the same
    /// gesture (for example, the next frame of a corner drag); otherwise as a new step.
    pub fn apply_merging(
        &mut self,
        project: &mut Project,
        cmd: Command,
    ) -> Result<(), CommandError> {
        let continues = matches!(
            (self.undo.last(), cmd.merge_key()),
            (Some(last), Some(key)) if last.merge_key() == Some(key)
        );
        if continues {
            // Keep the oldest inverse: undo restores the state before the gesture began.
            cmd.apply(project)?;
            self.redo.clear();
            Ok(())
        } else {
            self.apply(project, cmd)
        }
    }

    pub fn undo(&mut self, project: &mut Project) -> bool {
        Self::step(&mut self.undo, &mut self.redo, project)
    }

    pub fn redo(&mut self, project: &mut Project) -> bool {
        Self::step(&mut self.redo, &mut self.undo, project)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn step(from: &mut Vec<Command>, to: &mut Vec<Command>, project: &mut Project) -> bool {
        let Some(cmd) = from.pop() else { return false };
        match cmd.apply(project) {
            Ok(inverse) => {
                to.push(inverse);
                true
            }
            // Only reachable if the project was changed outside History.
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_id(p: &Project) -> SurfaceId {
        p.surfaces[0].id
    }

    #[test]
    fn undo_redo_round_trip() {
        let mut p = Project::with_default_surface();
        let original = p.clone();
        let mut h = History::default();
        let id = first_id(&p);

        h.apply(
            &mut p,
            Command::NewSurface {
                name: "Two".into(),
                masks: vec![],
            },
        )
        .unwrap();
        h.apply(&mut p, Command::SetVisible { id, visible: false })
            .unwrap();
        let source = Source::PipeWire {
            node: "test".into(),
        };
        h.apply(&mut p, Command::SetSource { id, source }).unwrap();
        h.apply(&mut p, Command::RemoveSurface { id }).unwrap();
        let edited = p.clone();
        assert_eq!(p.surfaces.len(), 1);

        while h.undo(&mut p) {}
        assert_eq!(p.surfaces, original.surfaces);

        while h.redo(&mut p) {}
        assert_eq!(p.surfaces, edited.surfaces);
    }

    #[test]
    fn remove_then_undo_restores_position() {
        let mut p = Project::with_default_surface();
        let mut h = History::default();
        h.apply(
            &mut p,
            Command::NewSurface {
                name: "Two".into(),
                masks: vec![],
            },
        )
        .unwrap();
        let before = p.surfaces.clone();
        let id = first_id(&p);
        h.apply(&mut p, Command::RemoveSurface { id }).unwrap();
        h.undo(&mut p);
        assert_eq!(p.surfaces, before);
    }

    #[test]
    fn drag_merges_into_one_undo_step() {
        let mut p = Project::with_default_surface();
        let mut h = History::default();
        let id = first_id(&p);
        let start = p.surfaces[0].corners[2];

        for i in 0..10 {
            let pos = Vec2::new(0.8 + i as f32 * 0.01, 0.8);
            h.apply_merging(&mut p, Command::SetCorner { id, corner: 2, pos })
                .unwrap();
        }
        // Dragging a different corner starts a new step.
        h.apply_merging(
            &mut p,
            Command::SetCorner {
                id,
                corner: 0,
                pos: Vec2::default(),
            },
        )
        .unwrap();

        h.undo(&mut p);
        assert_eq!(
            p.surfaces[0].corners[2],
            Vec2::new(0.8 + 9.0_f32 * 0.01, 0.8)
        );
        h.undo(&mut p);
        assert_eq!(p.surfaces[0].corners[2], start);
        assert!(!h.can_undo());
    }

    #[test]
    fn mesh_commands_undo() {
        let mut p = Project::with_default_surface();
        let mut h = History::default();
        let id = first_id(&p);
        let original = p.clone();

        h.apply(
            &mut p,
            Command::SetMesh {
                id,
                mesh: Mesh::grid(3, 3),
            },
        )
        .unwrap();
        for step in 0..5 {
            let pos = Vec2::new(0.5, 0.5 + step as f32 * 0.01);
            h.apply_merging(&mut p, Command::SetMeshPoint { id, index: 4, pos })
                .unwrap();
        }
        assert_eq!(p.surfaces[0].mesh.points()[4], Vec2::new(0.5, 0.54));
        assert_eq!(
            Command::SetMeshPoint {
                id,
                index: 0,
                pos: Vec2::default()
            }
            .apply(&mut p),
            Err(CommandError::NotAMovablePoint(0))
        );

        h.undo(&mut p); // the whole drag
        assert!(p.surfaces[0].mesh.is_unbent());
        h.undo(&mut p); // the resize
        assert_eq!(p, original);
    }

    #[test]
    fn mask_commands_undo() {
        use crate::mask::MaskMode;
        let mut p = Project::with_default_surface();
        let mut h = History::default();
        let id = first_id(&p);
        let original = p.clone();

        let tri = Mask::triangle("Gable", MaskMode::ShowOnly);
        h.apply(
            &mut p,
            Command::AddMask {
                id,
                index: 9,
                mask: tri.clone(),
            },
        )
        .unwrap();
        assert_eq!(p.surfaces[0].masks, vec![tri.clone()]);
        for step in 0..3 {
            let pos = Vec2::new(0.5, step as f32 * 0.1);
            let cmd = Command::SetMaskPoint {
                id,
                mask: 0,
                point: 0,
                pos,
            };
            h.apply_merging(&mut p, cmd).unwrap();
        }
        let mut soft = p.surfaces[0].masks[0].clone();
        soft.set_feather(0.1);
        h.apply(
            &mut p,
            Command::SetMask {
                id,
                index: 0,
                mask: soft,
            },
        )
        .unwrap();
        assert_eq!(
            Command::SetMaskPoint {
                id,
                mask: 0,
                point: 7,
                pos: Vec2::default()
            }
            .apply(&mut p),
            Err(CommandError::NoSuchMaskPoint(7))
        );
        h.apply(&mut p, Command::RemoveMask { id, index: 0 })
            .unwrap();
        assert!(p.surfaces[0].masks.is_empty());

        h.undo(&mut p); // remove
        assert_eq!(p.surfaces[0].masks[0].feather(), 0.1);
        h.undo(&mut p); // feather
        h.undo(&mut p); // whole drag
        assert_eq!(p.surfaces[0].masks, vec![tri]);
        h.undo(&mut p); // add
        assert_eq!(p, original);
    }

    #[test]
    fn new_ids_never_reuse_removed_ones() {
        let mut p = Project::with_default_surface();
        let id = first_id(&p);
        Command::RemoveSurface { id }.apply(&mut p).unwrap();
        Command::NewSurface {
            name: "Again".into(),
            masks: vec![],
        }
        .apply(&mut p)
        .unwrap();
        assert_ne!(first_id(&p), id);
    }

    #[test]
    fn bad_commands_leave_project_unchanged() {
        let mut p = Project::with_default_surface();
        let before = p.clone();
        let id = first_id(&p);
        assert_eq!(
            Command::SetCorner {
                id,
                corner: 4,
                pos: Vec2::default()
            }
            .apply(&mut p),
            Err(CommandError::NoSuchCorner(4))
        );
        let ghost = SurfaceId(99);
        assert_eq!(
            Command::RemoveSurface { id: ghost }.apply(&mut p),
            Err(CommandError::NoSuchSurface(ghost))
        );
        assert_eq!(p, before);
    }

    #[test]
    fn commands_serialize() {
        let cmd = Command::SetCorner {
            id: SurfaceId(3),
            corner: 1,
            pos: Vec2::new(0.5, 0.25),
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);
    }

    #[test]
    fn corners_cannot_fold() {
        let mut p = Project::with_default_surface();
        let id = p.surfaces[0].id;
        let mut h = History::default();
        // Dragging the bottom-right corner past the top-left one would fold it.
        let fold = Command::SetCorner {
            id,
            corner: 2,
            pos: Vec2::new(0.1, 0.1),
        };
        assert_eq!(h.apply(&mut p, fold), Err(CommandError::WouldFold));
        let s = &p.surfaces[0];
        let stop = s.constrain_corner(2, Vec2::new(0.1, 0.1));
        assert_ne!(stop, s.corners[2]);
        h.apply(
            &mut p,
            Command::SetCorner {
                id,
                corner: 2,
                pos: stop,
            },
        )
        .unwrap();
        assert!(p.surfaces[0].homography().is_some());
    }

    #[test]
    fn input_region_commands() {
        let mut p = Project::with_default_surface();
        let id = p.surfaces[0].id;
        let mut h = History::default();
        let full = p.surfaces[0].input;
        // Drags merge into one step; positions are clamped to the source.
        for x in [0.1, 0.2, -0.5] {
            let pos = Vec2::new(x, 0.0);
            h.apply_merging(&mut p, Command::SetInputCorner { id, corner: 0, pos })
                .unwrap();
        }
        assert_eq!(p.surfaces[0].input[0], Vec2::new(0.0, 0.0));
        let half = full.map(|v| v * 0.5);
        h.apply(&mut p, Command::SetInput { id, input: half })
            .unwrap();
        let fold = Command::SetInputCorner {
            id,
            corner: 2,
            pos: Vec2::new(0.0, 0.0),
        };
        assert_eq!(h.apply(&mut p, fold), Err(CommandError::WouldFold));
        assert!(h.undo(&mut p));
        assert!(h.undo(&mut p));
        assert_eq!(p.surfaces[0].input, full);
        assert!(!h.can_undo());
    }

    #[test]
    fn layer_commands() {
        let mut p = Project::default();
        let mut h = History::default();
        for name in ["a", "b", "c"] {
            let cmd = Command::NewSurface {
                name: name.into(),
                masks: vec![],
            };
            h.apply(&mut p, cmd).unwrap();
        }
        let order = |p: &Project| {
            p.surfaces
                .iter()
                .map(|s| s.name.clone())
                .collect::<String>()
        };
        let a = p.surfaces[0].id;
        let c = p.surfaces[2].id;
        h.apply(&mut p, Command::MoveSurface { id: a, index: 9 })
            .unwrap();
        assert_eq!(order(&p), "bca");
        h.apply(
            &mut p,
            Command::SetBlend {
                id: a,
                blend: BlendMode::Add,
            },
        )
        .unwrap();
        h.apply(&mut p, Command::SetSolo { id: c, solo: true })
            .unwrap();
        let drawn: Vec<_> = p.drawn_surfaces().map(|s| s.name.as_str()).collect();
        assert_eq!(drawn, ["c"]);
        // A hidden soloed surface doesn't silence the others.
        h.apply(
            &mut p,
            Command::SetVisible {
                id: c,
                visible: false,
            },
        )
        .unwrap();
        assert_eq!(p.drawn_surfaces().count(), 2);
        h.apply(
            &mut p,
            Command::SetLocked {
                id: a,
                locked: true,
            },
        )
        .unwrap();
        for _ in 0..5 {
            h.undo(&mut p);
        }
        assert_eq!(order(&p), "abc");
        assert_eq!(p.surfaces[0].blend, BlendMode::Normal);
        assert!(!p.surfaces[0].locked && !p.surfaces[2].solo);
    }

    #[test]
    fn color_command_clamps_and_undoes() {
        let mut p = Project::with_default_surface();
        let id = p.surfaces[0].id;
        let mut h = History::default();
        for b in [0.1, 0.2, 7.0] {
            let color = ColorAdjust {
                brightness: b,
                gamma: f32::NAN,
                ..ColorAdjust::default()
            };
            h.apply_merging(&mut p, Command::SetColor { id, color })
                .unwrap();
        }
        let c = p.surfaces[0].color;
        assert_eq!((c.brightness, c.gamma), (1.0, 1.0));
        assert!(h.undo(&mut p));
        assert!(p.surfaces[0].color.is_identity());
    }

    #[test]
    fn scenes_undo() {
        let mut p = Project::with_default_surface();
        let mut h = History::default();
        let id = first_id(&p);
        h.apply(
            &mut p,
            Command::CaptureScene {
                name: "A".into(),
                index: 9,
            },
        )
        .unwrap();
        let scene = p.scenes[0].clone();
        h.apply(&mut p, Command::SetOpacity { id, opacity: 0.5 })
            .unwrap();
        h.apply(
            &mut p,
            Command::ApplyLooks {
                looks: scene.looks.clone(),
            },
        )
        .unwrap();
        assert_eq!(p.surfaces[0].opacity, 1.0);
        h.apply(&mut p, Command::RemoveScene { id: scene.id })
            .unwrap();
        assert!(p.scenes.is_empty());
        h.undo(&mut p);
        h.undo(&mut p);
        assert_eq!(p.scenes, std::slice::from_ref(&scene));
        assert_eq!(p.surfaces[0].opacity, 0.5);
        while h.undo(&mut p) {}
        assert!(p.scenes.is_empty());
        while h.redo(&mut p) {}
        assert!(p.scenes.is_empty());
        // A new scene never reuses an id.
        h.apply(
            &mut p,
            Command::CaptureScene {
                name: "B".into(),
                index: 9,
            },
        )
        .unwrap();
        assert_ne!(p.scenes[0].id, scene.id);
    }
}
