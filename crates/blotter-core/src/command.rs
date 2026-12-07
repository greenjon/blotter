use std::fmt;

use serde::{Deserialize, Serialize};

use crate::geom::Vec2;
use crate::mesh::Mesh;
use crate::model::{Project, Source, Surface, SurfaceId};

/// A change to a [`Project`]. Every edit goes through a command, so every edit
/// can be undone, logged, or sent to a remote render node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    /// Create a surface with a fresh id, on top of the others.
    NewSurface {
        name: String,
    },
    /// Insert a complete surface at `index` (clamped). Used by undo/redo.
    InsertSurface {
        surface: Surface,
        index: usize,
    },
    RemoveSurface {
        id: SurfaceId,
    },
    SetCorner {
        id: SurfaceId,
        corner: usize,
        pos: Vec2,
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
    SetOpacity {
        id: SurfaceId,
        opacity: f32,
    },
    SetVisible {
        id: SurfaceId,
        visible: bool,
    },
    SetSource {
        id: SurfaceId,
        source: Source,
    },
    Rename {
        id: SurfaceId,
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    NoSuchSurface(SurfaceId),
    DuplicateSurface(SurfaceId),
    NoSuchCorner(usize),
    /// Out of range, or one of the mesh's fixed corners.
    NotAMovablePoint(usize),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchSurface(id) => write!(f, "no surface with id {}", id.0),
            Self::DuplicateSurface(id) => write!(f, "a surface with id {} already exists", id.0),
            Self::NoSuchCorner(i) => write!(f, "corner index {i} is out of range 0..4"),
            Self::NotAMovablePoint(i) => write!(f, "mesh point {i} does not exist or is a corner"),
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
            NewSurface { name } => {
                let id = project.allocate_id();
                project.surfaces.push(Surface::new(id, name));
                RemoveSurface { id }
            }
            InsertSurface { surface, index } => {
                if project.surface(surface.id).is_some() {
                    return Err(CommandError::DuplicateSurface(surface.id));
                }
                let id = surface.id;
                project.reserve_id(id);
                let index = index.min(project.surfaces.len());
                project.surfaces.insert(index, surface);
                RemoveSurface { id }
            }
            RemoveSurface { id } => {
                let index = project.index_of(id).ok_or(missing(id))?;
                let surface = project.surfaces.remove(index);
                InsertSurface { surface, index }
            }
            SetCorner { id, corner, pos } => {
                if corner >= 4 {
                    return Err(CommandError::NoSuchCorner(corner));
                }
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.corners[corner], pos);
                SetCorner {
                    id,
                    corner,
                    pos: old,
                }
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
            SetOpacity { id, opacity } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.opacity, opacity.clamp(0.0, 1.0));
                SetOpacity { id, opacity: old }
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
            Rename { id, name } => {
                let s = project.surface_mut(id).ok_or(missing(id))?;
                let old = std::mem::replace(&mut s.name, name);
                Rename { id, name: old }
            }
        })
    }

    /// Commands with the same key replace each other's effect, so a run of
    /// them can share one undo step.
    fn merge_key(&self) -> Option<(u8, SurfaceId, usize)> {
        match *self {
            Command::SetCorner { id, corner, .. } => Some((0, id, corner)),
            Command::SetOpacity { id, .. } => Some((1, id, 0)),
            Command::SetMeshPoint { id, index, .. } => Some((2, id, index)),
            Command::SetMesh { id, .. } => Some((3, id, 0)),
            _ => None,
        }
    }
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

        h.apply(&mut p, Command::NewSurface { name: "Two".into() })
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
        h.apply(&mut p, Command::NewSurface { name: "Two".into() })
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
    fn new_ids_never_reuse_removed_ones() {
        let mut p = Project::with_default_surface();
        let id = first_id(&p);
        Command::RemoveSurface { id }.apply(&mut p).unwrap();
        Command::NewSurface {
            name: "Again".into(),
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
}
