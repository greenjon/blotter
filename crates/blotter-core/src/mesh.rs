//! Mesh warps: a grid of control points that bends a surface.
//!
//! Points live in the surface's *local* space, the unit square that the
//! surface's corner homography maps onto the output. The four corner points
//! are fixed at the unit square's corners; the surface's `corners` place them
//! on the output. Moving a corner therefore carries the whole mesh along in
//! perspective, and an untouched mesh of any size renders exactly like a
//! plain perspective quad.

use serde::{Deserialize, Serialize};

use crate::geom::Vec2;

/// Largest number of control points along either axis.
pub const MAX_POINTS: usize = 33;

/// How the surface passes between control points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interpolation {
    /// Smooth curves through every point (Catmull-Rom).
    #[default]
    Smooth,
    /// Straight lines between neighbouring points.
    Linear,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "MeshData", into = "MeshData")]
pub struct Mesh {
    cols: usize,
    rows: usize,
    /// Row-major, `cols * rows` points in local space.
    points: Vec<Vec2>,
    pub interpolation: Interpolation,
}

/// The serialized form, validated on load.
#[derive(Serialize, Deserialize)]
struct MeshData {
    cols: usize,
    rows: usize,
    points: Vec<Vec2>,
    #[serde(default)]
    interpolation: Interpolation,
}

impl TryFrom<MeshData> for Mesh {
    type Error = String;
    fn try_from(d: MeshData) -> Result<Self, String> {
        let size_ok = (2..=MAX_POINTS).contains(&d.cols) && (2..=MAX_POINTS).contains(&d.rows);
        if !size_ok || d.points.len() != d.cols * d.rows {
            return Err(format!(
                "mesh of {}×{} points with {} entries",
                d.cols,
                d.rows,
                d.points.len()
            ));
        }
        let mut mesh = Mesh {
            cols: d.cols,
            rows: d.rows,
            points: d.points,
            interpolation: d.interpolation,
        };
        mesh.pin_corners();
        Ok(mesh)
    }
}

impl From<Mesh> for MeshData {
    fn from(m: Mesh) -> Self {
        Self {
            cols: m.cols,
            rows: m.rows,
            points: m.points,
            interpolation: m.interpolation,
        }
    }
}

impl Default for Mesh {
    fn default() -> Self {
        Self::grid(2, 2)
    }
}

