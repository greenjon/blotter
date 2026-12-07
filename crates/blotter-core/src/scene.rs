//! Scenes: named snapshots of how the surfaces look, to switch between
//! during a show, by hand or on a timer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{ColorAdjust, Project, Source, Surface, SurfaceId};

/// Stable identifier for a scene within a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SceneId(pub u32);

/// How a surface looks: what a scene records for it. The mapping (corners,
/// mesh, masks, input region) is not part of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub source: Source,
    pub visible: bool,
    pub opacity: f32,
    #[serde(default)]
    pub color: ColorAdjust,
}

impl Look {
    pub fn of(s: &Surface) -> Self {
        Self {
            source: s.source.clone(),
            visible: s.visible,
            opacity: s.opacity,
            color: s.color,
        }
    }

    /// Gives `s` this look; returns the look it had.
    pub(crate) fn apply_to(&self, s: &mut Surface) -> Look {
        let old = Look::of(s);
        s.source = self.source.clone();
        s.visible = self.visible;
        s.opacity = self.opacity.clamp(0.0, 1.0);
        s.color = self.color.clamped();
        old
    }
}

/// Looks by surface. Surfaces that aren't listed keep their look.
pub type Looks = BTreeMap<SurfaceId, Look>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: SceneId,
    pub name: String,
    pub looks: Looks,
    /// Part of the automatic cycle.
    #[serde(default = "yes")]
    pub in_cycle: bool,
}

fn yes() -> bool {
    true
}

impl Scene {
    /// A scene with every surface's current look.
    pub fn capture(id: SceneId, name: impl Into<String>, project: &Project) -> Self {
        Self {
            id,
            name: name.into(),
            looks: capture_looks(project),
            in_cycle: true,
        }
    }
}

/// Every surface's current look.
pub fn capture_looks(project: &Project) -> Looks {
    project
        .surfaces
        .iter()
        .map(|s| (s.id, Look::of(s)))
        .collect()
}

/// How scenes change.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneSettings {
    /// Crossfade time in seconds when changing scene (0 = cut).
    pub fade: f32,
    /// Change scene automatically, through the scenes marked `in_cycle`.
    pub cycle: bool,
    /// Seconds each scene shows before the cycle moves on, fade included.
    pub hold: f32,
    /// Cycle in random order instead of list order.
    pub shuffle: bool,
}

impl SceneSettings {
    pub const FADE: std::ops::RangeInclusive<f32> = 0.0..=30.0;
    pub const HOLD: std::ops::RangeInclusive<f32> = 1.0..=3600.0;

    pub fn clamped(self) -> Self {
        let c = |v: f32, r: std::ops::RangeInclusive<f32>, d: f32| {
            if v.is_finite() {
                v.clamp(*r.start(), *r.end())
            } else {
                d
            }
        };
        let d = Self::default();
        Self {
            fade: c(self.fade, Self::FADE, d.fade),
            hold: c(self.hold, Self::HOLD, d.hold),
            ..self
        }
    }
}

impl Default for SceneSettings {
    fn default() -> Self {
        Self {
            fade: 2.0,
            cycle: false,
            hold: 60.0,
            shuffle: false,
        }
    }
}

impl Project {
    pub fn scene(&self, id: SceneId) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.id == id)
    }

    pub(crate) fn scene_index(&self, id: SceneId) -> Option<usize> {
        self.scenes.iter().position(|s| s.id == id)
    }

    /// Reserves a scene id that no scene in this project has used.
    pub fn allocate_scene_id(&mut self) -> SceneId {
        let id = SceneId(self.next_scene_id);
        self.next_scene_id += 1;
        id
    }

    pub(crate) fn reserve_scene_id(&mut self, id: SceneId) {
        self.next_scene_id = self.next_scene_id.max(id.0 + 1);
    }

    /// Gives the listed surfaces their looks. Returns the looks they had,
    /// which undo the change.
    pub fn apply_looks(&mut self, looks: &Looks) -> Looks {
        let mut old = Looks::new();
        for s in &mut self.surfaces {
            if let Some(look) = looks.get(&s.id) {
                old.insert(s.id, look.apply_to(s));
            }
        }
        old
    }

    /// Whether the surfaces look as `looks` says (surfaces it doesn't list,
    /// and ones that no longer exist, don't count).
    pub fn has_looks(&self, looks: &Looks) -> bool {
        self.surfaces
            .iter()
            .all(|s| looks.get(&s.id).is_none_or(|l| *l == Look::of(s)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_and_apply() {
        let mut p = Project::with_default_surface();
        let id = p.surfaces[0].id;
        let scene = Scene::capture(SceneId(0), "A", &p);
        p.surfaces[0].opacity = 0.25;
        p.surfaces[0].source = Source::Grid;
        assert!(!p.has_looks(&scene.looks));
        let undo = p.apply_looks(&scene.looks);
        assert!(p.has_looks(&scene.looks));
        assert_eq!(p.surfaces[0].opacity, 1.0);
        assert_eq!(undo[&id].source, Source::Grid);
    }

    #[test]
    fn looks_round_trip_through_json() {
        let p = Project::with_default_surface();
        let scene = Scene::capture(SceneId(3), "A", &p);
        let json = serde_json::to_string(&scene).unwrap();
        assert_eq!(serde_json::from_str::<Scene>(&json).unwrap(), scene);
    }
}
