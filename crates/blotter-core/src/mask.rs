//! Masks: polygons that cut a surface's visible area.
//!
//! Points are in the surface's texture space (`u, v` in `0..=1`, the same
//! square the mesh is parameterised by). So a mask stays attached to the
//! physical object as corners and mesh points are adjusted.

use serde::{Deserialize, Serialize};

use crate::geom::Vec2;

/// Largest soft-edge width, as a fraction of the surface.
pub const MAX_FEATHER: f32 = 0.25;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MaskMode {
    /// Hide what is inside the polygon (a door, a plant, a performer).
    #[default]
    Hide,
    /// Show only what is inside the polygon. Several of these combine: the
    /// surface shows inside any of them. This is how a surface gets a
    /// non-rectangular outline.
    ShowOnly,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "MaskData", into = "MaskData")]
pub struct Mask {
    pub name: String,
    pub mode: MaskMode,
    points: Vec<Vec2>,
    /// Soft-edge width as a fraction of the surface, `0..=MAX_FEATHER`.
    feather: f32,
}

#[derive(Serialize, Deserialize)]
struct MaskData {
    name: String,
    #[serde(default)]
    mode: MaskMode,
    points: Vec<Vec2>,
    #[serde(default)]
    feather: f32,
}

impl TryFrom<MaskData> for Mask {
    type Error = String;
    fn try_from(d: MaskData) -> Result<Self, String> {
        let mut m = Mask::new(d.name, d.mode, d.points).ok_or("a mask needs at least 3 points")?;
        m.set_feather(d.feather);
        Ok(m)
    }
}

impl From<Mask> for MaskData {
    fn from(m: Mask) -> Self {
        Self {
            name: m.name,
            mode: m.mode,
            points: m.points,
            feather: m.feather,
        }
    }
}

impl Mask {
    /// A mask with these points, or `None` if there are fewer than 3.
    /// Points are clamped to the unit square.
    pub fn new(name: impl Into<String>, mode: MaskMode, points: Vec<Vec2>) -> Option<Self> {
        (points.len() >= 3).then(|| Self {
            name: name.into(),
            mode,
            points: points.into_iter().map(clamp_unit).collect(),
            feather: 0.0,
        })
    }

    /// An axis-aligned rectangle from `min` to `max`.
    pub fn rectangle(name: impl Into<String>, mode: MaskMode, min: Vec2, max: Vec2) -> Self {
        let pts = vec![min, Vec2::new(max.x, min.y), max, Vec2::new(min.x, max.y)];
        Self::new(name, mode, pts).expect("4 points")
    }

    /// An ellipse inscribed in the rectangle from `min` to `max`.
    pub fn ellipse(name: impl Into<String>, mode: MaskMode, min: Vec2, max: Vec2) -> Self {
        const N: usize = 32;
        let centre = (min + max) * 0.5;
        let radius = (max - min) * 0.5;
        let pts = (0..N)
            .map(|i| {
                let a = i as f32 / N as f32 * std::f32::consts::TAU;
                Vec2::new(centre.x + radius.x * a.cos(), centre.y + radius.y * a.sin())
            })
            .collect();
        Self::new(name, mode, pts).expect("32 points")
    }

    /// A triangle with its apex at the top centre: a gable.
    pub fn triangle(name: impl Into<String>, mode: MaskMode) -> Self {
        let pts = vec![
            Vec2::new(0.5, 0.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(0.0, 1.0),
        ];
        Self::new(name, mode, pts).expect("3 points")
    }

    pub fn points(&self) -> &[Vec2] {
        &self.points
    }

    pub fn feather(&self) -> f32 {
        self.feather
    }

    pub fn set_feather(&mut self, feather: f32) {
        self.feather = if feather.is_finite() {
            feather.clamp(0.0, MAX_FEATHER)
        } else {
            0.0
        };
    }

    /// Moves a point. Returns the old position, or `None` if out of range.
    pub fn set_point(&mut self, index: usize, pos: Vec2) -> Option<Vec2> {
        let p = self.points.get_mut(index)?;
        Some(std::mem::replace(p, clamp_unit(pos)))
    }

    /// Inserts a point before `index` (`index == len` appends).
    pub fn insert_point(&mut self, index: usize, pos: Vec2) -> bool {
        if index > self.points.len() {
            return false;
        }
        self.points.insert(index, clamp_unit(pos));
        true
    }

    /// Removes a point, keeping at least 3.
    pub fn remove_point(&mut self, index: usize) -> bool {
        if self.points.len() <= 3 || index >= self.points.len() {
            return false;
        }
        self.points.remove(index);
        true
    }
}

fn clamp_unit(p: Vec2) -> Vec2 {
    let c = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.5
        }
    };
    Vec2::new(c(p.x), c(p.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_three_points() {
        let two = vec![Vec2::default(), Vec2::new(1.0, 0.0)];
        assert!(Mask::new("m", MaskMode::Hide, two).is_none());
        let mut tri = Mask::triangle("t", MaskMode::ShowOnly);
        assert!(!tri.remove_point(0));
        assert!(tri.insert_point(3, Vec2::new(0.2, 0.2)));
        assert!(tri.remove_point(3));
        assert!(!tri.insert_point(9, Vec2::default()));
    }

    #[test]
    fn clamps_points_and_feather() {
        let mut m = Mask::rectangle(
            "r",
            MaskMode::Hide,
            Vec2::new(0.2, 0.2),
            Vec2::new(0.8, 0.8),
        );
        m.set_point(0, Vec2::new(-1.0, 2.0)).unwrap();
        assert_eq!(m.points()[0], Vec2::new(0.0, 1.0));
        m.set_feather(9.0);
        assert_eq!(m.feather(), MAX_FEATHER);
        m.set_feather(f32::NAN);
        assert_eq!(m.feather(), 0.0);
    }

    #[test]
    fn serde_validates() {
        let m = Mask::ellipse(
            "e",
            MaskMode::ShowOnly,
            Vec2::new(0.1, 0.1),
            Vec2::new(0.9, 0.9),
        );
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<Mask>(&json).unwrap(), m);
        let bad = r#"{"name":"x","points":[{"x":0,"y":0}]}"#;
        assert!(serde_json::from_str::<Mask>(bad).is_err());
    }
}