impl Mesh {
    /// An evenly spaced, unbent grid. Sizes are clamped to `2..=MAX_POINTS`.
    pub fn grid(cols: usize, rows: usize) -> Self {
        let cols = cols.clamp(2, MAX_POINTS);
        let rows = rows.clamp(2, MAX_POINTS);
        let points = (0..rows)
            .flat_map(|r| {
                (0..cols).map(move |c| {
                    Vec2::new(c as f32 / (cols - 1) as f32, r as f32 / (rows - 1) as f32)
                })
            })
            .collect();
        Self {
            cols,
            rows,
            points,
            interpolation: Interpolation::default(),
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Row-major points in local space.
    pub fn points(&self) -> &[Vec2] {
        &self.points
    }

    pub fn index(&self, col: usize, row: usize) -> usize {
        row * self.cols + col
    }

    /// The four corner points are fixed; the surface's corners move them.
    pub fn is_corner(&self, index: usize) -> bool {
        let (c, r) = (index % self.cols, index / self.cols);
        (c == 0 || c == self.cols - 1) && (r == 0 || r == self.rows - 1)
    }

    /// Sets a non-corner point. Returns the old position, or `None` if the
    /// index is out of range or a corner.
    pub(crate) fn set_point(&mut self, index: usize, pos: Vec2) -> Option<Vec2> {
        if index >= self.points.len() || self.is_corner(index) {
            return None;
        }
        Some(std::mem::replace(&mut self.points[index], pos))
    }

    fn pin_corners(&mut self) {
        let (c, r) = (self.cols - 1, self.rows - 1);
        for (col, row, p) in [
            (0, 0, (0., 0.)),
            (c, 0, (1., 0.)),
            (c, r, (1., 1.)),
            (0, r, (0., 1.)),
        ] {
            let i = self.index(col, row);
            self.points[i] = Vec2::new(p.0, p.1);
        }
    }

    /// True if no point has moved from its place in an even grid.
    pub fn is_unbent(&self) -> bool {
        let grid = Self::grid(self.cols, self.rows);
        self.points
            .iter()
            .zip(&grid.points)
            .all(|(a, b)| (a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6)
    }

    /// The local position at surface parameters `(u, v)` in `0..=1`.
    pub fn eval(&self, u: f32, v: f32) -> Vec2 {
        let (ci, cu) = span(self.cols, u);
        let (ri, rv) = span(self.rows, v);
        match self.interpolation {
            Interpolation::Linear => {
                let p = |c: usize, r: usize| self.points[self.index(c, r)];
                let top = p(ci, ri).lerp(p(ci + 1, ri), cu);
                let bottom = p(ci, ri + 1).lerp(p(ci + 1, ri + 1), cu);
                top.lerp(bottom, rv)
            }
            Interpolation::Smooth => {
                let ci = ci as isize;
                let row = |r: isize| {
                    catmull_rom(
                        self.extended(ci - 1, r),
                        self.extended(ci, r),
                        self.extended(ci + 1, r),
                        self.extended(ci + 2, r),
                        cu,
                    )
                };
                let ri = ri as isize;
                catmull_rom(row(ri - 1), row(ri), row(ri + 1), row(ri + 2), rv)
            }
        }
    }

    /// A point of the grid, extended past the edges by linear extrapolation,
    /// so the outer spans have the neighbours that Catmull-Rom needs.
    fn extended(&self, c: isize, r: isize) -> Vec2 {
        let (cols, rows) = (self.cols as isize, self.rows as isize);
        if c < 0 {
            return self.extended(0, r) * 2.0 - self.extended(1, r);
        }
        if c >= cols {
            return self.extended(cols - 1, r) * 2.0 - self.extended(cols - 2, r);
        }
        if r < 0 {
            return self.extended(c, 0) * 2.0 - self.extended(c, 1);
        }
        if r >= rows {
            return self.extended(c, rows - 1) * 2.0 - self.extended(c, rows - 2);
        }
        self.points[self.index(c as usize, r as usize)]
    }

    /// The surface parameters `(u, v)` whose local position is `local`: the
    /// inverse of [`eval`](Self::eval), found by Newton's method. Returns `None`
    /// if `local` is not on the surface.
    pub fn invert(&self, local: Vec2) -> Option<Vec2> {
        if self.is_unbent() {
            let inside = (0.0..=1.0).contains(&local.x) && (0.0..=1.0).contains(&local.y);
            return inside.then_some(local);
        }
        const H: f32 = 1e-3;
        let mut uv = Vec2::new(local.x.clamp(0.0, 1.0), local.y.clamp(0.0, 1.0));
        for _ in 0..30 {
            let err = self.eval(uv.x, uv.y) - local;
            if err.x.hypot(err.y) < 1e-6 {
                return Some(uv);
            }
            // Central differences, kept inside the domain.
            let du = self.eval((uv.x + H).min(1.0), uv.y) - self.eval((uv.x - H).max(0.0), uv.y);
            let dv = self.eval(uv.x, (uv.y + H).min(1.0)) - self.eval(uv.x, (uv.y - H).max(0.0));
            let su = (uv.x + H).min(1.0) - (uv.x - H).max(0.0);
            let sv = (uv.y + H).min(1.0) - (uv.y - H).max(0.0);
            let (a, c) = (du.x / su, du.y / su);
            let (b, d) = (dv.x / sv, dv.y / sv);
            let det = a * d - b * c;
            if det.abs() < 1e-12 {
                return None;
            }
            let step = Vec2::new((d * err.x - b * err.y) / det, (a * err.y - c * err.x) / det);
            uv = Vec2::new(
                (uv.x - step.x).clamp(0.0, 1.0),
                (uv.y - step.y).clamp(0.0, 1.0),
            );
        }
        let err = self.eval(uv.x, uv.y) - local;
        (err.x.hypot(err.y) < 1e-3).then_some(uv)
    }

    /// A mesh of a different size that follows the current shape as closely
    /// as the new grid allows.
    pub fn resampled(&self, cols: usize, rows: usize) -> Self {
        let mut out = Self::grid(cols, rows);
        for r in 0..out.rows {
            for c in 0..out.cols {
                let u = c as f32 / (out.cols - 1) as f32;
                let v = r as f32 / (out.rows - 1) as f32;
                let i = out.index(c, r);
                out.points[i] = self.eval(u, v);
            }
        }
        out.interpolation = self.interpolation;
        out.pin_corners();
        out
    }

    /// Local-space points along the mesh boundary, clockwise from the
    /// top-left, `samples` per span between control points.
    pub fn outline(&self, samples: usize) -> Vec<Vec2> {
        let samples = samples.max(1);
        let nu = (self.cols - 1) * samples;
        let nv = (self.rows - 1) * samples;
        let u = |i: usize| i as f32 / nu as f32;
        let v = |j: usize| j as f32 / nv as f32;
        let mut pts = Vec::with_capacity(2 * (nu + nv));
        pts.extend((0..nu).map(|i| self.eval(u(i), 0.0)));
        pts.extend((0..nv).map(|j| self.eval(1.0, v(j))));
        pts.extend((1..=nu).rev().map(|i| self.eval(u(i), 1.0)));
        pts.extend((1..=nv).rev().map(|j| self.eval(0.0, v(j))));
        pts
    }

    /// Triangles covering the surface. Each vertex is `[local x, local y, u, v]`,
    /// where `(u, v)` is the texture coordinate. Indices are counter-clockwise
    /// triangles into the vertex list.
    pub fn tessellate(&self) -> (Vec<[f32; 4]>, Vec<u32>) {
        let steps = |points: usize| {
            let spans = points - 1;
            // An unbent mesh is exactly the corner homography: one cell per span suffices.
            let per_span = if self.is_unbent() {
                1
            } else {
                (256 / spans).clamp(1, 16)
            };
            spans * per_span
        };
        let (nx, ny) = (steps(self.cols), steps(self.rows));
        let mut vertices = Vec::with_capacity((nx + 1) * (ny + 1));
        for j in 0..=ny {
            for i in 0..=nx {
                let (u, v) = (i as f32 / nx as f32, j as f32 / ny as f32);
                let p = self.eval(u, v);
                vertices.push([p.x, p.y, u, v]);
            }
        }
        let mut indices = Vec::with_capacity(nx * ny * 6);
        let at = |i: usize, j: usize| (j * (nx + 1) + i) as u32;
        for j in 0..ny {
            for i in 0..nx {
                let (a, b, c, d) = (at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1));
                indices.extend_from_slice(&[a, b, c, a, c, d]);
            }
        }
        (vertices, indices)
    }
}

/// Which span of `n` points the parameter `t` falls in, and how far along it.
fn span(n: usize, t: f32) -> (usize, f32) {
    let s = t.clamp(0.0, 1.0) * (n - 1) as f32;
    let k = (s.floor() as usize).min(n - 2);
    (k, s - k as f32)
}

/// Catmull-Rom between `p1` and `p2`.
fn catmull_rom(p0: Vec2, p1: Vec2, p2: Vec2, p3: Vec2, t: f32) -> Vec2 {
    let (t2, t3) = (t * t, t * t * t);
    (p1 * 2.0
        + (p2 - p0) * t
        + (p0 * 2.0 - p1 * 5.0 + p2 * 4.0 - p3) * t2
        + (p1 * 3.0 - p0 - p2 * 3.0 + p3) * t3)
        * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec2, b: Vec2) -> bool {
        (a.x - b.x).abs() < 1e-5 && (a.y - b.y).abs() < 1e-5
    }

    #[test]
    fn unbent_mesh_is_identity() {
        for interpolation in [Interpolation::Smooth, Interpolation::Linear] {
            let mut m = Mesh::grid(5, 3);
            m.interpolation = interpolation;
            assert!(m.is_unbent());
            for (u, v) in [(0.0, 0.0), (0.33, 0.71), (1.0, 0.5), (0.9, 1.0)] {
                assert!(
                    close(m.eval(u, v), Vec2::new(u, v)),
                    "{interpolation:?} {u} {v}"
                );
            }
        }
    }

    #[test]
    fn surface_passes_through_points() {
        let mut m = Mesh::grid(4, 4);
        let i = m.index(1, 2);
        m.set_point(i, Vec2::new(0.5, 0.8)).unwrap();
        for interpolation in [Interpolation::Smooth, Interpolation::Linear] {
            m.interpolation = interpolation;
            assert!(close(m.eval(1.0 / 3.0, 2.0 / 3.0), Vec2::new(0.5, 0.8)));
            // Moving one point bends its neighbourhood, not the far corner.
            assert!(close(m.eval(1.0, 0.0), Vec2::new(1.0, 0.0)));
        }
    }

    #[test]
    fn corners_are_fixed() {
        let mut m = Mesh::grid(3, 3);
        for i in [0, 2, 6, 8] {
            assert!(m.is_corner(i));
            assert!(m.set_point(i, Vec2::new(0.5, 0.5)).is_none());
        }
        assert!(!m.is_corner(1));
        assert!(m.set_point(1, Vec2::new(0.5, 0.1)).is_some());
        assert!(m.set_point(9, Vec2::default()).is_none());
    }

    #[test]
    fn resample_keeps_shape() {
        let mut m = Mesh::grid(3, 3);
        let centre = m.index(1, 1);
        m.set_point(centre, Vec2::new(0.6, 0.4)).unwrap();
        let bigger = m.resampled(5, 5);
        assert_eq!((bigger.cols(), bigger.rows()), (5, 5));
        // Old grid positions survive exactly in a refined grid.
        assert!(close(
            bigger.points()[bigger.index(2, 2)],
            Vec2::new(0.6, 0.4)
        ));
        let back = bigger.resampled(3, 3);
        assert!(close(back.points()[back.index(1, 1)], Vec2::new(0.6, 0.4)));
    }

    #[test]
    fn invert_undoes_eval() {
        let mut m = Mesh::grid(4, 4);
        let i = m.index(1, 1);
        m.set_point(i, Vec2::new(0.45, 0.2)).unwrap();
        let j = m.index(2, 2);
        m.set_point(j, Vec2::new(0.6, 0.75)).unwrap();
        for (u, v) in [(0.3, 0.3), (0.5, 0.5), (0.9, 0.1), (0.05, 0.95)] {
            let uv = m.invert(m.eval(u, v)).unwrap();
            assert!(close(uv, Vec2::new(u, v)), "{u} {v} -> {uv:?}");
        }
        assert!(m.invert(Vec2::new(3.0, 3.0)).is_none());
        assert_eq!(
            Mesh::grid(3, 3).invert(Vec2::new(0.2, 0.7)),
            Some(Vec2::new(0.2, 0.7))
        );
    }

    #[test]
    fn tessellation_covers_grid() {
        let m = Mesh::grid(2, 2);
        let (v, i) = m.tessellate();
        assert_eq!((v.len(), i.len()), (4, 6));

        let mut bent = Mesh::grid(3, 2);
        let mid = bent.index(1, 0);
        bent.set_point(mid, Vec2::new(0.5, -0.1)).unwrap();
        let (v, i) = bent.tessellate();
        assert_eq!(v.len(), 33 * 17);
        assert_eq!(i.len(), 32 * 16 * 6);
        assert!(i.iter().all(|&k| (k as usize) < v.len()));
    }

    #[test]
    fn invalid_meshes_are_rejected_on_load() {
        let ok = serde_json::to_string(&Mesh::grid(3, 2)).unwrap();
        assert_eq!(serde_json::from_str::<Mesh>(&ok).unwrap(), Mesh::grid(3, 2));
        let short = r#"{"cols":3,"rows":3,"points":[{"x":0,"y":0}]}"#;
        assert!(serde_json::from_str::<Mesh>(short).is_err());
        let too_small = r#"{"cols":1,"rows":3,"points":[]}"#;
        assert!(serde_json::from_str::<Mesh>(too_small).is_err());
    }
}
